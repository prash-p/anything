//! Unified search over file names and file contents.
//!
//! A search runs two sides and merges them:
//!
//! * the **name side** evaluates the query against the in-memory file table
//!   (see [`crate::matcher`]);
//! * the **content side** asks the full-text index (see [`crate::content`])
//!   and filters its hits through the query's metadata constraints.
//!
//! Name matches rank above content-only matches; within each class results
//! are ordered by match quality, then by modification time. A name match
//! that is found in the text as well gains a little, enough to come before
//! names that match about as well, never one that matches better (see
//! [`content_bonus`]). Where the request asks for it, a file that was
//! opened before counts as a better match within its class (see
//! [`crate::usage`]).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rayon::prelude::*;

use crate::content::{ContentError, ContentHit, ContentIndex, ContentPlan};
use crate::extract::PAGE_BREAK;
use crate::fuzzy::{self, Correction};
use crate::matcher::{atom_is_content_evaluable, EntryExpr, Side};
use crate::query::{parse, Atom, AtomKind, Now, Query, Scope, SearchMode, SearchOptions};
use crate::table::FileTable;
use crate::text::fold_char;
use crate::textmatch::{make_snippet, merge_ranges, Snippet, TokenGlob};

/// Result ordering.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default, Hash)]
pub enum SortKey {
    /// Best match first.
    #[default]
    Relevance,
    Name,
    Path,
    Size,
    Modified,
    /// File extension.
    Type,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct SearchRequest {
    pub text: String,
    /// A filter to narrow the search down with (see [`crate::filters`]):
    /// more of the search language, which a result has to match as well as
    /// `text`. It is read as words and filters whatever `options.regex`
    /// says, and its words are never taken to be misspelt.
    pub filter: String,
    pub options: SearchOptions,
    pub sort: SortKey,
    /// Reverse the natural order of `sort` (natural: best match first for
    /// relevance, A→Z for text columns, smallest/oldest first otherwise).
    pub reverse: bool,
}

/// The query matched the file's name or path.
pub const HIT_NAME: u8 = 1;
/// The query matched the file's content.
pub const HIT_CONTENT: u8 = 2;

#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Hit {
    /// Stable entry id (see [`FileTable::index_of_id`]).
    pub id: u64,
    pub score: f32,
    /// Combination of [`HIT_NAME`] and [`HIT_CONTENT`].
    pub flags: u8,
}

impl Hit {
    pub fn name_match(&self) -> bool {
        self.flags & HIT_NAME != 0
    }

    pub fn content_match(&self) -> bool {
        self.flags & HIT_CONTENT != 0
    }
}

#[derive(Clone, Debug, Default)]
pub struct SearchResults {
    /// All matches, in the requested order.
    pub hits: Vec<Hit>,
    /// Number of hits matching by name / by content (a hit can be both).
    pub name_hits: usize,
    pub content_hits: usize,
    /// Problems with the query worth showing to the user.
    pub warnings: Vec<String>,
    /// Content patterns of the query, for snippets and highlighting.
    pub plan: Arc<ContentPlan>,
    /// Terms matched against file names, for highlighting.
    pub name_terms: Vec<String>,
    /// Wildcards matched against the words of file names, for highlighting.
    pub name_globs: Vec<TokenGlob>,
    /// Misspelt words that were replaced because the query as typed found
    /// nothing. The other fields describe the corrected search.
    pub corrections: Vec<Correction>,
    pub elapsed: Duration,
}

/// "Did you mean …?": another spelling of the query that finds more.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suggestion {
    /// The query with the doubtful words replaced, ready to be searched for.
    pub text: String,
    /// The words that were replaced, each with the word used instead.
    pub corrections: Vec<Correction>,
    /// How many results that query finds.
    pub hits: usize,
}

/// Searches with more results than this are not checked for misspelt words.
const SUGGEST_BELOW: usize = 200;

#[derive(Debug)]
pub enum SearchError {
    Cancelled,
    Content(ContentError),
}

impl std::fmt::Display for SearchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SearchError::Cancelled => write!(f, "search cancelled"),
            SearchError::Content(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for SearchError {}

impl From<ContentError> for SearchError {
    fn from(e: ContentError) -> Self {
        match e {
            ContentError::Cancelled => SearchError::Cancelled,
            other => SearchError::Content(other),
        }
    }
}

/// Score offset that keeps every name match above every content-only match.
const NAME_BASE_SCORE: f32 = 1000.0;

/// The most that being found in the text as well adds to a match by name.
///
/// It decides between names that match about equally well, and does not
/// overrule how well they match: it stays near one step of the scale of
/// [`crate::matcher`] (100 for a name that is the search, 95 for one without
/// its extension, 80 for one that begins with it, 60 for one with a word
/// that does). The text's own score grows with the number of documents in
/// the index, the rarer a word is among them. It used to be added up to 100,
/// and in a large index a file whose name merely held one of the words, in
/// a folder named by the others, came before the folder whose name was
/// exactly what was typed: the folder has no text to add.
const CONTENT_BONUS_MAX: f32 = 10.0;
/// The text score that earns half of [`CONTENT_BONUS_MAX`].
const CONTENT_BONUS_HALF: f32 = 20.0;

/// What a text score of `score` adds to a match by name: more for a better
/// score, never [`CONTENT_BONUS_MAX`] or more.
fn content_bonus(score: f32) -> f32 {
    if score > 0.0 {
        CONTENT_BONUS_MAX * score / (score + CONTENT_BONUS_HALF)
    } else {
        0.0
    }
}

struct Merged {
    index: u32,
    score: f32,
    flags: u8,
}

/// Run a search. `content` is `None` when no content index is available.
///
/// A search that finds nothing is tried again with its misspelt words
/// replaced by near words that exist (see [`crate::fuzzy`]): first the words
/// that match nothing at all, then also those that are rare next to a near
/// word.
pub fn search(
    table: &FileTable,
    content: Option<&ContentIndex>,
    request: &SearchRequest,
    now: Now,
    cancel: &AtomicBool,
) -> Result<SearchResults, SearchError> {
    search_favoring(table, content, request, &[], now, cancel)
}

/// [`search`], with the rows that were opened before: `used` holds rows of
/// `table`, ascending, each with what having been opened adds to its score
/// (see [`crate::usage::Usage::rows`]). It matters only to a request that
/// orders by relevance and has `favor_used` set.
pub fn search_favoring(
    table: &FileTable,
    content: Option<&ContentIndex>,
    request: &SearchRequest,
    used: &[(u32, f32)],
    now: Now,
    cancel: &AtomicBool,
) -> Result<SearchResults, SearchError> {
    let started = Instant::now();
    let options = &request.options;
    let used = if options.favor_used && request.sort == SortKey::Relevance {
        used
    } else {
        &[]
    };
    let typed = parse(&request.text, options, now);
    let filter = filter_query(request, now);
    let query = narrowed(&typed, &filter);
    let mut results = run_query(table, content, request, &query, used, now, cancel)?;
    if results.hits.is_empty() {
        let seen = fuzzy::Seen::default();
        for rare_too in [false, true] {
            // Only what was typed can be misspelt.
            let Some((corrected, corrections)) =
                fuzzy::correct(&typed, options, table, content, rare_too, &seen, cancel)
            else {
                continue;
            };
            let corrected = narrowed(&corrected, &filter);
            let mut again = run_query(table, content, request, &corrected, used, now, cancel)?;
            if !again.hits.is_empty() {
                again.corrections = corrections;
                results = again;
                break;
            }
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(SearchError::Cancelled);
        }
    }
    results.elapsed = started.elapsed();
    Ok(results)
}

/// Another spelling of a search that found little: a word of it is rare
/// while a near word is common, and searching for that word finds more.
///
/// `found` is the number of results of the search as typed. A search that
/// found nothing needs no suggestion: it was corrected on the spot.
///
/// This is separate from [`search`] so that results can be shown before the
/// vocabulary is consulted.
pub fn suggest(
    table: &FileTable,
    content: Option<&ContentIndex>,
    request: &SearchRequest,
    found: usize,
    now: Now,
    cancel: &AtomicBool,
) -> Option<Suggestion> {
    if found == 0 || found > SUGGEST_BELOW {
        return None;
    }
    let options = &request.options;
    let query = parse(&request.text, options, now);
    let filter = filter_query(request, now);
    let corrections = fuzzy::doubtful(&query, options, table, content, cancel);
    if corrections.is_empty() {
        return None;
    }
    let text = fuzzy::rewrite(&request.text, options, now, &corrections);
    if text == request.text {
        return None;
    }
    // Only the number of results is asked for: their order does not matter.
    let again = run_query(
        table,
        content,
        request,
        &narrowed(&parse(&text, options, now), &filter),
        &[],
        now,
        cancel,
    )
    .ok()?;
    (again.hits.len() > found).then_some(Suggestion {
        text,
        corrections,
        hits: again.hits.len(),
    })
}

/// The filter of a request, as a query of its own.
fn filter_query(request: &SearchRequest, now: Now) -> Query {
    if request.filter.trim().is_empty() {
        return Query::default();
    }
    // A filter is written in the search language, also while what is typed
    // is taken to be one regular expression.
    let options = SearchOptions {
        regex: false,
        ..request.options
    };
    parse(&request.filter, &options, now)
}

/// `query`, narrowed down by `filter`: what matches both.
fn narrowed(query: &Query, filter: &Query) -> Query {
    let mut narrowed = query.clone();
    narrowed.groups.extend(filter.groups.iter().cloned());
    // What only the two together cannot mean is said as well: a filter of
    // folders (`folder:`) with `ext:avi` typed under it. What one of them
    // cannot mean alone, it has said or kept to itself already.
    let alone = query.contradiction().or(filter.contradiction());
    let between = narrowed.contradiction().filter(|_| alone.is_none());
    for warning in filter.warnings.iter().cloned().chain(between) {
        if !narrowed.warnings.contains(&warning) {
            narrowed.warnings.push(warning);
        }
    }
    narrowed
}

fn run_query(
    table: &FileTable,
    content: Option<&ContentIndex>,
    request: &SearchRequest,
    query: &Query,
    used: &[(u32, f32)],
    now: Now,
    cancel: &AtomicBool,
) -> Result<SearchResults, SearchError> {
    let options = &request.options;
    let now_ns = now.unix_secs.saturating_mul(1_000_000_000);
    let cancelled = || cancel.load(Ordering::Relaxed);

    let mut warnings = query.warnings.clone();
    let mut warn = |new: &[String]| {
        for w in new {
            if !warnings.contains(w) {
                warnings.push(w.clone());
            }
        }
    };

    // Name side.
    let name_expr = EntryExpr::compile(query, options, table, Side::Names, now_ns);
    warn(&name_expr.warnings);
    let mut name_hits = name_expr.run(table, cancel);
    if cancelled() {
        return Err(SearchError::Cancelled);
    }

    // Content side.
    let plan = ContentPlan::compile(query, options);
    warn(&plan.warnings);
    let mut content_hits = Vec::new();
    if let Some(content) = content {
        let ask = |query: &Query, plan: &ContentPlan| -> Result<Vec<ContentHit>, SearchError> {
            if !plan.has_positive() {
                return Ok(Vec::new());
            }
            let filter = EntryExpr::compile(query, options, table, Side::ContentFilter, now_ns);
            if filter.is_impossible() {
                return Ok(Vec::new());
            }
            let trivial = filter.is_trivial();
            Ok(content.search(
                plan,
                |id| {
                    let index = table.index_of_id(id)?;
                    (trivial || filter.eval(table, index).is_some()).then_some(index)
                },
                cancel,
            )?)
        };
        content_hits = ask(query, &plan)?;
        for other in content_variants(query, options) {
            content_hits.append(&mut ask(&other, &ContentPlan::compile(&other, options))?);
        }
        if !plan.excluded.is_empty() && !name_hits.is_empty() {
            // `-term` also hides files whose *content* has the term.
            let mut excluded = content.excluded_ids(&plan, cancel)?;
            if !excluded.is_empty() {
                excluded.sort_unstable();
                name_hits.retain(|hit| excluded.binary_search(&table.id(hit.index)).is_err());
            }
        }
    }
    if cancelled() {
        return Err(SearchError::Cancelled);
    }

    // Merge both sides by table index. A document found in more than one
    // way keeps its best score.
    content_hits.par_sort_unstable_by(|a, b| {
        a.index
            .cmp(&b.index)
            .then_with(|| b.score.total_cmp(&a.score))
    });
    content_hits.dedup_by_key(|hit| hit.index);
    let name_count = name_hits.len();
    let content_count = content_hits.len();
    let mut merged: Vec<Merged> = Vec::with_capacity(name_count + content_count);
    {
        let mut names = name_hits.iter().peekable();
        let mut contents = content_hits.iter().peekable();
        loop {
            let pick_name = match (names.peek(), contents.peek()) {
                (Some(n), Some(c)) => {
                    if n.index == c.index {
                        merged.push(Merged {
                            index: n.index,
                            score: NAME_BASE_SCORE + n.score + content_bonus(c.score),
                            flags: HIT_NAME | HIT_CONTENT,
                        });
                        names.next();
                        contents.next();
                        continue;
                    }
                    n.index < c.index
                }
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) => break,
            };
            if pick_name {
                let n = names.next().unwrap();
                merged.push(Merged {
                    index: n.index,
                    score: NAME_BASE_SCORE + n.score,
                    flags: HIT_NAME,
                });
            } else {
                let c = contents.next().unwrap();
                merged.push(Merged {
                    index: c.index,
                    score: c.score.min(NAME_BASE_SCORE - 1.0),
                    flags: HIT_CONTENT,
                });
            }
        }
    }
    drop(name_hits);
    drop(content_hits);
    favor(&mut merged, used);

    sort_hits(table, &mut merged, request.sort, request.reverse);
    if cancelled() {
        return Err(SearchError::Cancelled);
    }

    let hits = merged
        .iter()
        .map(|m| Hit {
            id: table.id(m.index),
            score: m.score,
            flags: m.flags,
        })
        .collect();
    Ok(SearchResults {
        hits,
        name_hits: name_count,
        content_hits: content_count,
        warnings,
        plan: Arc::new(plan),
        name_terms: name_terms(query, options),
        name_globs: name_globs(query, options),
        corrections: Vec::new(),
        elapsed: Duration::ZERO,
    })
}

/// Add to the scores of the hits that were opened before. `hits` and `used`
/// are both ascending by row.
///
/// A file that matches only by its text stays below every file that
/// matches by name, however often it was opened: which of the two classes
/// a result is in tells the user why it is listed, and that must not
/// depend on what they did last week.
fn favor(hits: &mut [Merged], used: &[(u32, f32)]) {
    if hits.is_empty() {
        return;
    }
    for &(row, boost) in used {
        if let Ok(at) = hits.binary_search_by_key(&row, |hit| hit.index) {
            let hit = &mut hits[at];
            hit.score += boost;
            if hit.flags & HIT_NAME == 0 {
                hit.score = hit.score.min(NAME_BASE_SCORE - 1.0);
            }
        }
    }
}

/// Groups of alternatives that are split up for the content side, at most.
const MAX_SPLIT_GROUPS: usize = 3;

/// The further searches the content side makes for a query.
///
/// A group of alternatives may mix what the content index can look for
/// (`invoice`) with what only the entry itself tells (`*.xlsx`, `ext:pdf`,
/// `name:plan`). The index enforces such a group through its own
/// alternatives. A file may satisfy the group by one of the others, though,
/// while its text satisfies the rest of the query: for those, the query is
/// asked again with only the other alternatives in that group, which then
/// are checked against the entries of what the index finds.
///
/// `kitchen invoice | *.xlsx` is asked as it is (the documents with
/// "kitchen" and "invoice") and as `kitchen *.xlsx` (the spreadsheets with
/// "kitchen").
fn content_variants(query: &Query, options: &SearchOptions) -> Vec<Query> {
    let default_scope = match options.mode {
        SearchMode::All => Scope::Any,
        SearchMode::Names => return Vec::new(),
        SearchMode::Contents => Scope::Content,
    };
    let in_text = |atom: &Atom| !atom.negated && atom_is_content_evaluable(atom, default_scope);
    let mixed: Vec<usize> = query
        .groups
        .iter()
        .enumerate()
        .filter(|(_, group)| {
            group.alts.iter().any(in_text)
                && group
                    .alts
                    .iter()
                    .any(|atom| !atom.negated && !in_text(atom))
        })
        .map(|(at, _)| at)
        .take(MAX_SPLIT_GROUPS)
        .collect();
    // Each choice of groups in which the index's alternatives are left out;
    // none at all is the query as it is.
    (1u32..1 << mixed.len())
        .map(|choice| {
            let mut other = Query {
                groups: query.groups.clone(),
                warnings: Vec::new(),
            };
            for (bit, &at) in mixed.iter().enumerate() {
                if choice & (1 << bit) != 0 {
                    other.groups[at].alts.retain(|atom| !in_text(atom));
                }
            }
            other
        })
        .collect()
}

fn sort_hits(table: &FileTable, hits: &mut [Merged], key: SortKey, reverse: bool) {
    use std::cmp::Ordering as O;
    let by_name = |a: &Merged, b: &Merged| {
        table
            .key(a.index)
            .cmp(table.key(b.index))
            .then_with(|| table.name(a.index).cmp(table.name(b.index)))
    };
    let by_path = |a: &Merged, b: &Merged| {
        let (da, db) = (table.parent(a.index), table.parent(b.index));
        if da == db {
            O::Equal
        } else {
            let dirs = table.dirs();
            dirs[da as usize].key.cmp(&dirs[db as usize].key)
        }
    };
    let compare = |a: &Merged, b: &Merged| -> O {
        let primary = match key {
            SortKey::Relevance => b
                .score
                .total_cmp(&a.score)
                .then_with(|| table.mtime(b.index).cmp(&table.mtime(a.index))),
            SortKey::Name => by_name(a, b),
            SortKey::Path => by_path(a, b),
            SortKey::Size => table
                .is_dir(b.index)
                .cmp(&table.is_dir(a.index))
                .then_with(|| table.size(a.index).cmp(&table.size(b.index))),
            SortKey::Modified => table.mtime(a.index).cmp(&table.mtime(b.index)),
            SortKey::Type => table
                .is_dir(b.index)
                .cmp(&table.is_dir(a.index))
                .then_with(|| table.ext_str(a.index).cmp(table.ext_str(b.index))),
        };
        let primary = if reverse { primary.reverse() } else { primary };
        // Deterministic tie-breaks, independent of the direction.
        primary
            .then_with(|| by_name(a, b))
            .then_with(|| by_path(a, b))
            .then_with(|| a.index.cmp(&b.index))
    };
    hits.par_sort_unstable_by(compare);
}

/// The terms of a query that are matched against file names.
fn name_terms(query: &Query, options: &SearchOptions) -> Vec<String> {
    let default_scope = match options.mode {
        SearchMode::All => Scope::Any,
        SearchMode::Names => Scope::Name,
        SearchMode::Contents => Scope::Content,
    };
    let mut terms: Vec<String> = Vec::new();
    for atom in query.atoms().filter(|a| !a.negated) {
        if let AtomKind::Text { text, scope, .. } = &atom.kind {
            let scope = if *scope == Scope::Any {
                default_scope
            } else {
                *scope
            };
            // Not what names a folder further up (`in:video`), either:
            // it is not looked for in the name of the result.
            let in_name = !matches!(scope, Scope::Content | Scope::Folder);
            if in_name && !text.is_empty() && !terms.contains(text) {
                terms.push(text.clone());
            }
        }
    }
    terms
}

/// The wildcards of a query that are matched against the words of file
/// names.
fn name_globs(query: &Query, options: &SearchOptions) -> Vec<TokenGlob> {
    let mut globs = Vec::new();
    if options.mode == SearchMode::Contents {
        return globs;
    }
    for atom in query.atoms().filter(|a| !a.negated) {
        if let AtomKind::Glob { pattern, scope } = &atom.kind {
            if matches!(scope, Scope::Any | Scope::Name) {
                globs.extend(TokenGlob::new(pattern, options.match_case));
            }
        }
    }
    globs
}

/// Byte ranges of `name` matching any of `terms`, ignoring case and accents
/// (or exactly, with `match_case`), and of its words matching any of
/// `globs`. Sorted and disjoint.
pub fn highlight_name(
    name: &str,
    terms: &[String],
    globs: &[TokenGlob],
    match_case: bool,
) -> Vec<(usize, usize)> {
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for glob in globs {
        ranges.extend(glob.find_words(name));
    }
    if terms.is_empty() && ranges.is_empty() {
        return ranges;
    }
    if match_case {
        for term in terms.iter().filter(|t| !t.is_empty()) {
            ranges.extend(
                name.match_indices(term.as_str())
                    .map(|(i, m)| (i, i + m.len())),
            );
        }
    } else {
        // Fold the name, remembering which original character produced each
        // folded byte.
        let mut folded = String::with_capacity(name.len());
        let mut origin: Vec<(u32, u32)> = Vec::with_capacity(name.len());
        for (pos, c) in name.char_indices() {
            let before = folded.len();
            fold_char(c, &mut folded);
            let span = (pos as u32, (pos + c.len_utf8()) as u32);
            origin.extend(std::iter::repeat_n(span, folded.len() - before));
        }
        let mut needle = String::new();
        for term in terms {
            needle.clear();
            for c in term.chars() {
                fold_char(c, &mut needle);
            }
            if needle.is_empty() {
                continue;
            }
            for pos in memchr::memmem::find_iter(folded.as_bytes(), needle.as_bytes()) {
                let start = origin[pos].0 as usize;
                let end = origin[pos + needle.len() - 1].1 as usize;
                ranges.push((start, end));
            }
        }
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    merged
}

/// A one-line excerpt of a document showing where the query matched.
/// `None` when the document has no indexed text.
pub fn snippet(
    content: &ContentIndex,
    plan: &ContentPlan,
    id: u64,
    max_bytes: usize,
) -> Result<Option<Snippet>, ContentError> {
    let Some(text) = content.text(id)? else {
        return Ok(None);
    };
    let matches = plan.matcher.find(&text, 64);
    Ok(Some(make_snippet(&text, &matches, max_bytes)))
}

/// The text of a document with all query matches located.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Preview {
    /// Pages are separated by a line break here; where they begin is in
    /// `page_starts`.
    pub text: String,
    /// Byte ranges of `text` to highlight; sorted and disjoint.
    pub highlights: Vec<(usize, usize)>,
    /// The document was longer than the requested maximum.
    pub truncated: bool,
    /// Where in `text` the second and every further page begins, for
    /// documents that have pages (PDF files, faxes). Ascending.
    pub page_starts: Vec<usize>,
}

impl Preview {
    /// The page (counted from 1) that the byte at `offset` is on.
    pub fn page_at(&self, offset: usize) -> usize {
        1 + self.page_starts.partition_point(|&start| start <= offset)
    }

    /// The bytes of `text` that are page `page` (counted from 1).
    pub fn page_range(&self, page: usize) -> std::ops::Range<usize> {
        let start = match page {
            0 | 1 => 0,
            _ => self
                .page_starts
                .get(page - 2)
                .copied()
                .unwrap_or(self.text.len()),
        };
        let end = self
            .page_starts
            .get(page.max(1) - 1)
            // Without the line break that stands for the page break.
            .map_or(self.text.len(), |next| next - 1);
        start..end.max(start)
    }

    pub fn page_count(&self) -> usize {
        self.page_starts.len() + 1
    }
}

/// Load a document's text (at most `max_bytes`) and locate up to
/// `max_matches` query matches in it.
pub fn preview(
    content: &ContentIndex,
    plan: &ContentPlan,
    id: u64,
    max_bytes: usize,
    max_matches: usize,
) -> Result<Option<Preview>, ContentError> {
    let Some(mut text) = content.text(id)? else {
        return Ok(None);
    };
    let truncated = text.len() > max_bytes;
    if truncated {
        let mut cut = max_bytes;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
    }
    let highlights = merge_ranges(&plan.matcher.find(&text, max_matches));
    // Page breaks are kept in the index as form feeds: one byte, as is the
    // line break put in their place, so the ranges stay where they are.
    let page_starts: Vec<usize> = memchr::memchr_iter(PAGE_BREAK as u8, text.as_bytes())
        .map(|at| at + 1)
        .collect();
    if !page_starts.is_empty() {
        text = text.replace(PAGE_BREAK, "\n");
    }
    Ok(Some(Preview {
        text,
        highlights,
        truncated,
        page_starts,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filetypes::ContentKind;
    use crate::table::{ContentState, Meta};

    const NOW: Now = Now {
        unix_secs: 1_715_774_400,
        offset_secs: 0,
    };
    const NOW_NS: i64 = 1_715_774_400 * 1_000_000_000;
    const DAY_NS: i64 = 86_400 * 1_000_000_000;

    fn sep(s: &str) -> String {
        s.replace('/', std::path::MAIN_SEPARATOR_STR)
    }

    struct Fixture {
        _tmp: tempfile::TempDir,
        table: FileTable,
        content: ContentIndex,
    }

    /// (path, size, age in days, text)
    const FILES: &[(&str, u64, i64, Option<&str>)] = &[
        (
            "Taxes/return-2023.pdf",
            5000,
            400,
            Some("Tax return for 2023. Total income 50000."),
        ),
        (
            "Taxes/notes.txt",
            100,
            3,
            Some("Remember to file the report before April."),
        ),
        (
            "Work/Report Final.docx",
            20000,
            1,
            Some("Quarterly report. Revenue is up. Final version."),
        ),
        (
            "Work/report-draft.docx",
            15000,
            10,
            Some("Quarterly report. DRAFT - do not distribute."),
        ),
        (
            "Work/Budget.xlsx",
            9000,
            40,
            Some("Budget\nRent 1200\nReport costs 300"),
        ),
        (
            "Work/meeting.txt",
            300,
            2,
            Some("Agenda: budget review, hiring, quarterly numbers."),
        ),
        ("Photos/report.png", 500000, 5, None),
        ("Photos/IMG_0001.jpg", 3000000, 500, None),
        (
            "src/main.rs",
            800,
            2,
            Some("fn main() { println!(\"hello world\"); }"),
        ),
        ("empty.txt", 0, 0, Some("")),
    ];

    fn fixture() -> Fixture {
        fixture_of(FILES)
    }

    fn fixture_of(files: &[(&str, u64, i64, Option<&str>)]) -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let content = ContentIndex::open(&tmp.path().join("content")).unwrap();
        content.begin_write(1, 32 << 20).unwrap();
        let mut table = FileTable::new();
        let root = table.ensure_root(&sep("/r"));
        let mut dropped = Vec::new();
        for (path, size, age, text) in files {
            let parts: Vec<&str> = path.split('/').collect();
            let mut dir = root;
            for (i, part) in parts.iter().enumerate() {
                let last = i + 1 == parts.len();
                let meta = if last {
                    Meta {
                        is_dir: false,
                        size: *size,
                        mtime: NOW_NS - age * DAY_NS,
                        kind: text.map(|_| ContentKind::Text),
                        online: false,
                    }
                } else {
                    Meta {
                        is_dir: true,
                        size: 0,
                        mtime: NOW_NS - 1000 * DAY_NS,
                        kind: None,
                        online: false,
                    }
                };
                let up = table.upsert(dir, part, meta, &mut dropped);
                if !last {
                    dir = table.dir_of_entry(up.index).unwrap();
                } else if let Some(text) = text {
                    content
                        .add(table.id(up.index), part, table.dir_path(up.index), text)
                        .unwrap();
                    table.set_content_state(up.index, ContentState::Indexed);
                }
            }
        }
        content.commit().unwrap();
        Fixture {
            _tmp: tmp,
            table,
            content,
        }
    }

    impl Fixture {
        fn run(&self, request: &SearchRequest) -> SearchResults {
            let cancel = AtomicBool::new(false);
            search(&self.table, Some(&self.content), request, NOW, &cancel).unwrap()
        }

        fn names_of(&self, results: &SearchResults) -> Vec<String> {
            results
                .hits
                .iter()
                .map(|h| {
                    let idx = self.table.index_of_id(h.id).unwrap();
                    self.table.name(idx).to_string()
                })
                .collect()
        }

        fn find(&self, text: &str) -> Vec<String> {
            self.find_mode(text, SearchMode::All)
        }

        fn find_mode(&self, text: &str, mode: SearchMode) -> Vec<String> {
            let request = SearchRequest {
                text: text.into(),
                options: SearchOptions {
                    mode,
                    ..Default::default()
                },
                ..Default::default()
            };
            self.names_of(&self.run(&request))
        }
    }

    #[test]
    fn name_matches_rank_above_content_matches() {
        let f = fixture();
        let request = SearchRequest {
            text: "report".into(),
            ..Default::default()
        };
        let results = f.run(&request);
        let names = f.names_of(&results);
        // Name matches first: the exact name, then prefixes by recency.
        assert_eq!(
            &names[..3],
            ["report.png", "Report Final.docx", "report-draft.docx"]
        );
        // Content-only matches follow, by text relevance.
        let mut rest = names[3..].to_vec();
        rest.sort();
        assert_eq!(rest, ["Budget.xlsx", "notes.txt"]);
        assert_eq!(results.name_hits, 3);
        assert_eq!(results.content_hits, 4);
        assert!(results.hits[0].name_match() && !results.hits[0].content_match());
        assert!(results.hits[1].name_match() && results.hits[1].content_match());
        assert!(!results.hits[3].name_match() && results.hits[3].content_match());
        assert_eq!(results.name_terms, ["report"]);
    }

    #[test]
    fn a_name_that_is_the_search_comes_before_names_helped_by_their_text() {
        // Each file in the folder is found by its name: `bits` and `bobs` are
        // in the folder's name, `and` is in the file's. The text has the
        // words too, and where the index holds many documents, among which
        // `bits` and `bobs` are rare, the text scores high: a letter to Bits
        // and Bobs most of all. The folder has no text.
        let filler: Vec<(String, String)> = (0..3000)
            .map(|i| (format!("Other/doc{i}.txt"), format!("words {i} and more")))
            .collect();
        let mut files: Vec<(&str, u64, i64, Option<&str>)> = vec![
            (
                "Bits and Bobs/Taxes/2025/Sandy 2024 Assessment.pdf",
                1,
                10,
                Some("box 52 on all slips and box 34 on all slips and more"),
            ),
            (
                "Bits and Bobs/Notes/Island notes.pdf",
                1,
                10,
                Some("bobsleigh and island and sea"),
            ),
            (
                "Bits and Bobs/Letters/Thank you and welcome.pdf",
                1,
                10,
                Some("Dear Bits and Bobs, welcome! Bits, Bobs: thank you, from Bits's and Bobs's friends"),
            ),
            (
                "Bits and Bobs/Papers/Terms and Conditions.pdf",
                1,
                10,
                Some("the terms and the conditions and more"),
            ),
            ("Bits and Bobs/Notes/handout one.pdf", 1, 20, Some("nothing")),
            (
                "Bits and Bobs/Notes/handout two.pdf",
                1,
                20,
                Some("bobbin and more"),
            ),
        ];
        for (path, text) in &filler {
            files.push((path, 1, 50, Some(text)));
        }
        let f = fixture_of(&files);
        let names = f.find("bits and bobs");
        assert_eq!(names[0], "Bits and Bobs");
        // Names that match about as well are put in order by their text.
        let pos = |n: &str| names.iter().position(|h| h == n).unwrap();
        assert!(pos("handout two.pdf") < pos("handout one.pdf"));
    }

    #[test]
    fn modes() {
        let f = fixture();
        assert_eq!(f.find_mode("budget", SearchMode::Names), ["Budget.xlsx"]);
        let mut by_content = f.find_mode("budget", SearchMode::Contents);
        by_content.sort();
        assert_eq!(by_content, ["Budget.xlsx", "meeting.txt"]);
        assert_eq!(f.find("budget"), ["Budget.xlsx", "meeting.txt"]);
        assert_eq!(f.find("name:budget"), ["Budget.xlsx"]);
        assert_eq!(f.find("content:hiring"), ["meeting.txt"]);
    }

    #[test]
    fn filters_apply_to_both_sides() {
        let f = fixture();
        assert_eq!(
            f.find("report ext:docx"),
            ["Report Final.docx", "report-draft.docx"]
        );
        assert_eq!(f.find("report ext:txt"), ["notes.txt"]);
        assert_eq!(f.find("report size:>400kb"), ["report.png"]);
        assert_eq!(
            f.find("quarterly path:work modified:5d"),
            ["meeting.txt", "Report Final.docx"]
        );
        assert_eq!(f.find("quarterly type:text"), ["meeting.txt"]);
        assert_eq!(f.find("report folder:"), Vec::<String>::new());
    }

    #[test]
    fn a_filter_narrows_what_is_found() {
        let f = fixture();
        let run = |text: &str, filter: &str, options: SearchOptions| {
            f.run(&SearchRequest {
                text: text.into(),
                filter: filter.into(),
                options,
                ..Default::default()
            })
        };
        let found = |text: &str, filter: &str| {
            let mut names = f.names_of(&run(text, filter, SearchOptions::default()));
            names.sort();
            names
        };
        // Names and contents alike, as if the filter had been typed.
        assert_eq!(found("report", "").len(), 5);
        assert_eq!(
            found("report", "ext:docx"),
            ["Report Final.docx", "report-draft.docx"]
        );
        assert_eq!(found("report", "type:image"), ["report.png"]);
        assert_eq!(found("report", "ext:txt"), ["notes.txt"]);
        assert_eq!(found("report", "folder:"), Vec::<String>::new());
        // Without a search, the filter is the search.
        assert_eq!(found("", "type:image"), ["IMG_0001.jpg", "report.png"]);
        assert_eq!(found("  ", " ext:xlsx "), ["Budget.xlsx"]);
        // A filter may be more than one word of the search language.
        assert_eq!(
            found("report", "ext:png | ext:xlsx"),
            ["Budget.xlsx", "report.png"]
        );
        assert_eq!(found("", "type:image size:>1mb"), ["IMG_0001.jpg"]);
        assert_eq!(found("report", "-draft ext:docx"), ["Report Final.docx"]);
        // It is not part of a regular expression that is typed.
        let regex = SearchOptions {
            regex: true,
            ..Default::default()
        };
        assert_eq!(
            f.names_of(&run("^[Rr]eport", "ext:png", regex)),
            ["report.png"]
        );
        // What it cannot mean is said, and finds nothing.
        let results = run("report", "type:spaceship", SearchOptions::default());
        assert!(results.hits.is_empty());
        assert_eq!(results.warnings.len(), 1, "{:?}", results.warnings);
    }

    #[test]
    fn a_folder_narrows_names_and_contents() {
        let f = fixture();
        let found = |text: &str, filter: &str| {
            let results = f.run(&SearchRequest {
                text: text.into(),
                filter: filter.into(),
                ..Default::default()
            });
            assert_eq!(results.warnings, Vec::<String>::new(), "{text} / {filter}");
            let mut names = f.names_of(&results);
            names.sort();
            names
        };
        // "quarterly" is in the text of three files, all of them in Work;
        // "report" is in names and texts all over.
        let work = ["Report Final.docx", "meeting.txt", "report-draft.docx"];
        assert_eq!(found("quarterly in:/r/Work", ""), work);
        assert_eq!(found("quarterly", "in:/r/Work"), work);
        assert_eq!(found("quarterly in:work/", ""), work);
        // By the folder's name alone, in what is typed and in a filter.
        assert_eq!(found("quarterly in:work", ""), work);
        assert_eq!(found("quarterly in:wor", ""), work);
        assert_eq!(found("quarterly", "in:work"), work);
        assert_eq!(found("quarterly", "in:!work"), Vec::<String>::new());
        assert_eq!(found("quarterly in:photos;taxes", ""), Vec::<String>::new());
        assert_eq!(
            found("report in:photos;taxes", ""),
            ["notes.txt", "report.png"]
        );
        assert_eq!(
            found("report", "in:taxes | ext:png"),
            ["notes.txt", "report.png"]
        );
        assert_eq!(found("quarterly", "in:!/r/Work"), Vec::<String>::new());
        assert_eq!(found("quarterly NOT in:/r/Work", ""), Vec::<String>::new());
        assert_eq!(
            found("report", "in:/r/Taxes;/r/Photos"),
            ["notes.txt", "report.png"]
        );
        assert_eq!(found("report in:/r;!/r/Work;!/r/Photos", ""), ["notes.txt"]);
        assert_eq!(
            found("report", "ext:txt | in:/r/Photos"),
            ["notes.txt", "report.png"]
        );
        // Without a search, a folder lists what is in it.
        assert_eq!(found("", "in:/r/Photos"), ["IMG_0001.jpg", "report.png"]);
        assert_eq!(
            found("", "in:/r/Work ext:txt;xlsx"),
            ["Budget.xlsx", "meeting.txt"]
        );
        // Kinds of files, several of them and all but some.
        assert_eq!(
            found("report", "type:image;text"),
            ["notes.txt", "report.png"]
        );
        assert_eq!(found("report", "type:doc ext:!docx"), ["Budget.xlsx"]);
        assert_eq!(
            found("report NOT ext:docx AND NOT type:image", ""),
            ["Budget.xlsx", "notes.txt"]
        );
        assert_eq!(found("report", "type:!doc;!image"), ["notes.txt"]);
    }

    #[test]
    fn folders_that_would_have_to_be_files_are_explained() {
        let f = fixture();
        let run = |text: &str, filter: &str| {
            f.run(&SearchRequest {
                text: text.into(),
                filter: filter.into(),
                ..Default::default()
            })
        };
        // In what is typed, in a filter, and between the two.
        for (text, filter) in [
            ("folder:work ext:docx", ""),
            ("", "folder:work ext:docx"),
            ("ext:docx", "folder:"),
            ("folder:work", "type:document"),
        ] {
            let results = run(text, filter);
            assert!(results.hits.is_empty(), "{text} / {filter}");
            assert_eq!(results.warnings.len(), 1, "{text} / {filter}");
            assert!(
                results.warnings[0].contains("\u{201c}in:\u{201d} instead"),
                "{:?}",
                results.warnings
            );
        }
        // Which is what finds them, by the folder's name or by its path.
        for inside in [
            "in:work ext:docx",
            "in:work/ ext:docx",
            "in:/r/Work ext:docx",
        ] {
            let results = run(inside, "");
            assert_eq!(results.hits.len(), 2, "{inside}");
            assert!(results.warnings.is_empty(), "{inside}");
        }
        // A path after a space is one thing to put right, not two.
        let results = run("in: /r/Work ext:docx", "");
        assert_eq!(results.warnings.len(), 1, "{:?}", results.warnings);
        assert!(results.warnings[0].ends_with("in:/r/Work"));
        // What `folder:` with a path meant once is said where it is used
        // so: under a filter that is such a path, too.
        for (text, filter) in [("report folder:/r/Work", ""), ("report", "folder:/r/Work")] {
            let results = run(text, filter);
            assert_eq!(results.warnings.len(), 1, "{text} / {filter}");
            assert!(
                results.warnings[0].ends_with("instead: in:/r/Work"),
                "{:?}",
                results.warnings
            );
        }
        // A folder that is not there is said to be missing, once.
        let results = run("report", "in:/r/Wrok");
        assert!(results.hits.is_empty());
        assert_eq!(
            results.warnings,
            ["There is no folder \u{201c}/r/Wrok\u{201d} in the index."]
        );
        let results = run("report", "in:wrok");
        assert!(results.hits.is_empty());
        assert_eq!(
            results.warnings,
            ["There is no folder named like \u{201c}wrok\u{201d} in the index."]
        );
    }

    #[test]
    fn a_misspelt_word_is_corrected_in_a_folder() {
        let f = fixture();
        let run = |text: &str| {
            let results = f.run(&SearchRequest {
                text: text.into(),
                ..Default::default()
            });
            let mut names = f.names_of(&results);
            names.sort();
            (names, results.corrections.len())
        };
        assert_eq!(
            run("reprot in:/r/Taxes;/r/Photos"),
            (vec!["notes.txt".to_string(), "report.png".to_string()], 1)
        );
        assert_eq!(
            run("reprot in:taxes;photos"),
            (vec!["notes.txt".to_string(), "report.png".to_string()], 1)
        );
        // The name of the folder to look in may be the misspelt word.
        assert_eq!(run("report in:phtoos"), (vec!["report.png".to_string()], 1));
        assert_eq!(
            run("in:phtoos"),
            (
                vec!["IMG_0001.jpg".to_string(), "report.png".to_string()],
                1
            )
        );
        // The name of a folder stays the name of a folder.
        assert_eq!(run("folder:phtoos"), (vec!["Photos".to_string()], 1));
        assert_eq!(run("file:phtoos"), (Vec::new(), 0));
    }

    #[test]
    fn a_misspelt_word_is_corrected_under_a_filter() {
        let f = fixture();
        let run = |text: &str, filter: &str| {
            f.run(&SearchRequest {
                text: text.into(),
                filter: filter.into(),
                ..Default::default()
            })
        };
        let results = run("reprot", "ext:docx");
        let mut names = f.names_of(&results);
        names.sort();
        assert_eq!(names, ["Report Final.docx", "report-draft.docx"]);
        assert_eq!(results.corrections.len(), 1);
        assert_eq!(results.corrections[0].typed, "reprot");
        // The words of a filter are somebody's considered words.
        let results = run("report", "quartely");
        assert!(results.hits.is_empty());
        assert!(results.corrections.is_empty());
        let results = run("", "reprot");
        assert!(results.hits.is_empty());
        assert!(results.corrections.is_empty());
    }

    #[test]
    fn negation_covers_names_and_contents() {
        let f = fixture();
        // "draft" is in the name of one file and the text of the same one.
        let sorted = |mut v: Vec<String>| {
            v.sort();
            v
        };
        assert_eq!(
            sorted(f.find("report -draft")),
            [
                "Budget.xlsx",
                "Report Final.docx",
                "notes.txt",
                "report.png"
            ]
        );
        // "revenue" occurs only in the *text* of Report Final.docx: the
        // file is excluded although it matches by name.
        assert_eq!(
            sorted(f.find("report -revenue")),
            [
                "Budget.xlsx",
                "notes.txt",
                "report-draft.docx",
                "report.png"
            ]
        );
    }

    #[test]
    fn a_word_with_an_excluded_word() {
        const FILES: &[(&str, u64, i64, Option<&str>)] = &[
            ("a.txt", 28, 1, Some("renovation plan with invoice")),
            ("b.txt", 25, 1, Some("renovation of the kitchen")),
            ("renovation.txt", 12, 1, Some("nothing here")),
        ];
        let f = fixture_of(FILES);
        let all = SearchOptions::default();
        // Sorted names; nothing may be found by way of a similar word.
        let found = |f: &Fixture, text: &str, options: SearchOptions| {
            let (names, corrections) = f.corrected(text, options);
            assert!(corrections.is_empty(), "{text}: {corrections:?}");
            names
        };

        assert_eq!(
            found(&f, "renovation", all),
            ["a.txt", "b.txt", "renovation.txt"]
        );
        assert_eq!(found(&f, "-invoice", all), ["b.txt", "renovation.txt"]);
        // The word anywhere — one file has it in its name, one in its text —
        // and the excluded word nowhere.
        for text in [
            "renovation -invoice",
            "renovation !invoice",
            "-invoice renovation",
            "renovation -invoice ext:txt",
            "renovation -invoice file:",
            "renovation -content:invoice",
        ] {
            assert_eq!(found(&f, text, all), ["b.txt", "renovation.txt"], "{text}");
        }
        assert_eq!(found(&f, "content:renovation -invoice", all), ["b.txt"]);
        assert_eq!(found(&f, "name:renovation -plan", all), ["renovation.txt"]);
        // Both halves are counted as what they are.
        let results = f.run(&SearchRequest {
            text: "renovation -invoice".into(),
            ..Default::default()
        });
        assert_eq!((results.name_hits, results.content_hits), (1, 1));
        assert_eq!(results.name_terms, ["renovation"]);
        // Each side on its own, and with the other ways of matching.
        let names_only = SearchOptions {
            mode: SearchMode::Names,
            ..all
        };
        assert_eq!(
            found(&f, "renovation -invoice", names_only),
            ["renovation.txt"]
        );
        let contents_only = SearchOptions {
            mode: SearchMode::Contents,
            ..all
        };
        assert_eq!(found(&f, "renovation -invoice", contents_only), ["b.txt"]);
        for options in [
            SearchOptions {
                whole_word: true,
                ..all
            },
            SearchOptions {
                match_case: true,
                ..all
            },
            SearchOptions {
                no_fuzzy: true,
                ..all
            },
        ] {
            assert_eq!(
                found(&f, "renovation -invoice", options),
                ["b.txt", "renovation.txt"],
                "{options:?}"
            );
        }
        // Between quotes the same characters are a phrase, which no file has.
        assert!(found(&f, "\"renovation -invoice\"", all).is_empty());

        // One more file, which has the excluded word in its name only;
        // a.txt has it in its text only.
        let mut files = FILES.to_vec();
        files.push(("invoice-scan.txt", 19, 1, Some("renovation receipts")));
        let f = fixture_of(&files);
        assert_eq!(found(&f, "renovation", all).len(), 4);
        for text in [
            "renovation -invoice",
            "renovation !invoice",
            "renovation -invoice ext:txt",
        ] {
            assert_eq!(found(&f, text, all), ["b.txt", "renovation.txt"], "{text}");
        }
        // In the name only.
        assert_eq!(
            found(&f, "renovation -scan", all),
            ["a.txt", "b.txt", "renovation.txt"]
        );
        // In the text only.
        assert_eq!(
            found(&f, "renovation -kitchen", all),
            ["a.txt", "invoice-scan.txt", "renovation.txt"]
        );
        assert_eq!(
            found(&f, "renovation -content:invoice", all),
            ["b.txt", "invoice-scan.txt", "renovation.txt"]
        );
    }

    #[test]
    fn terms_spread_over_folder_name_and_text() {
        let f = fixture();
        assert_eq!(f.find("taxes income"), ["return-2023.pdf"]);
        assert_eq!(f.find("budget rent"), ["Budget.xlsx"]);
        assert_eq!(f.find("work quarterly final"), ["Report Final.docx"]);
    }

    #[test]
    fn empty_query_lists_everything_newest_first() {
        let f = fixture();
        let all = f.find("");
        assert_eq!(all.len(), f.table.live_count());
        assert_eq!(&all[..3], ["empty.txt", "Report Final.docx", "main.rs"]);
    }

    #[test]
    fn sorting() {
        let f = fixture();
        let sorted = |sort: SortKey, reverse: bool| {
            let request = SearchRequest {
                text: "file: ext:docx;txt;rs".into(),
                sort,
                reverse,
                ..Default::default()
            };
            f.names_of(&f.run(&request))
        };
        assert_eq!(
            sorted(SortKey::Name, false),
            [
                "empty.txt",
                "main.rs",
                "meeting.txt",
                "notes.txt",
                "Report Final.docx",
                "report-draft.docx"
            ]
        );
        assert_eq!(sorted(SortKey::Name, true)[0], "report-draft.docx");
        assert_eq!(sorted(SortKey::Size, false)[0], "empty.txt");
        assert_eq!(sorted(SortKey::Size, true)[0], "Report Final.docx");
        assert_eq!(sorted(SortKey::Modified, true)[0], "empty.txt");
        assert_eq!(sorted(SortKey::Modified, false)[0], "report-draft.docx");
        assert_eq!(sorted(SortKey::Type, false)[0], "Report Final.docx");
        assert_eq!(
            sorted(SortKey::Path, false),
            [
                "empty.txt",
                "main.rs",
                "notes.txt",
                "meeting.txt",
                "Report Final.docx",
                "report-draft.docx"
            ]
        );
    }

    #[test]
    fn stale_content_hits_are_dropped() {
        let mut f = fixture();
        let idx = f.table.find_path(&sep("/r/Taxes/notes.txt")).unwrap();
        f.table.remove(idx, &mut Vec::new());
        // The document is still in the content index but no longer in the table.
        assert_eq!(
            f.find_mode("april", SearchMode::Contents),
            Vec::<String>::new()
        );
    }

    #[test]
    fn works_without_content_index() {
        let f = fixture();
        let cancel = AtomicBool::new(false);
        let request = SearchRequest {
            text: "report".into(),
            ..Default::default()
        };
        let results = search(&f.table, None, &request, NOW, &cancel).unwrap();
        assert_eq!(results.hits.len(), 3);
        assert_eq!(results.content_hits, 0);
    }

    #[test]
    fn cancellation() {
        let f = fixture();
        let cancel = AtomicBool::new(true);
        let request = SearchRequest {
            text: "report".into(),
            ..Default::default()
        };
        assert!(matches!(
            search(&f.table, Some(&f.content), &request, NOW, &cancel),
            Err(SearchError::Cancelled)
        ));
    }

    #[test]
    fn warnings_are_collected_once() {
        let f = fixture();
        let request = SearchRequest {
            text: "regex:(oops".into(),
            ..Default::default()
        };
        let results = f.run(&request);
        assert!(results.hits.is_empty());
        assert_eq!(results.warnings.len(), 1, "{:?}", results.warnings);
    }

    #[test]
    fn snippets_and_previews() {
        let f = fixture();
        let request = SearchRequest {
            text: "quarterly reven".into(),
            ..Default::default()
        };
        let results = f.run(&request);
        assert_eq!(f.names_of(&results), ["Report Final.docx"]);
        let id = results.hits[0].id;
        let s = snippet(&f.content, &results.plan, id, 200)
            .unwrap()
            .unwrap();
        let marked: Vec<&str> = s.highlights.iter().map(|&(a, b)| &s.text[a..b]).collect();
        assert_eq!(marked, ["Quarterly", "Revenue"]);
        let p = preview(&f.content, &results.plan, id, 20, 100)
            .unwrap()
            .unwrap();
        assert!(p.truncated);
        assert_eq!(p.text, "Quarterly report. Re");
        assert_eq!(p.highlights, [(0, 9)]);
        // Files without indexed text have no snippet.
        let mut table = f.table;
        let png = table.find_path(&sep("/r/Photos/report.png")).unwrap();
        let png = table.id(png);
        assert_eq!(snippet(&f.content, &results.plan, png, 200).unwrap(), None);
    }

    #[test]
    fn previews_know_their_pages() {
        let f = fixture_of(&[
            (
                "scan.pdf",
                100,
                1,
                Some("Harbour ledger\nof the Pelican\u{c}\u{c}The lighthouse keeper\u{c}counted the pelican twice"),
            ),
            ("plain.txt", 100, 1, Some("one pelican\nand another")),
        ]);
        let results = f.run(&SearchRequest {
            text: "pelican".into(),
            ..Default::default()
        });
        let id_of = |name: &str| {
            results
                .hits
                .iter()
                .map(|hit| hit.id)
                .find(|&id| f.table.info(f.table.index_of_id(id).unwrap()).name == name)
                .unwrap()
        };
        let p = preview(&f.content, &results.plan, id_of("scan.pdf"), 1 << 20, 100)
            .unwrap()
            .unwrap();
        // Page breaks read as line breaks; the matches are where they were.
        assert_eq!(
            p.text,
            "Harbour ledger\nof the Pelican\n\nThe lighthouse keeper\ncounted the pelican twice"
        );
        let marked: Vec<&str> = p.highlights.iter().map(|&(a, b)| &p.text[a..b]).collect();
        assert_eq!(marked, ["Pelican", "pelican"]);
        assert_eq!(p.page_count(), 4);
        let pages: Vec<usize> = p.highlights.iter().map(|&(a, _)| p.page_at(a)).collect();
        assert_eq!(pages, [1, 4]);
        assert_eq!(&p.text[p.page_range(1)], "Harbour ledger\nof the Pelican");
        assert_eq!(&p.text[p.page_range(2)], "");
        assert_eq!(&p.text[p.page_range(3)], "The lighthouse keeper");
        assert_eq!(&p.text[p.page_range(4)], "counted the pelican twice");
        assert_eq!(&p.text[p.page_range(5)], "");
        assert_eq!(p.page_at(0), 1);
        assert_eq!(p.page_at(p.text.len()), 4);
        // Lines are counted through the pages.
        let lines = crate::textmatch::match_lines(&p.text, &p.highlights, 10, 200);
        let numbers: Vec<(usize, usize)> = lines
            .iter()
            .map(|line| (line.number, p.page_at(line.start)))
            .collect();
        assert_eq!(numbers, [(2, 1), (5, 4)]);

        let p = preview(&f.content, &results.plan, id_of("plain.txt"), 1 << 20, 100)
            .unwrap()
            .unwrap();
        assert!(p.page_starts.is_empty());
        assert_eq!(p.page_count(), 1);
        assert_eq!(p.page_at(20), 1);
        assert_eq!(p.page_range(1), 0..p.text.len());
    }

    impl Fixture {
        /// Sorted names found, and the corrections that were applied.
        fn corrected(
            &self,
            text: &str,
            options: SearchOptions,
        ) -> (Vec<String>, Vec<(String, Vec<String>)>) {
            let results = self.run(&SearchRequest {
                text: text.into(),
                options,
                ..Default::default()
            });
            let mut names = self.names_of(&results);
            names.sort();
            let corrections = results
                .corrections
                .iter()
                .map(|c| (c.typed.clone(), c.used.clone()))
                .collect();
            (names, corrections)
        }
    }

    fn fixed(typed: &str, used: &[&str]) -> Vec<(String, Vec<String>)> {
        vec![(
            typed.to_string(),
            used.iter().map(|u| u.to_string()).collect(),
        )]
    }

    #[test]
    fn misspelt_words_are_corrected_when_nothing_is_found() {
        let f = fixture();
        let all = SearchOptions::default();

        // A word that only occurs in document text.
        let (names, corrections) = f.corrected("quartely", all);
        assert_eq!(
            names,
            ["Report Final.docx", "meeting.txt", "report-draft.docx"]
        );
        assert_eq!(corrections, fixed("quartely", &["quarterly"]));

        // A word in a file name and in text: both sides are searched.
        let (names, corrections) = f.corrected("budgte", all);
        assert_eq!(names, ["Budget.xlsx", "meeting.txt"]);
        assert_eq!(corrections, fixed("budgte", &["budget"]));

        // Highlighting follows the corrected words.
        let results = f.run(&SearchRequest {
            text: "budgte".into(),
            ..Default::default()
        });
        assert_eq!(results.name_terms, ["budget"]);
        assert_eq!(results.name_hits, 1);
        assert_eq!(results.content_hits, 2);

        // Each side on its own.
        let names_only = SearchOptions {
            mode: SearchMode::Names,
            ..all
        };
        let (names, corrections) = f.corrected("budgte", names_only);
        assert_eq!(names, ["Budget.xlsx"]);
        assert_eq!(corrections, fixed("budgte", &["budget"]));
        let (names, _) = f.corrected("IMG_0010", names_only);
        assert!(names.is_empty(), "numbers are not guessed: {names:?}");
        let contents_only = SearchOptions {
            mode: SearchMode::Contents,
            ..all
        };
        let (names, _) = f.corrected("wrold", contents_only);
        assert_eq!(names, ["main.rs"]);
    }

    #[test]
    fn only_words_that_match_nothing_are_corrected() {
        let f = fixture();
        let all = SearchOptions::default();

        // Both words exist, but never together: that is not a typo.
        let (names, corrections) = f.corrected("budget hello", all);
        assert!(names.is_empty() && corrections.is_empty());

        // The misspelt word is replaced, the other one kept.
        let (names, corrections) = f.corrected("quartely revenue", all);
        assert_eq!(names, ["Report Final.docx"]);
        assert_eq!(corrections, fixed("quartely", &["quarterly"]));

        // A correction that still finds nothing is not reported.
        let (names, corrections) = f.corrected("budget wrold", all);
        assert!(names.is_empty() && corrections.is_empty());

        // Filters keep applying.
        let (names, _) = f.corrected("ext:docx quartely", all);
        assert_eq!(names, ["Report Final.docx", "report-draft.docx"]);
        let (names, corrections) = f.corrected("ext:pdf quartely", all);
        assert!(names.is_empty() && corrections.is_empty());

        // Alternatives are corrected one by one.
        let (names, corrections) = f.corrected("wrold | zzzzqq", all);
        assert_eq!(names, ["main.rs"]);
        assert_eq!(corrections, fixed("wrold", &["world"]));
    }

    #[test]
    fn words_still_being_typed_are_corrected_by_their_beginning() {
        let f = fixture();
        let all = SearchOptions::default();
        // No word is one edit from "quartel", but "quarter…" begins one.
        let (names, corrections) = f.corrected("quartel", all);
        assert_eq!(
            names,
            ["Report Final.docx", "meeting.txt", "report-draft.docx"]
        );
        assert_eq!(corrections, fixed("quartel", &["quarterly"]));
        // Whole-word searches only accept whole words.
        let whole = SearchOptions {
            whole_word: true,
            ..all
        };
        let (names, corrections) = f.corrected("quartel", whole);
        assert!(names.is_empty() && corrections.is_empty());
        let (names, _) = f.corrected("quartely", whole);
        assert_eq!(names.len(), 3);
    }

    #[test]
    fn a_word_is_found_inside_words_when_it_begins_none() {
        let f = fixture_of(&[
            (
                "camel.js",
                100,
                1,
                Some("function getUserName() { return fetchAccountBalance(); }"),
            ),
            (
                "police.txt",
                100,
                2,
                Some("Die Krankenversicherung, die Lebensversicherung und die Krankenversicherung"),
            ),
            (
                "sheet.txt",
                100,
                3,
                Some("only a balance sheet, and a quarterly one"),
            ),
        ]);
        let all = SearchOptions::default();
        let inside = |text: &str, options: SearchOptions| {
            let results = f.run(&SearchRequest {
                text: text.into(),
                options,
                ..Default::default()
            });
            let mut names = f.names_of(&results);
            names.sort();
            let held: Vec<(String, Vec<String>, bool)> = results
                .corrections
                .iter()
                .map(|c| (c.typed.clone(), c.used.clone(), c.inside))
                .collect();
            (names, held)
        };
        let held = |typed: &str, used: &[&str]| {
            vec![(
                typed.to_string(),
                used.iter().map(|u| u.to_string()).collect::<Vec<_>>(),
                true,
            )]
        };

        // The end of a word of a program, and the end of a compound.
        let (names, notes) = inside("accountbalance", all);
        assert_eq!(names, ["camel.js"]);
        assert_eq!(notes, held("accountbalance", &["fetchaccountbalance"]));
        let (names, notes) = inside("AccountBalance", all);
        assert_eq!(names, ["camel.js"]);
        assert_eq!(notes, held("accountbalance", &["fetchaccountbalance"]));
        // The middle of one; the words that hold it, the most common first.
        let (names, notes) = inside("versicher", all);
        assert_eq!(names, ["police.txt"]);
        assert_eq!(
            notes,
            held("versicher", &["krankenversicherung", "lebensversicherung"])
        );
        // In the text only, where that is what is searched.
        let (names, notes) = inside("content:username", all);
        assert_eq!(names, ["camel.js"]);
        assert_eq!(notes, held("username", &["getusername"]));

        // With the other words of the search, as any word.
        let (names, notes) = inside("accountbalance function", all);
        assert_eq!(names, ["camel.js"]);
        assert_eq!(notes, held("accountbalance", &["fetchaccountbalance"]));
        let (names, notes) = inside("accountbalance | zzzzqq", all);
        assert_eq!(names, ["camel.js"]);
        assert_eq!(notes, held("accountbalance", &["fetchaccountbalance"]));
        // An alternative that finds something is a search that found
        // something: only one that finds nothing is looked at again.
        let (names, notes) = inside("accountbalance | sheet", all);
        assert_eq!(names, ["sheet.txt"]);
        assert!(notes.is_empty());
        // Words that are never together stay not found.
        let (names, notes) = inside("accountbalance sheet", all);
        assert!(names.is_empty() && notes.is_empty(), "{names:?} {notes:?}");

        // A word that begins a word is searched for as it is: what it finds
        // is not added to.
        let (names, notes) = inside("balance", all);
        assert_eq!(names, ["sheet.txt"]);
        assert!(notes.is_empty());
        // A misspelt word is in no word, and is still put right.
        let (names, notes) = inside("quartely", all);
        assert_eq!(names, ["sheet.txt"]);
        assert_eq!(
            notes,
            [("quartely".to_string(), vec!["quarterly".to_string()], false)]
        );

        // Not where the search says how a word is to be taken, or where
        // it does not look in the text.
        for (text, options) in [
            ("\"accountbalance\"", all),
            (
                "accountbalance",
                SearchOptions {
                    whole_word: true,
                    ..all
                },
            ),
            (
                "accountbalance",
                SearchOptions {
                    no_fuzzy: true,
                    ..all
                },
            ),
            (
                "accountbalance",
                SearchOptions {
                    match_case: true,
                    ..all
                },
            ),
            (
                "accountbalance",
                SearchOptions {
                    mode: SearchMode::Names,
                    ..all
                },
            ),
            ("name:accountbalance", all),
            ("folder:accountbalance", all),
            // Too short to be told from the end of any word.
            ("nam", all),
        ] {
            let (names, notes) = inside(text, options);
            assert!(
                names.is_empty() && notes.is_empty(),
                "{text}: {names:?} {notes:?}"
            );
        }
    }

    #[test]
    fn corrections_respect_exact_searches() {
        let f = fixture();
        let all = SearchOptions::default();
        let untouched = |text: &str, options: SearchOptions| {
            let (names, corrections) = f.corrected(text, options);
            assert!(
                names.is_empty() && corrections.is_empty(),
                "{text}: {names:?} {corrections:?}"
            );
        };
        // Switched off.
        untouched(
            "quartely",
            SearchOptions {
                no_fuzzy: true,
                ..all
            },
        );
        // Quoted, case-sensitive and regular expression searches mean what
        // they say.
        untouched("\"quartely\"", all);
        untouched(
            "quartely",
            SearchOptions {
                match_case: true,
                ..all
            },
        );
        untouched("quartely", SearchOptions { regex: true, ..all });
        untouched("regex:quartely", all);
        // Too short to guess.
        untouched("teh", all);
        untouched("fnn", all);
        // Excluded words are left alone.
        let (names, corrections) = f.corrected("budget -reviw", all);
        assert_eq!(names, ["Budget.xlsx", "meeting.txt"]);
        assert!(corrections.is_empty());
    }

    #[test]
    fn misspelt_words_inside_longer_terms_are_corrected() {
        let f = fixture();
        let all = SearchOptions::default();
        // A file name typed with its punctuation: one term of several words.
        let (names, corrections) = f.corrected("report-drfat", all);
        assert_eq!(names, ["report-draft.docx"]);
        assert_eq!(corrections, fixed("drfat", &["draft"]));
        let (names, corrections) = f.corrected("budgte.xlsx", all);
        assert_eq!(names, ["Budget.xlsx"]);
        assert_eq!(corrections, fixed("budgte", &["budget"]));
        // Both words wrong.
        let (names, corrections) = f.corrected("reprot-drfat", all);
        assert_eq!(names, ["report-draft.docx"]);
        assert_eq!(
            corrections,
            [
                ("reprot".to_string(), vec!["report".to_string()]),
                ("drfat".to_string(), vec!["draft".to_string()]),
            ]
        );
        // Words before the last one of a term are whole words, so a word
        // that merely begins another one is corrected there...
        let (names, corrections) = f.corrected("quarterl-report", all);
        assert_eq!(names, ["Report Final.docx", "report-draft.docx"]);
        assert_eq!(corrections, fixed("quarterl", &["quarterly"]));
        // ...while the last word of a term matches by its beginning anyway.
        let (names, corrections) = f.corrected("quarterl", all);
        assert_eq!(names.len(), 3);
        assert!(corrections.is_empty());
        // Numbers and path fragments stay as typed.
        let (names, corrections) = f.corrected("return-2032", all);
        assert!(names.is_empty() && corrections.is_empty());
        let (names, corrections) = f.corrected("Wrok/Budget", all);
        assert!(names.is_empty() && corrections.is_empty());
    }

    /// Thirty letters about receiving a parcel, one of them misspelt, and
    /// twenty-five invoices, one of them misnamed.
    fn misspelt_fixture() -> Fixture {
        let mut files: Vec<(String, Option<String>)> = Vec::new();
        for i in 0..30 {
            files.push((
                format!("letters/letter-{i:02}.txt"),
                Some(format!("We will receive parcel number {i} on Monday.")),
            ));
        }
        files.push((
            "letters/typo.txt".into(),
            Some("Did you recieve my letter?".into()),
        ));
        for i in 0..25 {
            files.push((format!("invoices/invoice-{i:02}.pdf"), None));
        }
        files.push(("invoices/invioce-scan.pdf".into(), None));
        let borrowed: Vec<(&str, u64, i64, Option<&str>)> = files
            .iter()
            .map(|(path, text)| (path.as_str(), 100, 1, text.as_deref()))
            .collect();
        fixture_of(&borrowed)
    }

    impl Fixture {
        fn suggestion(&self, text: &str, options: SearchOptions) -> Option<Suggestion> {
            let request = SearchRequest {
                text: text.into(),
                options,
                ..Default::default()
            };
            let cancel = AtomicBool::new(false);
            let results = self.run(&request);
            if !results.corrections.is_empty() {
                return None;
            }
            suggest(
                &self.table,
                Some(&self.content),
                &request,
                results.hits.len(),
                NOW,
                &cancel,
            )
        }
    }

    #[test]
    fn a_rare_spelling_gets_a_suggestion() {
        let f = misspelt_fixture();
        let all = SearchOptions::default();

        // The misspelling exists, so the search is not corrected...
        let (names, corrections) = f.corrected("recieve", all);
        assert_eq!(names, ["typo.txt"]);
        assert!(corrections.is_empty());
        // ...but the common spelling is offered.
        let suggestion = f.suggestion("recieve", all).unwrap();
        assert_eq!(suggestion.text, "receive");
        assert_eq!(suggestion.hits, 30);
        assert_eq!(
            suggestion.corrections,
            [Correction {
                typed: "recieve".into(),
                used: vec!["receive".into()],
                inside: false,
            }]
        );

        // The same for a word in file names; the rest of the query stays.
        let suggestion = f.suggestion("ext:pdf  Invioce", all).unwrap();
        assert_eq!(suggestion.text, "ext:pdf  invoice");
        assert_eq!(suggestion.hits, 25);
        let suggestion = f.suggestion("invioce|zzzz", all).unwrap();
        assert_eq!(suggestion.text, "invoice|zzzz");
        // "invoice-scan" finds nothing, so that is no improvement.
        assert_eq!(f.suggestion("invioce-scan", all), None);
    }

    #[test]
    fn suggestions_are_only_made_when_they_help() {
        let f = misspelt_fixture();
        let all = SearchOptions::default();
        // The common spelling is not doubted, however near the rare one is.
        assert_eq!(f.suggestion("receive", all), None);
        assert_eq!(f.suggestion("invoice", all), None);
        // Words that only begin a common word are not misspelt.
        assert_eq!(f.suggestion("recei", all), None);
        assert_eq!(f.suggestion("lett", all), None);
        // The other spelling must find more than the search did.
        assert_eq!(f.suggestion("typo recieve", all), None);
        // Exact searches mean what they say.
        assert_eq!(f.suggestion("\"recieve\"", all), None);
        for options in [
            SearchOptions {
                no_fuzzy: true,
                ..all
            },
            SearchOptions {
                match_case: true,
                ..all
            },
            SearchOptions { regex: true, ..all },
        ] {
            assert_eq!(f.suggestion("recieve", options), None);
        }
        // Nothing found: corrected on the spot instead, although the
        // misspelling exists.
        let (names, corrections) = f.corrected("recieve parcel", all);
        assert_eq!(names.len(), 30);
        assert_eq!(corrections, fixed("recieve", &["receive"]));
        assert_eq!(f.suggestion("recieve parcel", all), None);
        // Each side on its own.
        let names_only = SearchOptions {
            mode: SearchMode::Names,
            ..all
        };
        // (25 files and the folder they are in.)
        assert_eq!(f.suggestion("invioce", names_only).unwrap().hits, 26);
        let contents_only = SearchOptions {
            mode: SearchMode::Contents,
            ..all
        };
        assert_eq!(f.suggestion("recieve", contents_only).unwrap().hits, 30);
        assert_eq!(
            f.suggestion("content:recieve", all).unwrap().text,
            "content:receive"
        );
    }

    #[test]
    fn name_highlighting() {
        let terms = vec!["resume".to_string(), "2023".to_string()];
        let name = "Résumé-2023 (resume).PDF";
        let ranges = highlight_name(name, &terms, &[], false);
        let marked: Vec<&str> = ranges.iter().map(|&(a, b)| &name[a..b]).collect();
        assert_eq!(marked, ["Résumé", "2023", "resume"]);
        let ranges = highlight_name(name, &terms, &[], true);
        let marked: Vec<&str> = ranges.iter().map(|&(a, b)| &name[a..b]).collect();
        assert_eq!(marked, ["2023", "resume"]);
        // Folding that changes lengths: ß → ss.
        let name = "Straße.txt";
        let ranges = highlight_name(name, &["strasse".to_string()], &[], false);
        assert_eq!(&name[ranges[0].0..ranges[0].1], "Straße");
        let ranges = highlight_name(name, &["ss".to_string()], &[], false);
        assert_eq!(&name[ranges[0].0..ranges[0].1], "ß");
        assert!(highlight_name(name, &[], &[], false).is_empty());
        // Overlapping terms merge.
        let ranges = highlight_name(
            "abcdef",
            &["abcd".to_string(), "cdef".to_string()],
            &[],
            false,
        );
        assert_eq!(ranges, [(0, 6)]);
        // Words that a wildcard matches, with and without a term.
        let globs: Vec<TokenGlob> = TokenGlob::new("r?sum*", false).into_iter().collect();
        let name = "Résumé-2023 (resumes).PDF";
        let marked = |ranges: Vec<(usize, usize)>| -> Vec<&str> {
            ranges.iter().map(|&(a, b)| &name[a..b]).collect()
        };
        assert_eq!(
            marked(highlight_name(name, &[], &globs, false)),
            ["Résumé", "resumes"]
        );
        assert_eq!(
            marked(highlight_name(name, &["2023".to_string()], &globs, false)),
            ["Résumé", "2023", "resumes"]
        );
    }

    /// The names found, sorted; nothing may be found by way of a similar
    /// word.
    fn found(f: &Fixture, text: &str, options: SearchOptions) -> Vec<String> {
        let (names, corrections) = f.corrected(text, options);
        assert!(corrections.is_empty(), "{text}: {corrections:?}");
        names
    }

    const OFFICE: &[(&str, u64, i64, Option<&str>)] = &[
        ("Budget 2026.txt", 30, 1, Some("figures for the year")),
        ("forecast.txt", 30, 1, Some("the budget of next year")),
        ("invoice 14.txt", 30, 1, Some("cabinets for the kitchen")),
        ("costs.xlsx", 30, 1, Some("kitchen renovation costs")),
        ("empty.xlsx", 0, 1, None),
        ("notes.md", 30, 1, Some("kitchen invoice paid")),
        ("IMG_4417.jpg", 30, 1, None),
        ("IMG_4521.jpg", 10, 1, None),
    ];

    #[test]
    fn alternatives_of_different_kinds() {
        let f = fixture_of(OFFICE);
        let all = SearchOptions::default();
        let names_only = SearchOptions {
            mode: SearchMode::Names,
            ..all
        };
        assert_eq!(
            found(&f, "budget | forecast", all),
            ["Budget 2026.txt", "forecast.txt"]
        );
        assert_eq!(
            found(&f, "budget OR invoice", all),
            [
                "Budget 2026.txt",
                "forecast.txt",
                "invoice 14.txt",
                "notes.md"
            ]
        );
        // A word, or a filter that only the entry itself answers.
        for text in [
            "invoice | *.xlsx",
            "invoice | ext:xlsx",
            "*.xlsx | invoice",
            "invoice OR type:spreadsheet",
        ] {
            assert_eq!(
                found(&f, text, all),
                ["costs.xlsx", "empty.xlsx", "invoice 14.txt", "notes.md"],
                "{text}"
            );
        }
        assert_eq!(
            found(&f, "invoice | *.xlsx", names_only),
            ["costs.xlsx", "empty.xlsx", "invoice 14.txt"]
        );
        assert_eq!(
            found(&f, "budget | ext:jpg", all),
            [
                "Budget 2026.txt",
                "IMG_4417.jpg",
                "IMG_4521.jpg",
                "forecast.txt"
            ]
        );
        // With a word that every result has to have, wherever it is: in
        // the text of the spreadsheet, the name or the text of the others.
        for text in [
            "kitchen invoice | *.xlsx",
            "kitchen invoice | ext:xlsx",
            "invoice | *.xlsx kitchen",
        ] {
            assert_eq!(
                found(&f, text, all),
                ["costs.xlsx", "invoice 14.txt", "notes.md"],
                "{text}"
            );
        }
        assert_eq!(
            found(&f, "kitchen paid | ext:xlsx -renovation", all),
            ["notes.md"]
        );
        // Two such groups.
        assert_eq!(
            found(&f, "kitchen | ext:jpg  invoice | size:<25", all),
            ["IMG_4521.jpg", "invoice 14.txt", "notes.md"]
        );
        assert_eq!(
            found(&f, "year | ext:jpg  budget | *.jpg", all),
            [
                "Budget 2026.txt",
                "IMG_4417.jpg",
                "IMG_4521.jpg",
                "forecast.txt"
            ]
        );
        // Nothing is counted twice.
        let results = f.run(&SearchRequest {
            text: "kitchen invoice | *.xlsx".into(),
            ..Default::default()
        });
        assert_eq!(results.hits.len(), 3);
        assert_eq!(results.content_hits, 3);
    }

    #[test]
    fn wildcards_in_names_and_text() {
        let f = fixture_of(OFFICE);
        let all = SearchOptions::default();
        // A word of the name, or of the text.
        assert_eq!(
            found(&f, "b?dget", all),
            ["Budget 2026.txt", "forecast.txt"]
        );
        assert_eq!(found(&f, "name:b?dget", all), ["Budget 2026.txt"]);
        assert_eq!(found(&f, "content:b?dget", all), ["forecast.txt"]);
        assert_eq!(found(&f, "b?dget 2026", all), ["Budget 2026.txt"]);
        assert_eq!(found(&f, "for?cast", all), ["forecast.txt"]);
        assert_eq!(
            found(&f, "bud* | inv*", all),
            [
                "Budget 2026.txt",
                "forecast.txt",
                "invoice 14.txt",
                "notes.md"
            ]
        );
        // The name without its extension, and the whole name.
        assert_eq!(found(&f, "IMG_44??", all), ["IMG_4417.jpg"]);
        assert_eq!(found(&f, "img_*", all), ["IMG_4417.jpg", "IMG_4521.jpg"]);
        assert_eq!(found(&f, "*.md", all), ["notes.md"]);
        // A wildcard on names with a word of the text.
        assert_eq!(found(&f, "kitchen *.xlsx", all), ["costs.xlsx"]);
        assert_eq!(found(&f, "kitchen ext:xlsx", all), ["costs.xlsx"]);
        assert_eq!(
            found(&f, "kitchen inv*", all),
            ["invoice 14.txt", "notes.md"]
        );
        assert_eq!(
            found(&f, "kitchen -*.xlsx -inv*", all),
            Vec::<String>::new()
        );
        assert_eq!(
            found(&f, "kitchen -*.xlsx", all),
            ["invoice 14.txt", "notes.md"]
        );
        // What is marked in a name.
        let results = f.run(&SearchRequest {
            text: "b?dget".into(),
            ..Default::default()
        });
        let name = "Budget 2026.txt";
        let marks = highlight_name(name, &results.name_terms, &results.name_globs, false);
        assert_eq!(marks, [(0, 6)]);
    }

    /// The names found for `text`, best first, when the files in `used`
    /// were opened before; each with what that adds to its score.
    fn favoring(f: &Fixture, text: &str, favor_used: bool, used: &[(&str, f32)]) -> Vec<String> {
        favoring_sorted(f, text, favor_used, SortKey::Relevance, used)
    }

    fn favoring_sorted(
        f: &Fixture,
        text: &str,
        favor_used: bool,
        sort: SortKey,
        used: &[(&str, f32)],
    ) -> Vec<String> {
        let mut rows: Vec<(u32, f32)> = used
            .iter()
            .map(|(name, boost)| {
                let row = (0..f.table.len() as u32)
                    .find(|&row| f.table.name(row) == *name)
                    .unwrap();
                (row, *boost)
            })
            .collect();
        rows.sort_by_key(|(row, _)| *row);
        let request = SearchRequest {
            text: text.into(),
            options: SearchOptions {
                favor_used,
                ..Default::default()
            },
            sort,
            ..Default::default()
        };
        let cancel = AtomicBool::new(false);
        let results =
            search_favoring(&f.table, Some(&f.content), &request, &rows, NOW, &cancel).unwrap();
        f.names_of(&results)
    }

    #[test]
    fn what_was_opened_comes_first_among_its_like() {
        let f = fixture();
        let plain = favoring(&f, "report", true, &[]);
        assert_eq!(
            &plain[..3],
            ["report.png", "Report Final.docx", "report-draft.docx"]
        );
        assert_eq!(plain, f.find("report"));
        // Opened once, lately: the draft passes the file that was changed
        // more recently, and even the one whose name is the search.
        let once = crate::usage::boost(1.0);
        let names = favoring(&f, "report", true, &[("report-draft.docx", once)]);
        assert_eq!(
            &names[..3],
            ["report-draft.docx", "report.png", "Report Final.docx"]
        );
        assert_eq!(names[3..], plain[3..]);
        // Opened long ago, it only passes its neighbour.
        let names = favoring(&f, "report", true, &[("report-draft.docx", 3.0)]);
        assert_eq!(
            &names[..3],
            ["report.png", "report-draft.docx", "Report Final.docx"]
        );
        // Nothing is added to or taken from the results.
        let mut sorted = names.clone();
        sorted.sort();
        let mut plain_sorted = plain.clone();
        plain_sorted.sort();
        assert_eq!(sorted, plain_sorted);
    }

    #[test]
    fn a_match_in_the_text_stays_below_the_matches_by_name() {
        let f = fixture();
        let plain = favoring(&f, "report", true, &[]);
        let last = plain.last().unwrap().clone();
        assert!(["Budget.xlsx", "notes.txt"].contains(&last.as_str()));
        // However often it was opened.
        for boost in [crate::usage::MAX_BOOST, 5000.0] {
            let names = favoring(&f, "report", true, &[(&last, boost)]);
            assert_eq!(names[..3], plain[..3]);
            assert_eq!(names[3], last);
        }
    }

    #[test]
    fn nothing_is_favoured_unless_asked_for() {
        let f = fixture();
        let used = [
            ("report-draft.docx", crate::usage::MAX_BOOST),
            ("notes.txt", crate::usage::MAX_BOOST),
        ];
        assert_eq!(favoring(&f, "report", false, &used), f.find("report"));
        // Sorted by something else, the order is that of the column.
        for sort in [SortKey::Name, SortKey::Size, SortKey::Modified] {
            assert_eq!(
                favoring_sorted(&f, "report", true, sort, &used),
                favoring_sorted(&f, "report", false, sort, &[]),
            );
        }
        // Rows that are not among the results change nothing.
        assert_eq!(
            favoring(&f, "report", true, &[("main.rs", 60.0)]),
            f.find("report")
        );
        assert_eq!(
            favoring(&f, "nothing-like-this", true, &used),
            Vec::<String>::new()
        );
    }
}
