//! Evaluation of queries against the file table (names, paths and metadata).
//!
//! A [`Query`] is compiled into an [`EntryExpr`]: a conjunction of
//! disjunctions of cheap per-entry predicates. Execution picks one of two
//! strategies:
//!
//! * **Arena scan** — when the query contains plain substring terms, the name
//!   arena is scanned once per term with SIMD `memmem` and only the entries
//!   that contain at least one term are evaluated further.
//! * **Full pass** — for filter-only, wildcard and regex queries every live
//!   entry is evaluated.
//!
//! Both run in parallel over fixed-size chunks of the table.
//!
//! ### Matching rules
//!
//! * A term matches a file when the file **name** contains it.
//! * With two or more terms, a term may instead match a **parent folder**
//!   (`taxes 2023` finds `…/Taxes/return-2023.pdf`), as long as at least one
//!   term matches the name itself.
//! * A term that contains a path separator, or is written as `path:term`,
//!   is matched against the full path.
//! * A wildcard pattern has to match the whole name, the name without its
//!   extension, or one whole word of the name (`b?dget` finds
//!   `Budget 2026.xlsx`, as it finds the word in a document's text).
//! * Alternatives (`a | b`) are satisfied by any one of them, whatever its
//!   kind: `report | *.jpg` lists the reports and the pictures.
//! * `in:/mnt/video` lets through what is in that folder: what the
//!   folder holds and what the folders inside it hold, not the folder
//!   itself. The path is compared folder name by folder name, so
//!   `/mnt/video2` is another folder. A path that begins with a separator
//!   or a drive is read from the top; any other (`projects/atlas`,
//!   `video/`) is the end of a folder's path, wherever the folder is. `~`
//!   is the home folder, and `*` and `?` stand for characters of one
//!   folder name.
//! * `in:video`, with a name and no path, lets through what is in any
//!   folder whose name matches as a file's name would match the word:
//!   `Video`, `Videos` and `Old videos` alike, wherever they are. These are
//!   the folders that `folder:video` lists, and those above the indexed
//!   folders as well (`in:documents` for what was indexed as
//!   `/home/ann/Documents`).
//!
//! ### Ranking
//!
//! A name scores by how its best word matches it ([`match_quality`]): the
//! whole name, the name without its extension, its beginning, the
//! beginning of one of its words, or anywhere. Each further word found in
//! the name adds a little, and so does having changed recently. Where every
//! word of the search is found in the name one after the other, as typed,
//! they are judged together as one word, and gain for being together:
//! `bits and bobs` finds the folder `Bits and Bobs` as a name that is the
//! search, not as one that begins with `bits`.

use std::path::{MAIN_SEPARATOR, MAIN_SEPARATOR_STR};
use std::sync::atomic::{AtomicBool, Ordering};

use memchr::memmem;
use rayon::prelude::*;

use crate::filetypes::Category;
use crate::query::{Atom, AtomKind, Query, Range, Scope, SearchMode, SearchOptions};
use crate::table::{DirRec, FileTable, NO_ENTRY};
use crate::text::{fold, is_word_char};
use crate::textmatch::TokenGlob;

/// Entries per parallel work unit.
const CHUNK: u32 = 1 << 15;

/// Which side of a search the expression is evaluated for.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Side {
    /// Finding entries by name/path/metadata.
    Names,
    /// Post-filtering content hits: text terms that the content index has
    /// already matched are dropped, only the remaining constraints are kept.
    ContentFilter,
}

struct NameNeedle {
    needle: Vec<u8>,
    finder: memmem::Finder<'static>,
    /// Match against folded keys (case/accent-insensitive) or exact names.
    folded: bool,
    whole_word: bool,
    /// Per directory: does its path contain the needle? Present when the term
    /// may match a parent folder or the full path.
    dir_hits: Option<Vec<bool>>,
    /// The needle contains a path separator, so a match may straddle the
    /// boundary between directory and file name.
    has_separator: bool,
}

enum Pred {
    /// Substring of the file name (optionally also satisfied by a parent
    /// directory, see `dir_hits`).
    Name(NameNeedle),
    /// Substring anywhere in the full path.
    Path(NameNeedle),
    /// Wildcard pattern (folded unless `exact`). It has to match the whole
    /// name, the name without its extension, or one whole word of the name;
    /// with `full_path`, the whole path.
    Glob {
        regex: regex::bytes::Regex,
        exact: bool,
        full_path: bool,
        /// The pattern for single words, if it is made of word characters.
        words: Option<TokenGlob>,
    },
    Regex {
        regex: regex::Regex,
        full_path: bool,
    },
    Ext(Vec<u16>),
    /// Bitmask over [`Category`] discriminants.
    Type(u32),
    Size(Range<u64>),
    Modified(Range<i64>),
    IsDir(bool),
    /// For every directory: is what it holds in one of the folders that
    /// were asked for, and in none of those that were left out?
    In(Vec<bool>),
    Never,
}

struct EntryAtom {
    negated: bool,
    /// Only a folder, or only a file, can match (`folder:src`).
    is_dir: Option<bool>,
    pred: Pred,
}

/// A compiled, table-specific predicate. Valid only for the table state it
/// was compiled against (it caches per-directory results).
pub struct EntryExpr {
    groups: Vec<Vec<EntryAtom>>,
    /// There are positive name terms. Their matches in the name itself are
    /// counted: for ranking, and because a term may be found in a parent
    /// folder only if some term is found in the name.
    has_name_terms: bool,
    /// The groups whose words, in the order they were typed, are the words
    /// of the search: one word each, to be found in the name. Empty unless
    /// there are two or more, and unless every word of the search is such
    /// a word (see [`EntryExpr::phrase_quality`]).
    phrase: Vec<usize>,
    now_ns: i64,
    pub warnings: Vec<String>,
}

/// One name-side match.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct NameHit {
    pub index: u32,
    pub score: f32,
}

fn is_separator(c: char) -> bool {
    c == '/' || c == '\\'
}

fn normalise_separators(s: &str) -> String {
    s.chars()
        .map(|c| if is_separator(c) { MAIN_SEPARATOR } else { c })
        .collect()
}

/// Translate a `*`/`?` wildcard pattern into an anchored regex.
pub fn glob_to_regex(pattern: &str) -> String {
    let mut re = String::with_capacity(pattern.len() + 8);
    re.push_str("(?s)^");
    let mut literal = String::new();
    for c in pattern.chars() {
        match c {
            '*' | '?' => {
                re.push_str(&regex::escape(&literal));
                literal.clear();
                re.push_str(if c == '*' { ".*" } else { "." });
            }
            c => literal.push(c),
        }
    }
    re.push_str(&regex::escape(&literal));
    re.push('$');
    re
}

/// A name without its extension, if it has one.
#[inline]
fn without_extension(name: &[u8]) -> Option<&[u8]> {
    let dot = name.iter().rposition(|&b| b == b'.')?;
    (dot > 0).then(|| &name[..dot])
}

/// `*.ext` → `ext` (when the pattern is exactly that simple).
fn simple_extension_glob(pattern: &str) -> Option<&str> {
    let ext = pattern.strip_prefix("*.")?;
    (!ext.is_empty() && !ext.contains(['*', '?', '.', '/', '\\'])).then_some(ext)
}

/// Whether no word character ends just before `pos` in `hay`.
///
/// Names and folded keys are UTF-8, so only the one character next to `pos`
/// is decoded, not the whole name: non-ASCII punctuation separates words
/// just as '-' does, while letters such as 'é' do not. A byte that is not
/// part of a valid character counts as part of a word.
#[inline]
fn starts_word(hay: &[u8], pos: usize) -> bool {
    let Some(&b) = pos.checked_sub(1).and_then(|i| hay.get(i)) else {
        return true;
    };
    if b.is_ascii() {
        return !b.is_ascii_alphanumeric();
    }
    match hay[pos.saturating_sub(4)..pos].utf8_chunks().last() {
        Some(chunk) if chunk.invalid().is_empty() => {
            !chunk.valid().chars().next_back().is_some_and(is_word_char)
        }
        _ => false,
    }
}

/// The position after the characters from `pos` of `hay` on that are not
/// part of a word (spaces, `_`, `-`, `.` and the like); see
/// [`starts_word`].
fn skip_separators(hay: &[u8], mut pos: usize) -> usize {
    while let Some(&b) = hay.get(pos) {
        if b.is_ascii() {
            if b.is_ascii_alphanumeric() {
                break;
            }
            pos += 1;
            continue;
        }
        match hay[pos..hay.len().min(pos + 4)]
            .utf8_chunks()
            .next()
            .and_then(|c| c.valid().chars().next())
        {
            Some(c) if !is_word_char(c) => pos += c.len_utf8(),
            _ => break,
        }
    }
    pos
}

/// Whether no word character begins at `end` in `hay`; see [`starts_word`].
#[inline]
fn ends_word(hay: &[u8], end: usize) -> bool {
    let Some(&b) = hay.get(end) else {
        return true;
    };
    if b.is_ascii() {
        return !b.is_ascii_alphanumeric();
    }
    let window = &hay[end..hay.len().min(end + 4)];
    match window
        .utf8_chunks()
        .next()
        .and_then(|c| c.valid().chars().next())
    {
        Some(c) => !is_word_char(c),
        None => false,
    }
}

impl NameNeedle {
    fn new(text: &str, options: &SearchOptions) -> NameNeedle {
        let folded = !options.match_case;
        let needle = if folded { fold(text) } else { text.to_string() }.into_bytes();
        NameNeedle {
            finder: memmem::Finder::new(&needle).into_owned(),
            has_separator: text.chars().any(is_separator),
            needle,
            folded,
            whole_word: options.whole_word,
            dir_hits: None,
        }
    }

    fn compute_dir_hits(&mut self, table: &FileTable) {
        let finder = &self.finder;
        let folded = self.folded;
        let hits: Vec<bool> = table
            .dirs()
            .par_iter()
            .map(|d| {
                let hay = if folded {
                    d.key.as_bytes()
                } else {
                    d.path.as_bytes()
                };
                finder.find(hay).is_some()
            })
            .collect();
        self.dir_hits = Some(hits);
    }

    #[inline]
    fn haystack<'t>(&self, table: &'t FileTable, idx: u32) -> &'t [u8] {
        if self.folded {
            table.key(idx)
        } else {
            table.name(idx).as_bytes()
        }
    }

    /// Where the needle ends, if it is at `pos` of `hay` (honouring
    /// whole-word).
    #[inline]
    fn at(&self, hay: &[u8], pos: usize) -> Option<usize> {
        let end = pos + self.needle.len();
        let found = hay.get(pos..end) == Some(self.needle.as_slice());
        let whole = !self.whole_word || (starts_word(hay, pos) && ends_word(hay, end));
        (found && whole).then_some(end)
    }

    /// Position of the needle in the entry's name, honouring whole-word.
    #[inline]
    fn find_in_name(&self, table: &FileTable, idx: u32) -> Option<usize> {
        let hay = self.haystack(table, idx);
        if !self.whole_word {
            return self.finder.find(hay);
        }
        self.finder
            .find_iter(hay)
            .find(|&pos| starts_word(hay, pos) && ends_word(hay, pos + self.needle.len()))
    }

    #[inline]
    fn dir_hit(&self, table: &FileTable, idx: u32) -> bool {
        self.dir_hits
            .as_ref()
            .is_some_and(|hits| hits[table.parent(idx) as usize])
    }

    /// Does the needle occur across the directory/name boundary?
    fn straddles(&self, table: &FileTable, idx: u32) -> bool {
        if !self.has_separator {
            return false;
        }
        let dir = &table.dirs()[table.parent(idx) as usize];
        let dir_bytes = if self.folded {
            dir.key.as_bytes()
        } else {
            dir.path.as_bytes()
        };
        let name = self.haystack(table, idx);
        let keep = self.needle.len().saturating_sub(1);
        let tail = &dir_bytes[dir_bytes.len().saturating_sub(keep)..];
        let head = &name[..name.len().min(keep)];
        let mut joined = Vec::with_capacity(tail.len() + 1 + head.len());
        joined.extend_from_slice(tail);
        if !dir_bytes.ends_with(MAIN_SEPARATOR.to_string().as_bytes()) {
            joined.push(MAIN_SEPARATOR as u8);
        }
        joined.extend_from_slice(head);
        self.finder.find(&joined).is_some()
    }
}

impl EntryExpr {
    /// Compile `query` for evaluation against `table`.
    pub fn compile(
        query: &Query,
        options: &SearchOptions,
        table: &FileTable,
        side: Side,
        now_ns: i64,
    ) -> EntryExpr {
        let mut warnings = Vec::new();
        let default_scope = match options.mode {
            SearchMode::All => Scope::Any,
            SearchMode::Names => Scope::Name,
            SearchMode::Contents => Scope::Content,
        };
        let resolve = |scope: Scope| {
            if scope == Scope::Any {
                default_scope
            } else {
                scope
            }
        };

        // Smart path matching applies when several positive name terms exist.
        let positive_name_terms = query
            .atoms()
            .filter(|a| !a.negated)
            .filter(|a| match &a.kind {
                // A term for the name of a folder further up (`in:video`)
                // is none of them: it is no word of the name.
                AtomKind::Text { scope, .. } => {
                    matches!(resolve(*scope), Scope::Any | Scope::Name)
                }
                _ => false,
            })
            .count();
        let allow_dir_match = side == Side::Names && positive_name_terms >= 2;

        let mut groups: Vec<Vec<EntryAtom>> = Vec::new();
        let mut has_name_terms = false;
        for group in &query.groups {
            if side == Side::ContentFilter && group_is_content_enforced(&group.alts, default_scope)
            {
                continue;
            }
            let mut alts = Vec::with_capacity(group.alts.len());
            for atom in &group.alts {
                let pred = compile_atom(
                    atom,
                    options,
                    table,
                    side,
                    &resolve,
                    allow_dir_match,
                    &mut warnings,
                );
                if side == Side::Names && !atom.negated && matches!(pred, Pred::Name(_)) {
                    has_name_terms = true;
                }
                alts.push(EntryAtom {
                    negated: atom.negated,
                    is_dir: atom.is_dir,
                    pred,
                });
            }
            groups.push(alts);
        }
        let phrase = if side == Side::Names {
            phrase_of(&groups)
        } else {
            Vec::new()
        };
        EntryExpr {
            groups,
            has_name_terms,
            phrase,
            now_ns,
            warnings,
        }
    }

    /// True when the expression accepts every entry.
    pub fn is_trivial(&self) -> bool {
        self.groups.is_empty()
    }

    /// True when no entry can match (some group has only impossible atoms).
    pub fn is_impossible(&self) -> bool {
        self.groups.iter().any(|g| {
            g.iter()
                .all(|a| !a.negated && matches!(a.pred, Pred::Never))
        })
    }

    /// Evaluate the expression for one entry. Returns the match score.
    #[inline]
    pub fn eval(&self, table: &FileTable, idx: u32) -> Option<f32> {
        let mut best_quality = 0f32;
        let mut name_hits = 0u32;
        // Some group is satisfied by nothing but a parent folder.
        let mut folder_only = false;
        for group in &self.groups {
            // Satisfied by the entry itself: its name, or what else it is.
            let mut by_entry = false;
            // Satisfied by a term found in a parent folder.
            let mut by_folder = false;
            for atom in group {
                let (matched, name_pos) = match atom.is_dir {
                    Some(wanted) if table.is_dir(idx) != wanted => (false, None),
                    _ => self.eval_pred(&atom.pred, table, idx),
                };
                if atom.negated {
                    by_entry |= !matched;
                    continue;
                }
                if !matched {
                    continue;
                }
                match (&atom.pred, name_pos) {
                    (Pred::Name(n), Some(pos)) => {
                        by_entry = true;
                        name_hits += 1;
                        let q = match_quality(n.haystack(table, idx), pos, n.needle.len());
                        if q > best_quality {
                            best_quality = q;
                        }
                    }
                    (Pred::Name(_), None) => by_folder = true,
                    _ => {
                        by_entry = true;
                        if !self.has_name_terms {
                            break;
                        }
                    }
                }
            }
            if !by_entry {
                if !by_folder {
                    return None;
                }
                folder_only = true;
            }
        }
        // A folder may stand in for a term, but not for all of them:
        // otherwise everything inside a matching folder would be listed.
        if folder_only && name_hits == 0 {
            return None;
        }
        // Every word of the search is in the name: it may be found there as
        // it was typed, and then it is judged as one.
        if !self.phrase.is_empty() && name_hits as usize == self.phrase.len() {
            if let Some(q) = self.phrase_quality(table, idx) {
                best_quality = best_quality.max(q);
            }
        }
        let mut score = best_quality;
        if name_hits > 1 {
            score += 3.0 * (name_hits - 1) as f32;
        }
        if name_hits > 0 {
            score += recency_bonus(self.now_ns, table.mtime(idx));
        }
        Some(score)
    }

    /// How well the words of the search match the name of `idx` taken
    /// together, if they are found there one after the other, in the order
    /// they were typed, with nothing between them but what separates words
    /// (`Bits and Bobs`, `bits_and_bobs`, `BitsAndBobs` for `bits and bobs`).
    /// They are then judged as one word that reaches from the first to the
    /// last, by [`match_quality`], and gain [`PHRASE_BONUS`] for being
    /// together: a name that *is* the search scores as a name that is the
    /// word searched for does. Each word on its own scores no better than a
    /// name that merely begins with it, which a newer file whose name holds
    /// the words here and there could beat.
    fn phrase_quality(&self, table: &FileTable, idx: u32) -> Option<f32> {
        let needle = |g: usize| match &self.groups[g][0].pred {
            Pred::Name(n) => n,
            _ => unreachable!("the phrase holds groups of one name term"),
        };
        let first = needle(self.phrase[0]);
        let hay = first.haystack(table, idx);
        let mut best: Option<f32> = None;
        'starts: for start in first.finder.find_iter(hay) {
            let Some(mut end) = first.at(hay, start) else {
                continue;
            };
            for &g in &self.phrase[1..] {
                let next = needle(g);
                end = match next
                    .at(hay, end)
                    .or_else(|| next.at(hay, skip_separators(hay, end)))
                {
                    Some(end) => end,
                    None => continue 'starts,
                };
            }
            let q = match_quality(hay, start, end - start) + PHRASE_BONUS;
            best = Some(best.map_or(q, |b| b.max(q)));
        }
        best
    }

    /// Returns (matched, position of the match within the name if the match
    /// is in the name itself).
    #[inline]
    fn eval_pred(&self, pred: &Pred, table: &FileTable, idx: u32) -> (bool, Option<usize>) {
        match pred {
            Pred::Name(n) => match n.find_in_name(table, idx) {
                Some(pos) => (true, Some(pos)),
                None => (n.dir_hit(table, idx), None),
            },
            Pred::Path(n) => {
                if n.dir_hit(table, idx) {
                    return (true, None);
                }
                if n.find_in_name(table, idx).is_some() {
                    return (true, None);
                }
                (n.straddles(table, idx), None)
            }
            Pred::Glob {
                regex,
                exact,
                full_path,
                words,
            } => {
                if *full_path {
                    let path = table.path(idx);
                    let hay = if *exact { path } else { fold(&path) };
                    return (regex.is_match(hay.as_bytes()), None);
                }
                let hay = if *exact {
                    table.name(idx).as_bytes()
                } else {
                    table.key(idx)
                };
                let ok = regex.is_match(hay)
                    || without_extension(hay).is_some_and(|stem| regex.is_match(stem))
                    || words
                        .as_ref()
                        .is_some_and(|words| words.matches_word_of(table.name(idx)));
                (ok, None)
            }
            Pred::Regex { regex, full_path } => {
                let ok = if *full_path {
                    regex.is_match(&table.path(idx))
                } else {
                    regex.is_match(table.name(idx))
                };
                (ok, None)
            }
            Pred::Ext(ids) => (!table.is_dir(idx) && ids.contains(&table.ext_id(idx)), None),
            Pred::Type(mask) => (mask & (1 << table.category(idx) as u32) != 0, None),
            Pred::Size(range) => (!table.is_dir(idx) && range.contains(table.size(idx)), None),
            Pred::Modified(range) => (range.contains(table.mtime(idx)), None),
            Pred::IsDir(want) => (table.is_dir(idx) == *want, None),
            Pred::In(dirs) => (dirs[table.parent(idx) as usize], None),
            Pred::Never => (false, None),
        }
    }

    /// Finders for the arena-scan strategy: every positive name term, if the
    /// set of entries containing at least one of them is guaranteed to be a
    /// superset of all matches.
    fn scan_plan(&self) -> Option<(Vec<&NameNeedle>, bool)> {
        // The scan finds the entries with a term in their name. That is every
        // match only if some group has nothing but name terms: such a group
        // is satisfied by a name, or by a parent folder, and a folder asks
        // for a term in the name elsewhere. Any other group can be satisfied
        // by an entry that has none of the terms (`report | *.jpg`).
        let needs_name_hit = self.groups.iter().any(|group| {
            group
                .iter()
                .all(|atom| !atom.negated && matches!(atom.pred, Pred::Name(_)))
        });
        if !needs_name_hit {
            return None;
        }
        let mut needles = Vec::new();
        let mut folded = None;
        for group in &self.groups {
            for atom in group {
                if atom.negated {
                    continue;
                }
                if let Pred::Name(n) = &atom.pred {
                    if n.needle.is_empty() {
                        return None;
                    }
                    if *folded.get_or_insert(n.folded) != n.folded {
                        return None;
                    }
                    needles.push(n);
                }
            }
        }
        // Every match has some positive name term in its name, so scanning
        // for each of them covers all matches.
        (!needles.is_empty()).then(|| (needles, folded.unwrap_or(true)))
    }

    /// Run the expression over the whole table. Hits come back in ascending
    /// entry order. `cancel` is polled between chunks.
    pub fn run(&self, table: &FileTable, cancel: &AtomicBool) -> Vec<NameHit> {
        if self.is_impossible() {
            return Vec::new();
        }
        let total = table.len() as u32;
        let chunks: Vec<std::ops::Range<u32>> = (0..total)
            .step_by(CHUNK as usize)
            .map(|start| start..(start.saturating_add(CHUNK)).min(total))
            .collect();
        let plan = self.scan_plan();
        let per_chunk: Vec<Vec<NameHit>> = chunks
            .par_iter()
            .map(|range| {
                if cancel.load(Ordering::Relaxed) {
                    return Vec::new();
                }
                let mut hits = Vec::new();
                match &plan {
                    Some((needles, folded)) => {
                        let mut candidates: Vec<(u32, u32)> = Vec::new();
                        for n in needles {
                            table.scan_names(&n.finder, *folded, range.clone(), &mut candidates);
                        }
                        if needles.len() > 1 {
                            candidates.sort_unstable_by_key(|c| c.0);
                            candidates.dedup_by_key(|c| c.0);
                        }
                        for (idx, _) in candidates {
                            if let Some(score) = self.eval(table, idx) {
                                hits.push(NameHit { index: idx, score });
                            }
                        }
                    }
                    None => {
                        for idx in range.clone() {
                            if !table.is_live(idx) {
                                continue;
                            }
                            if let Some(score) = self.eval(table, idx) {
                                hits.push(NameHit { index: idx, score });
                            }
                        }
                    }
                }
                hits
            })
            .collect();
        let mut out = Vec::with_capacity(per_chunk.iter().map(Vec::len).sum());
        for mut chunk in per_chunk {
            out.append(&mut chunk);
        }
        out
    }
}

/// A group is enforced by the content index when it contains at least one
/// positive text-like atom that the content index evaluates.
fn group_is_content_enforced(alts: &[Atom], default_scope: Scope) -> bool {
    alts.iter()
        .any(|a| !a.negated && atom_is_content_evaluable(a, default_scope))
}

/// Can the content index evaluate this atom?
pub fn atom_is_content_evaluable(atom: &Atom, default_scope: Scope) -> bool {
    let resolve = |scope: Scope| {
        if scope == Scope::Any {
            default_scope
        } else {
            scope
        }
    };
    match &atom.kind {
        AtomKind::Text { text, scope, .. } => {
            matches!(resolve(*scope), Scope::Any | Scope::Content)
                && !crate::tokenizer::tokenize(text).is_empty()
        }
        AtomKind::Glob { pattern, scope } => {
            matches!(resolve(*scope), Scope::Any | Scope::Content) && TokenGlob::applies_to(pattern)
        }
        AtomKind::Regex { scope, .. } => matches!(resolve(*scope), Scope::Any | Scope::Content),
        _ => false,
    }
}

/// The groups that make up the phrase of [`EntryExpr::phrase`]: those of the
/// words of the search, in order. Filters (`ext:pdf`, `size:>1mb`) and
/// words left out (`-draft`) are not words of a name and are passed over;
/// a word with alternatives, a wildcard, a regular expression or a part of
/// a path has no one place in a name, so there is no phrase then.
fn phrase_of(groups: &[Vec<EntryAtom>]) -> Vec<usize> {
    let mut phrase = Vec::new();
    for (g, group) in groups.iter().enumerate() {
        let words = group
            .iter()
            .filter(|a| {
                !a.negated
                    && matches!(
                        a.pred,
                        Pred::Name(_) | Pred::Path(_) | Pred::Glob { .. } | Pred::Regex { .. }
                    )
            })
            .count();
        if words == 0 {
            continue;
        }
        if group.len() > 1 || !matches!(group[0].pred, Pred::Name(_)) {
            return Vec::new();
        }
        phrase.push(g);
    }
    if phrase.len() < 2 {
        phrase.clear();
    }
    phrase
}

fn compile_atom<'t>(
    atom: &Atom,
    options: &SearchOptions,
    table: &'t FileTable,
    side: Side,
    resolve: &dyn Fn(Scope) -> Scope,
    allow_dir_match: bool,
    warnings: &mut Vec<String>,
) -> Pred {
    match &atom.kind {
        AtomKind::Text { text, scope, .. } => {
            let mut scope = resolve(*scope);
            if side == Side::ContentFilter && scope == Scope::Any {
                // Only reached for negated terms: `-draft` also excludes
                // content hits whose *name* contains the term.
                scope = Scope::Name;
            }
            if matches!(scope, Scope::Any | Scope::Name) && text.chars().any(is_separator) {
                scope = Scope::Path;
            }
            match scope {
                Scope::Content => Pred::Never,
                Scope::Folder => {
                    let named = Pred::Name(NameNeedle::new(text, options));
                    in_folders_named(&named, text, atom.negated, table, warnings)
                }
                Scope::Path => {
                    let mut needle = NameNeedle::new(&normalise_separators(text), options);
                    needle.compute_dir_hits(table);
                    Pred::Path(needle)
                }
                Scope::Any | Scope::Name => {
                    let mut needle = NameNeedle::new(text, options);
                    if allow_dir_match && !atom.negated {
                        needle.compute_dir_hits(table);
                    }
                    Pred::Name(needle)
                }
            }
        }
        AtomKind::Glob { pattern, scope } => {
            let scope = resolve(*scope);
            if scope == Scope::Content {
                return Pred::Never;
            }
            let of_folders = scope == Scope::Folder;
            if let (Some(ext), false, false) = (
                simple_extension_glob(pattern),
                options.match_case,
                of_folders,
            ) {
                return match table.lookup_ext(&ext.to_lowercase()) {
                    Some(id) => Pred::Ext(vec![id]),
                    None => Pred::Never,
                };
            }
            let full_path =
                !of_folders && (scope == Scope::Path || pattern.chars().any(is_separator));
            let exact = options.match_case;
            let source = if exact {
                pattern.clone()
            } else {
                fold(pattern)
            };
            let source = if full_path {
                normalise_separators(&source)
            } else {
                source
            };
            let words = if full_path {
                None
            } else {
                TokenGlob::new(pattern, exact)
            };
            match regex::bytes::Regex::new(&glob_to_regex(&source)) {
                Ok(regex) => {
                    let named = Pred::Glob {
                        regex,
                        exact,
                        full_path,
                        words,
                    };
                    if of_folders {
                        in_folders_named(&named, pattern, atom.negated, table, warnings)
                    } else {
                        named
                    }
                }
                Err(e) => {
                    warnings.push(format!("Invalid wildcard pattern: {e}"));
                    Pred::Never
                }
            }
        }
        AtomKind::Regex { pattern, scope } => {
            let scope = resolve(*scope);
            if scope == Scope::Content {
                return Pred::Never;
            }
            match regex::RegexBuilder::new(pattern)
                .case_insensitive(!options.match_case)
                .size_limit(8 << 20)
                .build()
            {
                Ok(regex) => {
                    let named = Pred::Regex {
                        regex,
                        full_path: scope == Scope::Path,
                    };
                    if scope == Scope::Folder {
                        in_folders_named(&named, pattern, atom.negated, table, warnings)
                    } else {
                        named
                    }
                }
                Err(e) => {
                    warnings.push(format!(
                        "Invalid regular expression: {}",
                        first_line(&e.to_string())
                    ));
                    Pred::Never
                }
            }
        }
        AtomKind::Ext(exts) => {
            let ids: Vec<u16> = exts.iter().filter_map(|e| table.lookup_ext(e)).collect();
            if ids.is_empty() {
                Pred::Never
            } else {
                Pred::Ext(ids)
            }
        }
        AtomKind::Type(cats) => {
            let mut mask = 0u32;
            for c in cats {
                mask |= 1 << (*c as u32);
            }
            Pred::Type(mask)
        }
        AtomKind::Size(range) => Pred::Size(*range),
        AtomKind::Modified(range) => Pred::Modified(*range),
        AtomKind::IsDir(want) => Pred::IsDir(*want),
        AtomKind::In { any, none } => {
            let exact = options.match_case;
            let home = home_folder();
            let mut places = |places: &[String]| {
                places_regex(places, home.as_deref(), exact).unwrap_or_else(|e| {
                    warnings.push(format!(
                        "Cannot understand the folders: {}",
                        first_line(&e.to_string())
                    ));
                    None
                })
            };
            let wanted = places(any);
            let unwanted = places(none);
            let path_of = |dir: &'t DirRec| -> &'t str {
                if exact {
                    &dir.path
                } else {
                    &dir.key
                }
            };
            if !atom.negated {
                // A folder that is not in the index holds nothing, which
                // looks like a folder that holds nothing of the kind: a
                // name that is mistyped, or a drive that was never added.
                for place in any {
                    let known = places_regex(std::slice::from_ref(place), home.as_deref(), exact)
                        .ok()
                        .flatten()
                        .is_some_and(|place| {
                            table
                                .dirs()
                                .par_iter()
                                .any(|dir| !dir.deleted && place.is_match(path_of(dir)))
                        });
                    if !known {
                        warnings.push(format!(
                            "There is no folder \u{201c}{place}\u{201d} in the index."
                        ));
                    }
                }
            }
            if wanted.is_none() && !any.is_empty() {
                // Asked to be somewhere, and nowhere is meant.
                return Pred::Never;
            }
            let dirs = table
                .dirs()
                .par_iter()
                .map(|dir| {
                    let path = path_of(dir);
                    wanted.as_ref().is_none_or(|places| places.is_match(path))
                        && !unwanted
                            .as_ref()
                            .is_some_and(|places| places.is_match(path))
                })
                .collect();
            Pred::In(dirs)
        }
        AtomKind::Never => Pred::Never,
    }
}

/// Does `named`, a term for the name of a file or folder, match `name`?
/// `key` is the name folded, as the table keeps it for its entries.
fn matches_name(named: &Pred, name: &str, key: &[u8]) -> bool {
    match named {
        Pred::Name(needle) => {
            let hay = if needle.folded { key } else { name.as_bytes() };
            needle
                .finder
                .find_iter(hay)
                .any(|pos| needle.at(hay, pos).is_some())
        }
        Pred::Glob {
            regex,
            exact,
            words,
            ..
        } => {
            let hay = if *exact { name.as_bytes() } else { key };
            regex.is_match(hay)
                || without_extension(hay).is_some_and(|stem| regex.is_match(stem))
                || words
                    .as_ref()
                    .is_some_and(|words| words.matches_word_of(name))
        }
        Pred::Regex { regex, .. } => regex.is_match(name),
        _ => false,
    }
}

/// What is in a folder whose name `named` matches (`in:video`): for every
/// directory of the table, is it such a folder, or in one?
///
/// A folder of the index is asked by the name of its entry. The folders
/// that were chosen to be indexed have no entry, and are in folders that
/// are not in the index at all: of their paths every name is asked, so
/// that `in:documents` finds what was indexed as `/home/ann/Documents`.
///
/// `typed` is what was written after `in:`, for saying that there is no
/// such folder: a name that matches none looks like a folder that holds
/// nothing of the kind, as a path does that is not in the index.
fn in_folders_named(
    named: &Pred,
    typed: &str,
    negated: bool,
    table: &FileTable,
    warnings: &mut Vec<String>,
) -> Pred {
    const UNKNOWN: u8 = 2;
    let dirs = table.dirs();
    // The folder itself, by its own name.
    let mut inside: Vec<u8> = dirs
        .par_iter()
        .map(|dir| {
            if dir.deleted {
                return 0;
            }
            if dir.entry != NO_ENTRY {
                let entry = dir.entry;
                let own = matches_name(named, table.name(entry), table.key(entry));
                return if own { 1 } else { UNKNOWN };
            }
            // Not the drive (`C:`), which is no folder's name.
            let own = dir
                .path
                .split(['/', MAIN_SEPARATOR])
                .filter(|name| !name.is_empty() && !name.ends_with(':'))
                .any(|name| matches_name(named, name, fold(name).as_bytes()));
            u8::from(own)
        })
        .collect();
    // And by the folders it is in, up to one that is known.
    let mut chain = Vec::new();
    for at in 0..dirs.len() {
        let mut dir = at;
        while inside[dir] == UNKNOWN {
            chain.push(dir);
            let parent = table.parent(dirs[dir].entry) as usize;
            // A folder is never in itself; were the table to say so, it
            // would be in nothing.
            if parent == dir || chain.len() > dirs.len() {
                inside[dir] = 0;
                break;
            }
            dir = parent;
        }
        let known = inside[dir];
        for dir in chain.drain(..) {
            inside[dir] = known;
        }
    }
    let inside: Vec<bool> = inside.into_iter().map(|is| is == 1).collect();
    if !negated && !inside.contains(&true) {
        warnings.push(format!(
            "There is no folder named like \u{201c}{typed}\u{201d} in the index."
        ));
    }
    Pred::In(inside)
}

/// The home folder of whoever searches, for `in:~/Music`.
fn home_folder() -> Option<String> {
    let dirs = directories::BaseDirs::new()?;
    Some(dirs.home_dir().to_str()?.to_string())
}

/// One expression for the folders `places` as they were typed (see
/// [`AtomKind::In`]): it matches the path of each of them and of every
/// folder inside one. `None` if none of them is a folder at all.
///
/// The paths it is matched against are those of the table: folded unless
/// `exact`, with the separator of this system, and without one at the end
/// (but for a root such as `/` or `C:\`).
fn places_regex(
    places: &[String],
    home: Option<&str>,
    exact: bool,
) -> Result<Option<regex::Regex>, regex::Error> {
    let places: Vec<String> = places
        .iter()
        .filter_map(|place| place_pattern(place, home, exact))
        .collect();
    if places.is_empty() {
        return Ok(None);
    }
    regex::RegexBuilder::new(&format!("(?:{})", places.join("|")))
        .size_limit(8 << 20)
        .build()
        .map(Some)
}

/// The expression for one folder; see [`places_regex`].
fn place_pattern(place: &str, home: Option<&str>, exact: bool) -> Option<String> {
    let in_home;
    let place = match (place.strip_prefix('~'), home) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with(is_separator) => {
            in_home = format!("{home}{rest}");
            in_home.as_str()
        }
        _ => place,
    };
    let separator = regex::escape(MAIN_SEPARATOR_STR);
    let mut names = place
        .split(is_separator)
        .filter(|name| !name.is_empty() && *name != ".")
        .peekable();
    let drive = names.peek().is_some_and(
        |name| matches!(name.as_bytes(), [letter, b':'] if letter.is_ascii_alphabetic()),
    );
    let mut pattern = String::new();
    if place.starts_with(is_separator) {
        // From the top: of the file system, of a share, or (on Windows,
        // where a path without a drive is one of any drive) of a drive.
        pattern.push('^');
        if cfg!(windows) {
            pattern.push_str("(?:[a-zA-Z]:)?");
        }
        pattern.push_str(&separator);
        if names.peek().is_none() {
            return Some(pattern);
        }
        pattern.push_str(&format!("(?:{separator})*"));
    } else if drive {
        pattern.push('^');
    } else if names.peek().is_some() {
        // The end of a path, wherever it begins.
        pattern.push_str(&format!("(?:^|{separator})"));
    } else {
        return None;
    }
    for (at, name) in names.enumerate() {
        if at > 0 {
            pattern.push_str(&separator);
        }
        let name = if exact { name.to_string() } else { fold(name) };
        let mut literal = String::new();
        for c in name.chars() {
            match c {
                '*' | '?' => {
                    pattern.push_str(&regex::escape(&literal));
                    literal.clear();
                    pattern.push_str(&format!("[^{separator}]"));
                    if c == '*' {
                        pattern.push('*');
                    }
                }
                c => literal.push(c),
            }
        }
        pattern.push_str(&regex::escape(&literal));
    }
    // The folder itself, or one further in: not one whose name goes on.
    pattern.push_str(&format!("(?:{separator}|$)"));
    Some(pattern)
}

fn first_line(s: &str) -> &str {
    s.lines().last().unwrap_or(s).trim()
}

/// How good is a name match? Higher is better (roughly 30–100).
#[inline]
fn match_quality(key: &[u8], pos: usize, needle_len: usize) -> f32 {
    let key_len = key.len();
    let stem_len = key
        .iter()
        .rposition(|&b| b == b'.')
        .filter(|&p| p > 0)
        .unwrap_or(key_len);
    let base = if needle_len == key_len {
        100.0
    } else if pos == 0 && needle_len == stem_len {
        95.0
    } else if pos == 0 {
        80.0
    } else if starts_word(key, pos) {
        60.0
    } else {
        40.0
    };
    base - (key_len.min(80) as f32) * 0.15
}

/// What the words of a search add when they are found in a name together,
/// as they were typed (see [`EntryExpr::phrase_quality`]): about one step of
/// [`match_quality`], so that `annual_report_v2.docx` comes before
/// `annual budget and report.xlsx` for `annual report`.
const PHRASE_BONUS: f32 = 10.0;

#[inline]
fn recency_bonus(now_ns: i64, mtime_ns: i64) -> f32 {
    const DAY_NS: i64 = 86_400 * 1_000_000_000;
    let age = now_ns.saturating_sub(mtime_ns);
    if age < 0 {
        0.0
    } else if age < DAY_NS {
        8.0
    } else if age < 7 * DAY_NS {
        6.0
    } else if age < 30 * DAY_NS {
        4.0
    } else if age < 365 * DAY_NS {
        2.0
    } else {
        0.0
    }
}

/// All the categories as a `type:` bitmask helper (used by tests and the UI).
pub fn category_mask(cats: &[Category]) -> u32 {
    cats.iter().fold(0, |m, c| m | 1 << (*c as u32))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filetypes::ContentKind;
    use crate::query::{parse, Now};
    use crate::table::Meta;

    const NOW: Now = Now {
        unix_secs: 1_715_774_400,
        offset_secs: 0,
    };
    const NOW_NS: i64 = 1_715_774_400 * 1_000_000_000;
    const DAY_NS: i64 = 86_400 * 1_000_000_000;

    fn sep(s: &str) -> String {
        s.replace('/', std::path::MAIN_SEPARATOR_STR)
    }

    /// Build a table from `(path, size, age in days)`; a trailing slash makes
    /// a directory.
    fn table(files: &[(&str, u64, i64)]) -> FileTable {
        let mut t = FileTable::new();
        let root = t.ensure_root(&sep("/r"));
        let mut dropped = Vec::new();
        for (path, size, age_days) in files {
            let is_dir = path.ends_with('/');
            let parts: Vec<&str> = path.trim_end_matches('/').split('/').collect();
            let mut dir = root;
            for (i, part) in parts.iter().enumerate() {
                let last = i + 1 == parts.len();
                let meta = if last && !is_dir {
                    Meta {
                        is_dir: false,
                        size: *size,
                        mtime: NOW_NS - age_days * DAY_NS,
                        kind: Some(ContentKind::Text),
                        online: false,
                    }
                } else {
                    Meta {
                        is_dir: true,
                        size: 0,
                        mtime: 0,
                        kind: None,
                        online: false,
                    }
                };
                let up = t.upsert(dir, part, meta, &mut dropped);
                if meta.is_dir {
                    dir = t.dir_of_entry(up.index).unwrap();
                }
            }
        }
        t
    }

    fn sample() -> FileTable {
        table(&[
            ("Taxes/return-2023.pdf", 5_000, 400),
            ("Taxes/return-2022.pdf", 4_000, 800),
            ("Taxes/notes.txt", 100, 3),
            ("Work/Report Final.docx", 20_000, 1),
            ("Work/report-draft.docx", 15_000, 10),
            ("Work/Budget.XLSX", 9_000, 40),
            ("Work/Résumé.pdf", 2_000, 100),
            ("Photos/IMG_0001.JPG", 3_000_000, 500),
            ("Photos/IMG_0002.jpg", 4_000_000, 499),
            ("Photos/holiday report.png", 500_000, 5),
            ("src/main.rs", 800, 2),
            ("src/lib/report_gen.rs", 1_200, 2),
            ("empty.txt", 0, 0),
        ])
    }

    fn search_with(t: &FileTable, q: &str, options: SearchOptions) -> Vec<String> {
        let query = parse(q, &options, NOW);
        let expr = EntryExpr::compile(&query, &options, t, Side::Names, NOW_NS);
        let cancel = AtomicBool::new(false);
        let mut hits = expr.run(t, &cancel);
        hits.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.index.cmp(&b.index)));
        hits.iter().map(|h| t.name(h.index).to_string()).collect()
    }

    fn names_mode() -> SearchOptions {
        SearchOptions {
            mode: SearchMode::Names,
            ..Default::default()
        }
    }

    fn search(t: &FileTable, q: &str) -> Vec<String> {
        search_with(t, q, names_mode())
    }

    fn sorted(mut v: Vec<String>) -> Vec<String> {
        v.sort();
        v
    }

    #[test]
    fn single_term_is_substring_of_name() {
        let t = sample();
        assert_eq!(
            sorted(search(&t, "report")),
            [
                "Report Final.docx",
                "holiday report.png",
                "report-draft.docx",
                "report_gen.rs"
            ]
        );
        // Folder names do not match a single term (only the folder itself).
        assert_eq!(search(&t, "taxes"), ["Taxes"]);
        assert_eq!(search(&t, "nomatch"), Vec::<String>::new());
    }

    #[test]
    fn case_and_accent_insensitive_by_default() {
        let t = sample();
        assert_eq!(search(&t, "resume"), ["Résumé.pdf"]);
        assert_eq!(search(&t, "BUDGET"), ["Budget.XLSX"]);
        let exact = SearchOptions {
            match_case: true,
            ..names_mode()
        };
        assert_eq!(search_with(&t, "budget", exact), Vec::<String>::new());
        assert_eq!(search_with(&t, "Budget", exact), ["Budget.XLSX"]);
        assert_eq!(search_with(&t, "resume", exact), Vec::<String>::new());
    }

    #[test]
    fn ranking_prefers_better_matches() {
        let t = sample();
        let hits = search(&t, "report");
        // Prefix matches beat mid-name matches.
        let pos = |n: &str| hits.iter().position(|h| h == n).unwrap();
        assert!(pos("Report Final.docx") < pos("holiday report.png"));
        assert!(pos("report-draft.docx") < pos("holiday report.png"));
        // Exact stem match wins.
        assert_eq!(search(&t, "notes")[0], "notes.txt");
        assert_eq!(search(&t, "main.rs")[0], "main.rs");
    }

    #[test]
    fn the_words_of_the_search_together_are_judged_as_one() {
        let t = table(&[
            ("Papers/Annual Report.pdf", 1_000, 900),
            ("Papers/AnnualReport.txt", 1_000, 900),
            ("Papers/annual_report_v2.docx", 1_000, 900),
            ("Papers/Report Annual.pdf", 1_000, 900),
            // Newer, with the words here and there.
            ("Papers/annual budget and report 2024.xlsx", 1_000, 0),
            ("Bits and Bobs/", 0, 0),
            ("Bits and Bobs/Taxes/Sandy 2024 Assessment.pdf", 1_000, 0),
            ("Bits and Bobs notes.txt", 1_000, 0),
        ]);
        let hits = search(&t, "annual report");
        let pos = |n: &str| hits.iter().position(|h| h == n).unwrap();
        // A name that is the search, however its words are run together,
        // comes before one that merely begins with one of them.
        assert_eq!(
            sorted(hits[..2].to_vec()),
            ["Annual Report.pdf", "AnnualReport.txt"]
        );
        // The words together, then the words apart, however new.
        assert!(pos("annual_report_v2.docx") < pos("annual budget and report 2024.xlsx"));
        // The order they were typed in counts.
        assert!(pos("Annual Report.pdf") < pos("Report Annual.pdf"));
        assert!(pos("Report Annual.pdf") > pos("annual_report_v2.docx"));
        // A filter is not one of the words.
        assert_eq!(search(&t, "annual report ext:pdf")[0], "Annual Report.pdf");

        // Two of the words are in a folder's name and one in the file's.
        assert_eq!(
            search(&t, "bits and bobs"),
            [
                "Bits and Bobs",
                "Bits and Bobs notes.txt",
                "Sandy 2024 Assessment.pdf"
            ]
        );
    }

    #[test]
    fn multiple_terms_may_match_parent_folders() {
        let t = sample();
        assert_eq!(
            sorted(search(&t, "taxes return")),
            ["return-2022.pdf", "return-2023.pdf"]
        );
        assert_eq!(search(&t, "taxes 2023"), ["return-2023.pdf"]);
        assert_eq!(search(&t, "work report draft"), ["report-draft.docx"]);
        // But at least one term has to hit the name: "taxes r" must not
        // list the root directory's unrelated children.
        assert_eq!(search(&t, "photos work"), Vec::<String>::new());
    }

    #[test]
    fn path_terms() {
        let t = sample();
        assert_eq!(
            sorted(search(&t, "path:src")),
            ["lib", "main.rs", "report_gen.rs", "src"]
        );
        assert_eq!(search(&t, "src/main"), ["main.rs"]);
        assert_eq!(search(&t, r"src\lib\rep"), ["report_gen.rs"]);
        assert_eq!(sorted(search(&t, "path:taxes ext:txt")), ["notes.txt"]);
    }

    #[test]
    fn negation_and_or() {
        let t = sample();
        assert_eq!(
            sorted(search(&t, "report -draft")),
            ["Report Final.docx", "holiday report.png", "report_gen.rs"]
        );
        assert_eq!(
            sorted(search(&t, "budget | notes")),
            ["Budget.XLSX", "notes.txt"]
        );
        assert_eq!(
            sorted(search(&t, "report !ext:docx")),
            ["holiday report.png", "report_gen.rs"]
        );
        assert_eq!(
            sorted(search(&t, "budget OR notes")),
            ["Budget.XLSX", "notes.txt"]
        );
    }

    #[test]
    fn alternatives_of_different_kinds() {
        let t = sample();
        // A word or a filter: either is enough.
        assert_eq!(
            sorted(search(&t, "budget | ext:jpg")),
            ["Budget.XLSX", "IMG_0001.JPG", "IMG_0002.jpg"]
        );
        assert_eq!(
            sorted(search(&t, "ext:jpg | budget")),
            ["Budget.XLSX", "IMG_0001.JPG", "IMG_0002.jpg"]
        );
        assert_eq!(
            sorted(search(&t, "notes | *.xlsx | r?sum?")),
            ["Budget.XLSX", "Résumé.pdf", "notes.txt"]
        );
        assert_eq!(
            sorted(search(&t, "budget | type:image")),
            [
                "Budget.XLSX",
                "IMG_0001.JPG",
                "IMG_0002.jpg",
                "holiday report.png"
            ]
        );
        assert_eq!(
            sorted(search(&t, "budget | size:>3500kb")),
            ["Budget.XLSX", "IMG_0002.jpg"]
        );
        // Wildcards as alternatives.
        assert_eq!(
            sorted(search(&t, "bud* | not*")),
            ["Budget.XLSX", "notes.txt"]
        );
        // With a further term, which every result has to meet.
        assert_eq!(
            sorted(search(&t, "report draft | ext:png")),
            ["holiday report.png", "report-draft.docx"]
        );
        assert_eq!(
            sorted(search(&t, "work report | ext:xlsx")),
            ["Report Final.docx", "report-draft.docx"]
        );
        // A folder's name alone still does not list what is in the folder.
        assert_eq!(search(&t, "photos ext:jpg"), Vec::<String>::new());
        assert_eq!(
            sorted(search(&t, "path:photos ext:jpg")),
            ["IMG_0001.JPG", "IMG_0002.jpg"]
        );
    }

    #[test]
    fn filters() {
        let t = sample();
        assert_eq!(
            sorted(search(&t, "ext:jpg")),
            ["IMG_0001.JPG", "IMG_0002.jpg"]
        );
        assert_eq!(
            sorted(search(&t, "*.jpg")),
            ["IMG_0001.JPG", "IMG_0002.jpg"]
        );
        assert_eq!(sorted(search(&t, "type:image")).len(), 3);
        assert_eq!(sorted(search(&t, "ext:pdf,xlsx")).len(), 4);
        assert_eq!(
            sorted(search(&t, "size:>1mb")),
            ["IMG_0001.JPG", "IMG_0002.jpg"]
        );
        assert_eq!(search(&t, "size:empty"), ["empty.txt"]);
        assert_eq!(
            sorted(search(&t, "folder:")),
            ["Photos", "Taxes", "Work", "lib", "src"]
        );
        assert_eq!(search(&t, "folder:tax"), ["Taxes"]);
        assert_eq!(sorted(search(&t, "modified:today")), ["empty.txt"]);
        assert_eq!(
            sorted(search(&t, "modified:3d file:")),
            [
                "Report Final.docx",
                "empty.txt",
                "main.rs",
                "notes.txt",
                "report_gen.rs"
            ]
        );
        assert_eq!(search(&t, "ext:nosuchext"), Vec::<String>::new());
    }

    /// Folders of films and of music, some of them in one another.
    fn media() -> FileTable {
        table(&[
            ("Video/a.avi", 1, 1),
            ("Video/clips/b.avi", 1, 1),
            ("Video/tmp/f.avi", 1, 1),
            ("Video2/c.avi", 1, 1),
            ("Music/d.mp3", 1, 1),
            ("Music/Video/e.avi", 1, 1),
        ])
    }

    #[test]
    fn a_folder_with_a_path_is_where_to_look() {
        let t = media();
        // What the folder holds, and what the folders inside it hold: not
        // the folder of the same name elsewhere, nor one whose name goes on.
        assert_eq!(
            sorted(search(&t, "in:/r/Video ext:avi")),
            ["a.avi", "b.avi", "f.avi"]
        );
        // Not the folder itself.
        assert_eq!(
            sorted(search(&t, "in:/r/Video")),
            ["a.avi", "b.avi", "clips", "f.avi", "tmp"]
        );
        // However the path is written.
        for same in [
            "in:/r/Video/",
            r"in:\r\Video",
            "in:/r//Video",
            "in:/r/./Video",
            "in:/R/VIDEO",
            r#"in:"/r/Video""#,
        ] {
            assert_eq!(
                sorted(search(&t, &format!("{same} ext:avi"))),
                ["a.avi", "b.avi", "f.avi"],
                "{same}"
            );
        }
        // A part of a name is not the folder.
        assert_eq!(search(&t, "in:/r/Vide ext:avi"), Vec::<String>::new());
        assert_eq!(search(&t, "in:/Video ext:avi"), Vec::<String>::new());
        // With what else is searched for.
        assert_eq!(search(&t, "in:/r/Video clips"), ["clips"]);
        assert_eq!(sorted(search(&t, "in:/r/Video b")), ["b.avi"]);
        // The folder everything is in.
        for all in ["in:/r", "in:/"] {
            assert_eq!(search(&t, &format!("{all} ext:avi")).len(), 5, "{all}");
        }
        // Upper and lower case, when they are to be matched exactly.
        let exact = SearchOptions {
            match_case: true,
            ..names_mode()
        };
        assert_eq!(
            search_with(&t, "in:/r/video ext:avi", exact),
            Vec::<String>::new()
        );
        assert_eq!(search_with(&t, "in:/r/Video ext:avi", exact).len(), 3);
    }

    #[test]
    fn a_folder_wherever_it_is() {
        let t = media();
        // The end of a path: every folder named so.
        assert_eq!(
            sorted(search(&t, "in:video/ ext:avi")),
            ["a.avi", "b.avi", "e.avi", "f.avi"]
        );
        assert_eq!(search(&t, "in:music/video ext:avi"), ["e.avi"]);
        assert_eq!(search(&t, "in:video/tmp ext:avi"), ["f.avi"]);
        assert_eq!(search(&t, "in:ideo/ ext:avi"), Vec::<String>::new());
        assert_eq!(search(&t, "in:./ ext:avi"), Vec::<String>::new());
        // Wildcards stand for characters of one folder name.
        assert_eq!(
            sorted(search(&t, "in:/r/Vid* ext:avi")),
            ["a.avi", "b.avi", "c.avi", "f.avi"]
        );
        assert_eq!(search(&t, "in:/r/Video? ext:avi"), ["c.avi"]);
        assert_eq!(search(&t, "in:/*/tmp ext:avi"), Vec::<String>::new());
        assert_eq!(search(&t, "in:/r/*/tmp ext:avi"), ["f.avi"]);
        assert_eq!(
            sorted(search(&t, "in:*/video ext:avi")),
            ["a.avi", "b.avi", "e.avi", "f.avi"]
        );
    }

    #[test]
    fn several_folders_and_folders_left_out() {
        let t = media();
        assert_eq!(
            sorted(search(&t, "in:/r/Video2;/r/Music file:")),
            ["c.avi", "d.mp3", "e.avi"]
        );
        assert_eq!(
            sorted(search(&t, "in:/r/Video;!/r/Video/tmp ext:avi")),
            ["a.avi", "b.avi"]
        );
        assert_eq!(
            sorted(search(&t, "in:!/r/Video ext:avi")),
            ["c.avi", "e.avi"]
        );
        assert_eq!(
            sorted(search(&t, "-in:/r/Video ext:avi")),
            ["c.avi", "e.avi"]
        );
        assert_eq!(
            sorted(search(&t, "ext:avi NOT in:/r/Video;/r/Video2")),
            ["e.avi"]
        );
        assert_eq!(
            sorted(search(&t, "in:!tmp/;!clips/ ext:avi")),
            ["a.avi", "c.avi", "e.avi"]
        );
        // As alternatives.
        assert_eq!(
            sorted(search(&t, "in:/r/Video2 | in:/r/Music/Video | mp3")),
            ["c.avi", "d.mp3", "e.avi"]
        );
        // A folder that is not there holds nothing, and leaves nothing out.
        assert_eq!(search(&t, "in:/r/Films"), Vec::<String>::new());
        assert_eq!(search(&t, "in:!/r/Films ext:avi").len(), 5);
    }

    #[test]
    fn a_folder_that_is_not_in_the_index_is_said_to_be_missing() {
        let t = media();
        let warnings = |q: &str| {
            let query = parse(q, &names_mode(), NOW);
            EntryExpr::compile(&query, &names_mode(), &t, Side::Names, NOW_NS).warnings
        };
        assert_eq!(
            warnings("in:/r/Films ext:avi"),
            ["There is no folder \u{201c}/r/Films\u{201d} in the index."]
        );
        // Each that is missing, as it was written.
        assert_eq!(
            warnings("in:/r/Video;/r/Vidoe;films/;~/nowhere/at/all"),
            [
                "There is no folder \u{201c}/r/Vidoe\u{201d} in the index.",
                "There is no folder \u{201c}films/\u{201d} in the index.",
                "There is no folder \u{201c}~/nowhere/at/all\u{201d} in the index.",
            ]
        );
        assert_eq!(warnings("in:./").len(), 1);
        // Folders that are there, a folder that holds only folders, the
        // folder all of them are in, and one above that.
        for known in [
            "in:/r/Video",
            "in:/r/Video;music/",
            "in:/r/Vid*",
            "in:/r/video/TMP",
            "in:/r",
            "in:/",
        ] {
            assert_eq!(warnings(known), Vec::<String>::new(), "{known}");
        }
        // Nothing is said about a folder that is to be left out.
        for left_out in ["in:!/r/Films", "-in:/r/Films", "in:/r;!/r/Films"] {
            assert_eq!(warnings(left_out), Vec::<String>::new(), "{left_out}");
        }
    }

    #[test]
    fn folders_and_files_by_name() {
        let t = media();
        assert_eq!(
            sorted(search(&t, "folder:video")),
            ["Video", "Video", "Video2"]
        );
        assert_eq!(
            sorted(search(&t, "folder:video;music")),
            ["Music", "Video", "Video", "Video2"]
        );
        assert_eq!(
            sorted(search(&t, "folder:video;!video2")),
            ["Video", "Video"]
        );
        assert_eq!(
            sorted(search(&t, "folder:vid*2;cl?ps")),
            ["Video2", "clips"]
        );
        assert_eq!(search(&t, "file:video"), Vec::<String>::new());
        assert_eq!(sorted(search(&t, "file:mp3;c.")), ["c.avi", "d.mp3"]);
        // Everything but the folders of that name: the files are left.
        assert_eq!(
            sorted(search(&t, "-folder:video video")),
            Vec::<String>::new()
        );
        assert_eq!(
            sorted(search(&t, "-folder:video -ext:avi")),
            ["Music", "clips", "d.mp3", "tmp"]
        );
        assert_eq!(
            sorted(search(&t, "folder:!video;!music -ext:avi")),
            ["clips", "d.mp3", "tmp"]
        );
        // A folder by its name, or something else altogether.
        assert_eq!(sorted(search(&t, "mp3 | folder:tmp")), ["d.mp3", "tmp"]);
        assert_eq!(sorted(search(&t, "folder:tmp | mp3")), ["d.mp3", "tmp"]);
        // A folder of some name in a folder of another.
        assert_eq!(search(&t, "folder:video music"), ["Video"]);
    }

    #[test]
    fn folders_by_their_path_are_folders_all_the_same() {
        let t = media();
        // A path after `folder:` is looked for in the folders' own paths,
        // as a word with a separator is in any path: it lists folders, and
        // never what is in one.
        assert_eq!(
            sorted(search(&t, "folder:/r/Video")),
            ["Video", "Video2", "clips", "tmp"]
        );
        assert_eq!(search(&t, "folder:music/video"), ["Video"]);
        assert_eq!(sorted(search(&t, "folder:video/")), ["clips", "tmp"]);
        assert_eq!(search(&t, "folder:/r/Video ext:avi"), Vec::<String>::new());
    }

    #[test]
    fn in_a_folder_by_its_name() {
        let t = media();
        // What is in the folders that `folder:video` lists: whatever their
        // names go on with, wherever they are, and however deep in them.
        assert_eq!(
            sorted(search(&t, "folder:video")),
            ["Video", "Video", "Video2"]
        );
        assert_eq!(
            sorted(search(&t, "in:video")),
            ["a.avi", "b.avi", "c.avi", "clips", "e.avi", "f.avi", "tmp"]
        );
        assert_eq!(
            sorted(search(&t, "in:video ext:avi")),
            ["a.avi", "b.avi", "c.avi", "e.avi", "f.avi"]
        );
        // A part of the name, in any case.
        assert_eq!(sorted(search(&t, "in:IDEO2")), ["c.avi"]);
        assert_eq!(sorted(search(&t, "in:usi")), ["Video", "d.mp3", "e.avi"]);
        assert_eq!(search(&t, "in:clip"), ["b.avi"]);
        // The folder is not in itself, and a file's name is no folder's.
        assert_eq!(search(&t, "in:tmp"), ["f.avi"]);
        assert_eq!(search(&t, "in:avi"), Vec::<String>::new());
        // With what else is searched for, which is looked for in the names
        // of what is there and not in that of the folder.
        assert_eq!(search(&t, "in:video clips"), ["clips"]);
        assert_eq!(search(&t, "in:video b"), ["b.avi"]);
        assert_eq!(search(&t, "in:music video"), ["Video"]);
        assert_eq!(search(&t, "in:video video"), Vec::<String>::new());
        // Wildcards are for the whole name, or a whole word of it.
        assert_eq!(sorted(search(&t, "in:vid*2")), ["c.avi"]);
        assert_eq!(sorted(search(&t, "in:m?sic file:")), ["d.mp3", "e.avi"]);
        assert_eq!(search(&t, "in:video?"), ["c.avi"]);
        // Several, and some left out.
        assert_eq!(sorted(search(&t, "in:clips;tmp")), ["b.avi", "f.avi"]);
        assert_eq!(
            sorted(search(&t, "in:video;!tmp;!clips ext:avi")),
            ["a.avi", "c.avi", "e.avi"]
        );
        assert_eq!(sorted(search(&t, "in:!video file:")), ["d.mp3"]);
        assert_eq!(sorted(search(&t, "-in:video file:")), ["d.mp3"]);
        assert_eq!(sorted(search(&t, "in:clips | mp3")), ["b.avi", "d.mp3"]);
        // A name next to a path.
        assert_eq!(
            sorted(search(&t, "in:/r/Video2;music file:")),
            ["c.avi", "d.mp3", "e.avi"]
        );
        // Whole words, and upper and lower case, when they are asked for.
        let whole = SearchOptions {
            whole_word: true,
            ..names_mode()
        };
        assert_eq!(
            sorted(search_with(&t, "in:video ext:avi", whole)),
            ["a.avi", "b.avi", "e.avi", "f.avi"]
        );
        let exact = SearchOptions {
            match_case: true,
            ..names_mode()
        };
        assert_eq!(
            search_with(&t, "in:video ext:avi", exact),
            Vec::<String>::new()
        );
        assert_eq!(search_with(&t, "in:Video ext:avi", exact).len(), 5);
    }

    #[test]
    fn in_a_folder_that_was_chosen_to_be_indexed() {
        // The folders that were added have no entry of their own, and the
        // folders above them are not in the index at all.
        let mut t = FileTable::new();
        let mut dropped = Vec::new();
        let file = Meta {
            is_dir: false,
            size: 1,
            mtime: 0,
            kind: None,
            online: false,
        };
        let documents = t.ensure_root(&sep("/home/ann/Documents"));
        t.upsert(documents, "letter.txt", file, &mut dropped);
        let films = t.ensure_root(&sep("/mnt/films"));
        t.upsert(films, "holiday.avi", file, &mut dropped);
        assert_eq!(search(&t, "in:documents"), ["letter.txt"]);
        assert_eq!(search(&t, "in:docu"), ["letter.txt"]);
        assert_eq!(search(&t, "in:ann"), ["letter.txt"]);
        assert_eq!(search(&t, "in:films;!mnt"), Vec::<String>::new());
        assert_eq!(search(&t, "in:!home"), ["holiday.avi"]);
        assert_eq!(search(&t, "in:letter"), Vec::<String>::new());
    }

    #[test]
    fn a_name_that_is_no_folders_is_said_to_be_missing() {
        let t = media();
        let warnings = |q: &str| {
            let query = parse(q, &names_mode(), NOW);
            EntryExpr::compile(&query, &names_mode(), &t, Side::Names, NOW_NS).warnings
        };
        assert_eq!(
            warnings("in:films ext:avi"),
            ["There is no folder named like \u{201c}films\u{201d} in the index."]
        );
        // A file of that name is no folder.
        assert_eq!(warnings("in:avi").len(), 1);
        assert_eq!(warnings("in:video;films;fil*").len(), 2);
        for fine in ["in:video", "in:vid*", "in:tmp", "in:!films", "-in:films"] {
            assert_eq!(warnings(fine), Vec::<String>::new(), "{fine}");
        }
    }

    #[test]
    fn places_as_expressions() {
        let matches = |place: &str, path: &str| {
            let places = [place.to_string()];
            places_regex(&places, Some(&sep("/home/ann")), false)
                .unwrap()
                .is_some_and(|re| re.is_match(&sep(path)))
        };
        assert!(matches("/mnt/video", "/mnt/video"));
        assert!(matches("/mnt/video", "/mnt/video/2024/may"));
        assert!(!matches("/mnt/video", "/mnt/video2"));
        assert!(!matches("/mnt/video", "/mnt"));
        assert!(!matches("/mnt/video", "/backup/mnt/video"));
        // The home folder.
        assert!(matches("~", "/home/ann"));
        assert!(matches("~/music", "/home/ann/music/live"));
        assert!(!matches("~/music", "/home/ben/music"));
        assert!(!matches("~music", "/home/ann/music"));
        // Not from the top.
        assert!(matches("ann/music", "/home/ann/music"));
        assert!(matches("music/", "/home/ann/music/live"));
        assert!(!matches("nn/music", "/home/ann/music"));
        assert!(!matches("ann/mus", "/home/ann/music"));
        // What an expression would take for its own is taken as it is.
        assert!(matches("/a+b/(c)", "/a+b/(c)/d"));
        assert!(!matches("/a.b", "/axb"));
        // Nothing to be in.
        for nowhere in ["", ".", "./"] {
            let places = [nowhere.to_string()];
            assert!(places_regex(&places, None, false).unwrap().is_none());
        }
        // Without a home folder, `~` is a name like any other.
        assert!(place_pattern("~/music", None, false).is_some());
    }

    #[test]
    fn wildcards() {
        let t = sample();
        assert_eq!(
            sorted(search(&t, "img_000?.jpg")),
            ["IMG_0001.JPG", "IMG_0002.jpg"]
        );
        assert_eq!(
            sorted(search(&t, "re*.docx")),
            ["Report Final.docx", "report-draft.docx"]
        );
        // A wildcard matches a whole name or a whole word, not a part of one.
        assert_eq!(search(&t, "eport*"), Vec::<String>::new());
        assert_eq!(search(&t, "r?sum?.pdf"), ["Résumé.pdf"]);
        // The name without its extension.
        assert_eq!(
            sorted(search(&t, "img_000?")),
            ["IMG_0001.JPG", "IMG_0002.jpg"]
        );
        assert_eq!(search(&t, "r?sum?"), ["Résumé.pdf"]);
        assert_eq!(search(&t, "name:b?dget"), ["Budget.XLSX"]);
        // One word of the name.
        assert_eq!(
            sorted(search(&t, "rep?rt")),
            [
                "Report Final.docx",
                "holiday report.png",
                "report-draft.docx",
                "report_gen.rs"
            ]
        );
        assert_eq!(search(&t, "hol*"), ["holiday report.png"]);
        assert_eq!(search(&t, "dr?ft"), ["report-draft.docx"]);
        assert_eq!(search(&t, "ho?day"), Vec::<String>::new());
        // With another term, and excluded.
        assert_eq!(search(&t, "rep*t fin*"), ["Report Final.docx"]);
        assert_eq!(
            sorted(search(&t, "report -dr?ft -*.rs")),
            ["Report Final.docx", "holiday report.png"]
        );
        // Exact case.
        let exact = SearchOptions {
            match_case: true,
            ..names_mode()
        };
        assert_eq!(
            sorted(search_with(&t, "Rep?rt", exact)),
            ["Report Final.docx"]
        );
    }

    #[test]
    fn regex() {
        let t = sample();
        assert_eq!(
            sorted(search(&t, r"regex:^IMG_\d{4}\.jpe?g$")),
            ["IMG_0001.JPG", "IMG_0002.jpg"]
        );
        let opts = SearchOptions {
            regex: true,
            ..names_mode()
        };
        assert_eq!(
            sorted(search_with(&t, r"return-20(22|23)", opts)),
            ["return-2022.pdf", "return-2023.pdf"]
        );
        // Invalid patterns match nothing and explain why.
        let query = parse("regex:(unclosed", &names_mode(), NOW);
        let expr = EntryExpr::compile(&query, &names_mode(), &t, Side::Names, NOW_NS);
        assert!(expr.is_impossible());
        assert_eq!(expr.warnings.len(), 1);
    }

    #[test]
    fn whole_word() {
        let t = sample();
        let opts = SearchOptions {
            whole_word: true,
            ..names_mode()
        };
        assert_eq!(
            sorted(search_with(&t, "report", opts)),
            [
                "Report Final.docx",
                "holiday report.png",
                "report-draft.docx",
                "report_gen.rs"
            ]
        );
        assert_eq!(search_with(&t, "repor", opts), Vec::<String>::new());
        assert_eq!(search_with(&t, "img", opts).len(), 2);
    }

    #[test]
    fn whole_word_respects_unicode_boundaries() {
        let t = table(&[
            ("annual-report.txt", 1, 0),
            ("annual—report.txt", 1, 0),
            ("“report”.txt", 1, 0),
            ("éreport.txt", 1, 0),
            ("reporté.txt", 1, 0),
            ("reports.txt", 1, 0),
        ]);
        for match_case in [false, true] {
            let opts = SearchOptions {
                whole_word: true,
                match_case,
                ..names_mode()
            };
            assert_eq!(
                sorted(search_with(&t, "report", opts)),
                ["annual-report.txt", "annual—report.txt", "“report”.txt"],
                "match_case={match_case}"
            );
        }
    }

    #[test]
    fn word_edges_decode_only_the_neighbouring_character() {
        let hay = "a—report”é".as_bytes();
        let pos = "a—".len();
        let end = pos + "report".len();
        assert!(starts_word(hay, pos));
        assert!(ends_word(hay, end));
        assert!(starts_word(hay, 0));
        assert!(ends_word(hay, hay.len()));
        // Letters, ASCII or not, join words.
        assert!(!starts_word(b"areport", 1));
        assert!(!ends_word("reporté".as_bytes(), 6));
        assert!(!starts_word("éreport".as_bytes(), 2));
        // Bytes that are not valid UTF-8 never separate words.
        assert!(!starts_word(b"\x80report", 1));
        assert!(!starts_word(b"\xe2\x80report", 2));
        assert!(!ends_word(b"report\x80", 6));
        assert!(!ends_word(b"report\xe2\x80", 6));
    }

    #[test]
    fn unicode_punctuation_ranks_as_a_word_start() {
        // The search begins a word after an em dash, as after '-'; after a
        // letter it is in the middle of one.
        let quality = |name: &str| {
            let pos = name.find("report").unwrap();
            match_quality(name.as_bytes(), pos, "report".len())
        };
        let len_penalty = |name: &str| name.len() as f32 * 0.15;
        for (name, base) in [
            ("annual-report.txt", 60.0),
            ("annual—report.txt", 60.0),
            ("“report”.txt", 60.0),
            ("annualreport.txt", 40.0),
            ("annualéreport.txt", 40.0),
        ] {
            assert!(
                (quality(name) - (base - len_penalty(name))).abs() < 1e-4,
                "{name}"
            );
        }
    }

    #[test]
    fn empty_query_matches_everything_live() {
        let mut t = sample();
        let all = search(&t, "");
        assert_eq!(all.len(), t.live_count());
        let idx = t.find_path(&sep("/r/empty.txt")).unwrap();
        t.remove(idx, &mut Vec::new());
        assert_eq!(search(&t, "").len(), t.live_count());
        assert_eq!(search(&t, "empty"), Vec::<String>::new());
    }

    #[test]
    fn content_scoped_terms_never_match_names() {
        let t = sample();
        assert_eq!(search(&t, "content:report"), Vec::<String>::new());
        let contents = SearchOptions {
            mode: SearchMode::Contents,
            ..Default::default()
        };
        assert_eq!(search_with(&t, "report", contents), Vec::<String>::new());
        // Filters still work in contents mode (they list files).
        assert_eq!(search_with(&t, "ext:xlsx", contents), ["Budget.XLSX"]);
    }

    #[test]
    fn content_filter_side_keeps_only_entry_constraints() {
        let t = sample();
        let options = SearchOptions::default();
        let matching = |query: &str| -> Vec<String> {
            let query = parse(query, &options, NOW);
            let expr = EntryExpr::compile(&query, &options, &t, Side::ContentFilter, NOW_NS);
            (0..t.len() as u32)
                .filter(|&i| expr.eval(&t, i).is_some())
                .map(|i| t.name(i).to_string())
                .collect()
        };
        // "report" is enforced by the content index; the rest is checked here.
        assert_eq!(
            matching("report ext:docx -draft name:final"),
            ["Report Final.docx"]
        );
        // So is where a file is.
        assert_eq!(
            matching("report in:/r/Work;/r/src;!/r/src/lib"),
            [
                "Report Final.docx",
                "report-draft.docx",
                "Budget.XLSX",
                "Résumé.pdf",
                "main.rs",
                "lib"
            ]
        );
    }

    #[test]
    fn cancellation_returns_quickly() {
        let t = sample();
        let query = parse("report", &names_mode(), NOW);
        let expr = EntryExpr::compile(&query, &names_mode(), &t, Side::Names, NOW_NS);
        let cancel = AtomicBool::new(true);
        assert!(expr.run(&t, &cancel).is_empty());
    }

    #[test]
    fn glob_translation() {
        assert_eq!(glob_to_regex("*.pdf"), r"(?s)^.*\.pdf$");
        assert_eq!(glob_to_regex("a?c"), "(?s)^a.c$");
        assert_eq!(glob_to_regex("a+b"), r"(?s)^a\+b$");
        assert_eq!(simple_extension_glob("*.pdf"), Some("pdf"));
        assert_eq!(simple_extension_glob("*.tar.gz"), None);
        assert_eq!(simple_extension_glob("a*.pdf"), None);
    }

    #[test]
    fn large_table_scan_matches_full_pass() {
        // Cross-check the arena-scan strategy against brute force on a table
        // spanning several chunks.
        let mut t = FileTable::new();
        let root = t.ensure_root(&sep("/big"));
        let mut dropped = Vec::new();
        let words = ["alpha", "beta", "gamma", "delta", "report", "Résumé", "x"];
        for i in 0..100_000u32 {
            let name = format!(
                "{}-{}-{}.dat",
                words[(i % 7) as usize],
                words[((i / 7) % 7) as usize],
                i
            );
            t.upsert(
                root,
                &name,
                Meta {
                    is_dir: false,
                    size: i as u64,
                    mtime: 0,
                    kind: None,
                    online: false,
                },
                &mut dropped,
            );
        }
        for q in ["report", "resume beta", "gamma-delta", "9999", "alpha | x"] {
            let query = parse(q, &names_mode(), NOW);
            let expr = EntryExpr::compile(&query, &names_mode(), &t, Side::Names, NOW_NS);
            assert!(expr.scan_plan().is_some(), "{q} should use the arena scan");
            let cancel = AtomicBool::new(false);
            let fast: Vec<u32> = expr.run(&t, &cancel).iter().map(|h| h.index).collect();
            let brute: Vec<u32> = (0..t.len() as u32)
                .filter(|&i| expr.eval(&t, i).is_some())
                .collect();
            assert_eq!(fast, brute, "query {q}");
            assert!(!fast.is_empty(), "query {q}");
        }
    }
}
