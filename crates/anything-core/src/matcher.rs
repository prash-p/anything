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

use std::path::MAIN_SEPARATOR;
use std::sync::atomic::{AtomicBool, Ordering};

use memchr::memmem;
use rayon::prelude::*;

use crate::filetypes::Category;
use crate::query::{Atom, AtomKind, Query, Range, Scope, SearchMode, SearchOptions};
use crate::table::FileTable;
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
    Never,
}

struct EntryAtom {
    negated: bool,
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
                    pred,
                });
            }
            groups.push(alts);
        }
        EntryExpr {
            groups,
            has_name_terms,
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
                let (matched, name_pos) = self.eval_pred(&atom.pred, table, idx);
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
        let mut score = best_quality;
        if name_hits > 1 {
            score += 3.0 * (name_hits - 1) as f32;
        }
        if name_hits > 0 {
            score += recency_bonus(self.now_ns, table.mtime(idx));
        }
        Some(score)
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

fn compile_atom(
    atom: &Atom,
    options: &SearchOptions,
    table: &FileTable,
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
            if scope != Scope::Content && scope != Scope::Path && text.chars().any(is_separator) {
                scope = Scope::Path;
            }
            match scope {
                Scope::Content => Pred::Never,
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
            if let (Some(ext), false) = (simple_extension_glob(pattern), options.match_case) {
                return match table.lookup_ext(&ext.to_lowercase()) {
                    Some(id) => Pred::Ext(vec![id]),
                    None => Pred::Never,
                };
            }
            let full_path = scope == Scope::Path || pattern.chars().any(is_separator);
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
                Ok(regex) => Pred::Glob {
                    regex,
                    exact,
                    full_path,
                    words,
                },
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
                Ok(regex) => Pred::Regex {
                    regex,
                    full_path: scope == Scope::Path,
                },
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
        AtomKind::Never => Pred::Never,
    }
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
        let query = parse("report ext:docx -draft name:final", &options, NOW);
        let expr = EntryExpr::compile(&query, &options, &t, Side::ContentFilter, NOW_NS);
        // "report" is enforced by the content index; the rest is checked here.
        let matching: Vec<String> = (0..t.len() as u32)
            .filter(|&i| expr.eval(&t, i).is_some())
            .map(|i| t.name(i).to_string())
            .collect();
        assert_eq!(matching, ["Report Final.docx"]);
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
