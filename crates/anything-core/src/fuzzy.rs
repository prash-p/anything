//! Typo tolerance.
//!
//! When a search finds nothing, the usual reason is a misspelt word. This
//! module looks for the words of a query that match nothing *on their own*
//! and replaces each with the nearest words that do exist, in file names or
//! in document text ([`correct`]). Words that match something are left
//! alone, so a search that is empty only because its words never occur
//! together stays empty.
//!
//! Misspellings occur in documents too, so a misspelt word may well match
//! something. Such a word is recognised by a near word that is far more
//! common. When a search still finds nothing, these words are replaced as
//! well; when it finds a little, the other spelling is offered as a
//! suggestion instead ([`doubtful`], [`rewrite`]).
//!
//! "Near" is measured in edits (a letter changed, added, dropped, or two
//! neighbours swapped): one edit for words of four letters or more, two for
//! words of eight or more. Shorter words are too ambiguous to guess.
//!
//! Words that match nothing are corrected in two passes. First against whole
//! words: `recieve` becomes `receive`. If that finds nothing and the search
//! matches word beginnings, against beginnings of the same length or longer,
//! for a word that is still being typed: `reciev` becomes `receiv`, which
//! finds `receive` and `received`.
//!
//! Before any of that, a word that matches nothing is looked for *inside*
//! the words of document text. Text is matched by the beginnings of its
//! words, so `balance` does not find `fetchAccountBalance`, nor
//! `versicherung` a `Krankenversicherung`: what was typed is spelt right
//! and is no word's beginning. Where words hold it, the search is run
//! again for those words ([`Correction::inside`]), and only a word that is
//! in no word at all is taken for a misspelt one.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use levenshtein_automata::{Distance, LevenshteinAutomatonBuilder, DFA, SINK_STATE};
use rayon::prelude::*;
use tantivy_fst::Automaton;

use crate::content::ContentIndex;
use crate::matcher::{EntryExpr, Side};
use crate::query::{
    plain_terms, Atom, AtomKind, Group, Now, Query, Scope, SearchMode, SearchOptions,
};
use crate::table::FileTable;
use crate::text::is_cjk;
use crate::tokenizer::{TokenCursor, MAX_TOKEN_BYTES};

/// How many replacements a word gets at most.
const MAX_REPLACEMENTS: usize = 3;
/// A further replacement must be at least this fraction (one in ...) as
/// common as the best one. Rarer near words are mostly misspellings
/// themselves.
const REPLACEMENT_FLOOR: u64 = 4;
/// Queries with more terms than this are not examined.
const MAX_TERMS: usize = 8;
/// A word that finds something is doubted when a near word is this many
/// times more common...
const DOUBT_FACTOR: u64 = 10;
/// ...and never when it occurs in more documents than this.
const DOUBT_ABOVE: u64 = 10_000;
/// Entries per unit of parallel work when file names are scanned.
const NAME_CHUNK: usize = 16 * 1024;

/// A word of the query that was replaced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Correction {
    /// The word that found nothing, in lower case.
    pub typed: String,
    /// Existing words used instead, most common first.
    pub used: Vec<String>,
    /// The word was not misspelt: it is no word's beginning, and was found
    /// inside other words. Every word that holds it is searched for, and
    /// `used` names the most common of them.
    pub inside: bool,
}

/// The number of edits a word of `chars` characters may be away from what
/// was typed.
fn allowed_distance(chars: usize) -> u8 {
    match chars {
        0..=3 => 0,
        4..=7 => 1,
        _ => 2,
    }
}

fn builder(distance: u8) -> &'static LevenshteinAutomatonBuilder {
    static ONE: OnceLock<LevenshteinAutomatonBuilder> = OnceLock::new();
    static TWO: OnceLock<LevenshteinAutomatonBuilder> = OnceLock::new();
    // Swapped neighbours count as one edit: the most common slip of all.
    if distance <= 1 {
        ONE.get_or_init(|| LevenshteinAutomatonBuilder::new(1, true))
    } else {
        TWO.get_or_init(|| LevenshteinAutomatonBuilder::new(2, true))
    }
}

/// What a candidate word is compared with.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Against {
    /// The whole candidate.
    Whole,
    /// Any beginning of the candidate at least as long as the typed word.
    Beginning,
}

/// Measures how far words are from a typed word.
struct Near {
    dfa: DFA,
    max: u8,
    typed_chars: u32,
    against: Against,
}

impl Near {
    fn new(typed: &str, max: u8, against: Against) -> Near {
        Near {
            dfa: builder(max).build_dfa(typed),
            max,
            typed_chars: typed.chars().count() as u32,
            against,
        }
    }

    /// The distance of a DFA state, if within the limit. States in the
    /// middle of a multi-byte character never are.
    fn within(&self, state: u32) -> Option<u8> {
        match self.dfa.distance(state) {
            Distance::Exact(d) if d <= self.max => Some(d),
            _ => None,
        }
    }

    /// The distance of `word` and the length in bytes of the part of it
    /// that was compared: all of it, or its best beginning.
    fn measure(&self, word: &[u8]) -> Option<(u8, usize)> {
        let mut state = self.dfa.initial_state();
        let mut chars = 0u32;
        let mut best: Option<(u8, usize)> = None;
        for (i, &byte) in word.iter().enumerate() {
            state = self.dfa.transition(state, byte);
            if state == SINK_STATE {
                break;
            }
            if byte & 0xC0 != 0x80 {
                chars += 1;
            }
            if self.against == Against::Beginning && chars >= self.typed_chars {
                if let Some(d) = self.within(state) {
                    // Strictly better only: of equally near beginnings the
                    // shortest is the most general.
                    if best.is_none_or(|(b, _)| d < b) {
                        best = Some((d, i + 1));
                    }
                }
            }
        }
        match self.against {
            Against::Whole if state != SINK_STATE => self.within(state).map(|d| (d, word.len())),
            Against::Whole => None,
            Against::Beginning => best,
        }
    }
}

/// Walks a term dictionary along the words `Near` accepts.
struct NearAutomaton<'a>(&'a Near);

/// (DFA state, characters read, already accepted).
type NearState = (u32, u32, bool);

impl Automaton for NearAutomaton<'_> {
    type State = NearState;

    fn start(&self) -> NearState {
        (self.0.dfa.initial_state(), 0, false)
    }

    fn is_match(&self, state: &NearState) -> bool {
        state.2 || (self.0.against == Against::Whole && self.0.within(state.0).is_some())
    }

    fn can_match(&self, state: &NearState) -> bool {
        state.2 || state.0 != SINK_STATE
    }

    fn will_always_match(&self, state: &NearState) -> bool {
        state.2
    }

    fn accept(&self, state: &NearState, byte: u8) -> NearState {
        let &(dfa_state, chars, accepted) = state;
        if accepted || dfa_state == SINK_STATE {
            return *state;
        }
        let next = self.0.dfa.transition(dfa_state, byte);
        let chars = chars + u32::from(byte & 0xC0 != 0x80);
        let accepted = self.0.against == Against::Beginning
            && chars >= self.0.typed_chars
            && self.0.within(next).is_some();
        (next, chars, accepted)
    }
}

/// An existing word near the typed one.
#[derive(Clone, Debug)]
struct Candidate {
    distance: u8,
    /// Bytes of the word that were compared (see [`Near::measure`]).
    compared: usize,
    /// How often the word occurs: documents plus file names.
    weight: u64,
}

type Candidates = HashMap<Vec<u8>, Candidate>;

fn add_candidate(map: &mut Candidates, word: &[u8], distance: u8, compared: usize, weight: u64) {
    match map.get_mut(word) {
        Some(candidate) => candidate.weight += weight,
        None => {
            map.insert(
                word.to_vec(),
                Candidate {
                    distance,
                    compared,
                    weight,
                },
            );
        }
    }
}

/// The words of file and folder names, folded. Bytes above ASCII count as
/// letters, which is close enough for finding candidates.
fn name_words(key: &[u8]) -> impl Iterator<Item = &[u8]> {
    key.split(|b| !(b.is_ascii_alphanumeric() || *b >= 0x80))
        .filter(|word| !word.is_empty())
}

fn candidates_in_names(table: &FileTable, near: &Near, cancel: &AtomicBool) -> Candidates {
    let len = table.len() as u32;
    let starts: Vec<u32> = (0..len).step_by(NAME_CHUNK).collect();
    starts
        .into_par_iter()
        .map(|start| {
            let mut found = Candidates::new();
            if cancel.load(Ordering::Relaxed) {
                return found;
            }
            for idx in start..(start + NAME_CHUNK as u32).min(len) {
                if !table.is_live(idx) {
                    continue;
                }
                for word in name_words(table.key(idx)) {
                    if let Some((distance, compared)) = near.measure(word) {
                        add_candidate(&mut found, word, distance, compared, 1);
                    }
                }
            }
            found
        })
        .reduce(Candidates::new, |mut a, b| {
            for (word, candidate) in b {
                add_candidate(
                    &mut a,
                    &word,
                    candidate.distance,
                    candidate.compared,
                    candidate.weight,
                );
            }
            a
        })
}

fn candidates_in_content(content: &ContentIndex, near: &Near, found: &mut Candidates) {
    let visited = content.visit_body_terms(&NearAutomaton(near), |term, doc_freq| {
        if let Some((distance, compared)) = near.measure(term) {
            add_candidate(found, term, distance, compared, u64::from(doc_freq));
        }
    });
    if let Err(e) = visited {
        log::debug!("typo tolerance: cannot read the vocabulary: {e}");
    }
}

/// Walks a term dictionary along the words that have `needle` in them,
/// anywhere: the search for a string in a text, a state being how much of
/// the needle has just been read.
struct InsideAutomaton<'a> {
    needle: Vec<u8>,
    /// For every length of the needle that has been read, the length to go
    /// on from when the next byte is not the needle's.
    back: Vec<usize>,
    /// The search is no longer wanted. A word may be anywhere in another,
    /// so there is no part of the dictionary to leave out, and the walk
    /// is through all of it: this is what ends it early.
    cancel: &'a AtomicBool,
}

impl InsideAutomaton<'_> {
    fn new<'a>(needle: &str, cancel: &'a AtomicBool) -> InsideAutomaton<'a> {
        let needle = needle.as_bytes().to_vec();
        let mut back = vec![0; needle.len() + 1];
        let mut k = 0;
        for i in 1..needle.len() {
            while k > 0 && needle[i] != needle[k] {
                k = back[k];
            }
            if needle[i] == needle[k] {
                k += 1;
            }
            back[i + 1] = k;
        }
        InsideAutomaton {
            needle,
            back,
            cancel,
        }
    }
}

impl Automaton for InsideAutomaton<'_> {
    type State = usize;

    fn start(&self) -> usize {
        0
    }

    fn is_match(&self, state: &usize) -> bool {
        *state == self.needle.len()
    }

    fn can_match(&self, _: &usize) -> bool {
        !self.cancel.load(Ordering::Relaxed)
    }

    fn will_always_match(&self, state: &usize) -> bool {
        *state == self.needle.len()
    }

    fn accept(&self, state: &usize, byte: u8) -> usize {
        let mut k = *state;
        if k == self.needle.len() {
            return k;
        }
        while k > 0 && self.needle[k] != byte {
            k = self.back[k];
        }
        if self.needle[k] == byte {
            k += 1;
        }
        k
    }
}

/// The words of document text that have `word` in them, the most common
/// first, and no more than [`MAX_REPLACEMENTS`] of them: they are named,
/// not searched for one by one.
fn words_holding(content: &ContentIndex, word: &str, cancel: &AtomicBool) -> Vec<String> {
    let mut found: HashMap<Vec<u8>, u64> = HashMap::new();
    let inside = InsideAutomaton::new(word, cancel);
    match content.body_terms(&inside) {
        Ok(terms) => {
            for (term, doc_freq) in terms {
                *found.entry(term).or_default() += u64::from(doc_freq);
            }
        }
        Err(e) => log::debug!("words inside words: cannot read the vocabulary: {e}"),
    }
    let mut found: Vec<(String, u64)> = found
        .into_iter()
        .filter_map(|(term, weight)| Some((String::from_utf8(term).ok()?, weight)))
        .collect();
    found.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    found.truncate(MAX_REPLACEMENTS);
    found.into_iter().map(|(term, _)| term).collect()
}

/// What one attempt to put a search right found out that the next attempt
/// would have to find out again: the words that hold a word, which takes
/// going through the whole vocabulary.
#[derive(Default)]
pub struct Seen {
    holding: parking_lot::Mutex<HashMap<String, Vec<String>>>,
}

/// The part of a word that the search is asked for.
struct Replacement {
    distance: u8,
    weight: u64,
    /// Search text: a whole word, or a beginning shared by several words.
    text: String,
    /// The most common whole word behind `text`, for display.
    example: String,
    example_weight: u64,
}

/// Group candidates by the text that would be searched for and keep the
/// nearest ones: the most common, and those not much rarer.
fn pick(candidates: Candidates) -> Vec<Replacement> {
    let mut groups: HashMap<String, Replacement> = HashMap::new();
    for (word, candidate) in candidates {
        let Ok(word) = String::from_utf8(word) else {
            continue;
        };
        let Some(text) = word.get(..candidate.compared) else {
            continue;
        };
        let group = groups
            .entry(text.to_string())
            .or_insert_with(|| Replacement {
                distance: candidate.distance,
                weight: 0,
                text: text.to_string(),
                example: String::new(),
                example_weight: 0,
            });
        group.distance = group.distance.min(candidate.distance);
        group.weight += candidate.weight;
        let better = candidate.weight > group.example_weight
            || (candidate.weight == group.example_weight && word < group.example);
        if group.example.is_empty() || better {
            group.example_weight = candidate.weight;
            group.example = word;
        }
    }
    let mut picked: Vec<Replacement> = groups.into_values().collect();
    let Some(nearest) = picked.iter().map(|r| r.distance).min() else {
        return picked;
    };
    picked.retain(|r| r.distance == nearest);
    picked.sort_by(|a, b| b.weight.cmp(&a.weight).then_with(|| a.text.cmp(&b.text)));
    picked.truncate(MAX_REPLACEMENTS);
    let best = picked.first().map_or(0, |r| r.weight);
    picked.retain(|r| r.weight.saturating_mul(REPLACEMENT_FLOOR) >= best);
    picked
}

/// Where a word is looked for.
#[derive(Copy, Clone)]
struct Sides {
    names: bool,
    content: bool,
}

/// A word inside a search term.
struct Word {
    /// Folded, as the index has it.
    text: String,
    /// Its place in the term.
    start: usize,
    end: usize,
    /// The last word of a term may match by its beginning; the words before
    /// it are matched whole.
    last: bool,
}

fn words_of(term: &str) -> Vec<Word> {
    let mut cursor = TokenCursor::new(term);
    let mut text = String::new();
    let mut words = Vec::new();
    while let Some((start, end)) = cursor.next_into(&mut text) {
        words.push(Word {
            text: text.clone(),
            start,
            end,
            last: false,
        });
    }
    if let Some(last) = words.last_mut() {
        last.last = true;
    }
    words
}

/// Can a near word be guessed for this one? Short words are too ambiguous,
/// numbers are never misspelt into other numbers, ideographs are words of a
/// single character, and a word cut off by the index is not a word.
fn guessable(word: &str) -> bool {
    allowed_distance(word.chars().count()) > 0
        && word.len() < MAX_TOKEN_BYTES
        && !word.chars().any(|c| c.is_numeric() || is_cjk(c))
}

/// The text of a term that may be corrected: not quoted and not excluded.
fn plain_text(atom: &Atom) -> Option<(&str, Scope)> {
    if atom.negated {
        return None;
    }
    match &atom.kind {
        AtomKind::Text {
            text,
            scope,
            quoted: false,
            open_quote: false,
            // A term with a path separator is matched against whole paths.
        } if !text.contains(['/', '\\']) => Some((text, *scope)),
        _ => None,
    }
}

/// A plain term; `is_dir` as in [`Atom`].
fn text_atom(text: String, scope: Scope, is_dir: Option<bool>) -> Atom {
    Atom {
        negated: false,
        kind: AtomKind::Text {
            text,
            scope,
            quoted: false,
            open_quote: false,
        },
        is_dir,
    }
}

/// What words are looked up in.
struct Lookup<'a> {
    options: &'a SearchOptions,
    table: &'a FileTable,
    content: Option<&'a ContentIndex>,
    seen: &'a Seen,
    cancel: &'a AtomicBool,
}

impl Lookup<'_> {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Is correcting words switched off, or pointless, for this search?
    fn disabled(&self, query: &Query) -> bool {
        let options = self.options;
        if options.regex || options.no_fuzzy || options.match_case {
            return true;
        }
        let terms = query
            .atoms()
            .filter(|a| matches!(a.kind, AtomKind::Text { .. }))
            .count();
        terms == 0 || terms > MAX_TERMS
    }

    fn sides(&self, scope: Scope) -> Sides {
        let scope = match (scope, self.options.mode) {
            (Scope::Any, SearchMode::Names) => Scope::Name,
            (Scope::Any, SearchMode::Contents) => Scope::Content,
            (scope, _) => scope,
        };
        Sides {
            names: scope != Scope::Content,
            content: self.content.is_some() && matches!(scope, Scope::Any | Scope::Content),
        }
    }

    /// Must the word be matched as a whole word?
    fn whole(&self, word: &Word) -> bool {
        self.options.whole_word || !word.last
    }

    /// The number of documents with the word, as the search would match it.
    fn in_content(&self, word: &Word, scope: Scope) -> u64 {
        match self.content {
            Some(content) if self.sides(scope).content => {
                content.body_word_frequency(&word.text, !self.whole(word))
            }
            _ => 0,
        }
    }

    /// The number of files and folders named with the word, as the search
    /// would match it.
    fn in_names(&self, word: &Word, scope: Scope) -> u64 {
        if !self.sides(scope).names {
            return 0;
        }
        let options = SearchOptions {
            mode: SearchMode::Names,
            whole_word: self.whole(word),
            ..*self.options
        };
        let query = Query {
            groups: vec![Group {
                alts: vec![text_atom(word.text.clone(), scope, None)],
            }],
            warnings: Vec::new(),
        };
        let expr = EntryExpr::compile(&query, &options, self.table, Side::Names, 0);
        expr.run(self.table, self.cancel).len() as u64
    }

    fn exists(&self, word: &Word, scope: Scope) -> bool {
        self.in_content(word, scope) > 0 || self.in_names(word, scope) > 0
    }

    /// The most common words of document text that hold `word`, which is
    /// no word's beginning: nothing where the search is not one that looks
    /// in the text and takes parts of words, or where the word is too
    /// short to be told from the end of every other word.
    fn holding(&self, word: &Word, scope: Scope) -> Vec<String> {
        match self.content {
            Some(content)
                if self.sides(scope).content
                    && !self.options.whole_word
                    && guessable(&word.text) =>
            {
                if let Some(known) = self.seen.holding.lock().get(&word.text) {
                    return known.clone();
                }
                let holding = words_holding(content, &word.text, self.cancel);
                if !self.cancelled() {
                    let mut seen = self.seen.holding.lock();
                    seen.insert(word.text.clone(), holding.clone());
                }
                holding
            }
            _ => Vec::new(),
        }
    }

    /// Existing words near `word`.
    fn candidates(&self, word: &Word, scope: Scope, against: Against) -> Candidates {
        let max = allowed_distance(word.text.chars().count());
        let near = Near::new(&word.text, max, against);
        let sides = self.sides(scope);
        let mut candidates = if sides.names {
            candidates_in_names(self.table, &near, self.cancel)
        } else {
            Candidates::new()
        };
        if let (true, Some(content)) = (sides.content, self.content) {
            candidates_in_content(content, &near, &mut candidates);
        }
        candidates
    }

    /// A near word that is far more common than `word`: `word` is probably
    /// that word, misspelt.
    fn more_common(&self, word: &Word, scope: Scope) -> Option<Replacement> {
        // The cheap half first: most words are common enough in document
        // text to be beyond doubt, without looking at any file name.
        let in_content = self.in_content(word, scope);
        if in_content > DOUBT_ABOVE {
            return None;
        }
        let own = in_content + self.in_names(word, scope);
        let mut candidates = self.candidates(word, scope, Against::Whole);
        // The word itself is not a correction.
        candidates.retain(|_, candidate| candidate.distance > 0);
        let best = pick(candidates).into_iter().next()?;
        (best.weight >= own.saturating_mul(DOUBT_FACTOR).max(1)).then_some(best)
    }

    /// What to search for instead of a word that matches nothing.
    fn replacements(&self, word: &Word, scope: Scope) -> Vec<Replacement> {
        let mut passes = vec![Against::Whole];
        // A word still being typed: only where words match by their
        // beginning, and not for short words, where almost anything is one
        // edit away.
        if !self.whole(word) && word.text.chars().count() >= 5 {
            passes.push(Against::Beginning);
        }
        for against in passes {
            if self.cancelled() {
                break;
            }
            let picked = pick(self.candidates(word, scope, against));
            if !picked.is_empty() {
                return picked;
            }
        }
        Vec::new()
    }
}

fn note(
    corrections: &mut Vec<Correction>,
    typed: &str,
    used: impl IntoIterator<Item = String>,
    inside: bool,
) {
    let at = match corrections
        .iter()
        .position(|c| c.typed == typed && c.inside == inside)
    {
        Some(at) => at,
        None => {
            corrections.push(Correction {
                typed: typed.to_string(),
                used: Vec::new(),
                inside,
            });
            corrections.len() - 1
        }
    };
    for word in used {
        if !corrections[at].used.contains(&word) {
            corrections[at].used.push(word);
        }
    }
}

/// Rewrite `query` so that words matching nothing are replaced by near
/// words that exist. With `rare_too`, words that match something are
/// replaced as well when a near word is far more common. `None` when there
/// is nothing to correct. `seen` is for the attempts at one search to
/// share.
pub fn correct(
    query: &Query,
    options: &SearchOptions,
    table: &FileTable,
    content: Option<&ContentIndex>,
    rare_too: bool,
    seen: &Seen,
    cancel: &AtomicBool,
) -> Option<(Query, Vec<Correction>)> {
    let lookup = Lookup {
        options,
        table,
        content,
        seen,
        cancel,
    };
    if lookup.disabled(query) {
        return None;
    }
    let mut corrected = query.clone();
    let mut corrections: Vec<Correction> = Vec::new();
    for group in &mut corrected.groups {
        let mut alts = Vec::with_capacity(group.alts.len());
        for atom in group.alts.drain(..) {
            let Some((term, scope)) = plain_text(&atom) else {
                alts.push(atom);
                continue;
            };
            let words = words_of(term);
            // A word that is no word's beginning, but in the middle or at
            // the end of words that are there: those words are meant, and
            // nothing is misspelt. (A term of several words, `report-final`,
            // is words in a row, which a part of a word cannot be.)
            if let ([word], false) = (words.as_slice(), atom.is_dir == Some(true)) {
                if !lookup.cancelled() && !lookup.exists(word, scope) {
                    let holding = lookup.holding(word, scope);
                    if !holding.is_empty() {
                        note(&mut corrections, &word.text, holding, true);
                        alts.push(Atom {
                            negated: false,
                            kind: AtomKind::Glob {
                                pattern: format!("*{}*", &term[word.start..word.end]),
                                scope,
                            },
                            is_dir: atom.is_dir,
                        });
                        continue;
                    }
                }
            }
            // For every word of the term: what to search for instead, or
            // nothing when the word is fine as it is.
            let choices: Vec<Vec<Replacement>> = words
                .iter()
                .map(|word| {
                    if !guessable(&word.text) || lookup.cancelled() {
                        Vec::new()
                    } else if !lookup.exists(word, scope) {
                        lookup.replacements(word, scope)
                    } else if rare_too {
                        lookup.more_common(word, scope).into_iter().collect()
                    } else {
                        Vec::new()
                    }
                })
                .collect();
            let alternatives = choices.iter().map(Vec::len).max().unwrap_or(0);
            if alternatives == 0 {
                alts.push(atom);
                continue;
            }
            // The term with its words replaced: once with every word's best
            // replacement, then with the second best, and so on.
            let mut texts: Vec<String> = Vec::new();
            for rank in 0..alternatives {
                let mut text = String::new();
                let mut copied = 0;
                for (word, picks) in words.iter().zip(&choices) {
                    let Some(pick) = picks.get(rank).or(picks.last()) else {
                        continue;
                    };
                    text.push_str(&term[copied..word.start]);
                    text.push_str(&pick.text);
                    copied = word.end;
                }
                text.push_str(&term[copied..]);
                if !texts.contains(&text) {
                    texts.push(text);
                }
            }
            for (word, picks) in words.iter().zip(choices) {
                if !picks.is_empty() {
                    note(
                        &mut corrections,
                        &word.text,
                        picks.into_iter().map(|pick| pick.example),
                        false,
                    );
                }
            }
            alts.extend(
                texts
                    .into_iter()
                    .map(|text| text_atom(text, scope, atom.is_dir)),
            );
        }
        group.alts = alts;
    }
    if corrections.is_empty() || lookup.cancelled() {
        return None;
    }
    Some((corrected, corrections))
}

/// Words of a query that find something but look misspelt all the same: a
/// near word is far more common. Each comes with that one word.
pub fn doubtful(
    query: &Query,
    options: &SearchOptions,
    table: &FileTable,
    content: Option<&ContentIndex>,
    cancel: &AtomicBool,
) -> Vec<Correction> {
    let seen = Seen::default();
    let lookup = Lookup {
        options,
        table,
        content,
        seen: &seen,
        cancel,
    };
    let mut doubts: Vec<Correction> = Vec::new();
    if lookup.disabled(query) {
        return doubts;
    }
    for atom in query.atoms() {
        let Some((term, scope)) = plain_text(atom) else {
            continue;
        };
        for word in words_of(term) {
            if !guessable(&word.text) || doubts.iter().any(|d| d.typed == word.text) {
                continue;
            }
            if lookup.cancelled() {
                return Vec::new();
            }
            if let Some(best) = lookup.more_common(&word, scope) {
                note(&mut doubts, &word.text, [best.example], false);
            }
        }
    }
    doubts
}

/// The query string with corrected words replaced by the first word found
/// for each. Only plain terms are touched: quoted text, excluded words,
/// wildcards and filters stay as typed.
pub fn rewrite(
    text: &str,
    options: &SearchOptions,
    now: Now,
    corrections: &[Correction],
) -> String {
    let mut rewritten = text.to_string();
    // Back to front, so that the places of earlier terms stay valid.
    for term in plain_terms(text, options, now).into_iter().rev() {
        let typed = &text[term.range.clone()];
        if typed.contains(['/', '\\']) {
            continue;
        }
        let mut replaced = String::new();
        let mut copied = 0;
        for word in words_of(typed) {
            let used = corrections
                .iter()
                .find(|c| c.typed == word.text)
                .and_then(|c| c.used.first());
            if let Some(used) = used {
                replaced.push_str(&typed[copied..word.start]);
                replaced.push_str(used);
                copied = word.end;
            }
        }
        if copied > 0 {
            replaced.push_str(&typed[copied..]);
            rewritten.replace_range(term.range, &replaced);
        }
    }
    rewritten
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measure(typed: &str, word: &str, against: Against) -> Option<(u8, usize)> {
        let max = allowed_distance(typed.chars().count());
        Near::new(typed, max, against).measure(word.as_bytes())
    }

    /// Does the automaton for `needle` take `word`, read byte by byte?
    fn holds(needle: &str, word: &str) -> bool {
        let never = AtomicBool::new(false);
        let inside = InsideAutomaton::new(needle, &never);
        let mut state = inside.start();
        for byte in word.bytes() {
            state = inside.accept(&state, byte);
        }
        inside.is_match(&state)
    }

    #[test]
    fn a_word_is_found_wherever_it_is_in_another() {
        for word in [
            "balance",
            "accountbalance",
            "balances",
            "fetchaccountbalance",
            "unbalanced",
            // After a false start that is the needle's own beginning.
            "babalance",
            "balbalance",
            "balanbalance",
        ] {
            assert!(holds("balance", word), "{word}");
        }
        for word in ["", "balanc", "balan ce", "ecnalab", "bal", "alance"] {
            assert!(!holds("balance", word), "{word}");
        }
        // A needle that repeats itself: where to go on from after a byte
        // that is not the next one.
        assert!(holds("aab", "aaab"));
        assert!(holds("abab", "abaabab"));
        assert!(holds("abcabd", "abcabcabd"));
        assert!(!holds("abab", "abaaba"));
        // Bytes, so letters of several bytes are found like any other.
        assert!(holds("größe", "schuhgrößen"));
        // Once it is found, whatever follows changes nothing.
        let never = AtomicBool::new(false);
        let inside = InsideAutomaton::new("ab", &never);
        let found = inside.accept(&inside.accept(&inside.start(), b'a'), b'b');
        assert!(inside.is_match(&found) && inside.will_always_match(&found));
        assert!(inside.is_match(&inside.accept(&found, b'z')));
        // A search that is no longer wanted is not walked on with.
        assert!(inside.can_match(&inside.start()));
        let cancelled = AtomicBool::new(true);
        let inside = InsideAutomaton::new("ab", &cancelled);
        assert!(!inside.can_match(&inside.start()));
    }

    #[test]
    fn short_words_are_never_guessed() {
        assert_eq!(allowed_distance(3), 0);
        assert_eq!(allowed_distance(4), 1);
        assert_eq!(allowed_distance(7), 1);
        assert_eq!(allowed_distance(8), 2);
        assert!(guessable("budget"));
        assert!(guessable("\u{fc}ber"));
        // Too short, a number, ideographs, cut off by the index.
        assert!(!guessable("the"));
        assert!(!guessable("img2024"));
        assert!(!guessable("\u{6771}\u{4eac}\u{90fd}\u{5e81}"));
        assert!(!guessable(&"a".repeat(MAX_TOKEN_BYTES)));
    }

    #[test]
    fn terms_are_split_into_words() {
        let words = words_of("Report-Fin\u{e1}l.docx");
        let seen: Vec<(&str, usize, usize, bool)> = words
            .iter()
            .map(|w| (w.text.as_str(), w.start, w.end, w.last))
            .collect();
        assert_eq!(
            seen,
            [
                ("report", 0, 6, false),
                ("final", 7, 13, false),
                ("docx", 14, 18, true),
            ]
        );
        assert!(words_of("--").is_empty());
    }

    #[test]
    fn rewriting_touches_plain_terms_only() {
        let now = Now {
            unix_secs: 1_715_774_400,
            offset_secs: 0,
        };
        let corrections = [
            Correction {
                typed: "recieve".into(),
                used: vec!["receive".into(), "relieve".into()],
                inside: false,
            },
            Correction {
                typed: "drfat".into(),
                used: vec!["draft".into()],
                inside: false,
            },
        ];
        let rewrite = |text: &str| rewrite(text, &SearchOptions::default(), now, &corrections);
        assert_eq!(rewrite("recieve"), "receive");
        assert_eq!(
            rewrite(" Recieve  the report-DRFAT.docx "),
            " receive  the report-draft.docx "
        );
        // Quoted, excluded and filter words are left as typed; so are path
        // fragments and wildcards.
        assert_eq!(
            rewrite("\"recieve\" -recieve !drfat ext:drfat dir/drfat drfat* recieve"),
            "\"recieve\" -recieve !drfat ext:drfat dir/drfat drfat* receive"
        );
        assert_eq!(
            rewrite("name:drfat|content:recieve"),
            "name:draft|content:receive"
        );
        // Nothing to do.
        assert_eq!(rewrite("received drafts"), "received drafts");
        let regex = SearchOptions {
            regex: true,
            ..Default::default()
        };
        assert_eq!(
            super::rewrite("recieve", &regex, now, &corrections),
            "recieve"
        );
    }

    #[test]
    fn whole_words_within_the_allowed_edits() {
        // Swapped neighbours, a changed, a missing and an extra letter.
        assert_eq!(measure("recieve", "receive", Against::Whole), Some((1, 7)));
        assert_eq!(measure("budgat", "budget", Against::Whole), Some((1, 6)));
        assert_eq!(measure("buget", "budget", Against::Whole), Some((1, 6)));
        assert_eq!(measure("budgett", "budget", Against::Whole), Some((1, 6)));
        // Too far for a short word, fine for a long one.
        assert_eq!(measure("bugdat", "budget", Against::Whole), None);
        assert_eq!(measure("presntaton", "presentations", Against::Whole), None);
        assert_eq!(
            measure("presentaton", "presentations", Against::Whole),
            Some((2, 13))
        );
        assert_eq!(
            measure("presantaton", "presentation", Against::Whole),
            Some((2, 12))
        );
        // A longer word is not "near" as a whole.
        assert_eq!(measure("recieve", "received", Against::Whole), None);
    }

    #[test]
    fn beginnings_for_words_still_being_typed() {
        // "reciev" is one swap away from the first six letters.
        assert_eq!(
            measure("reciev", "receive", Against::Beginning),
            Some((1, 6))
        );
        assert_eq!(
            measure("reciev", "receiving", Against::Beginning),
            Some((1, 6))
        );
        // Dropping the last typed letter is not a correction: that would
        // match every word with the same first letters.
        assert_eq!(measure("budgx", "budget", Against::Beginning), Some((1, 5)));
        assert_eq!(measure("budgx", "budapest", Against::Beginning), None);
        assert_eq!(measure("budgx", "bud", Against::Beginning), None);
    }

    #[test]
    fn distances_count_characters_not_bytes() {
        assert_eq!(measure("größe", "grösse", Against::Whole), None);
        assert_eq!(measure("grosse", "größe", Against::Whole), None);
        assert_eq!(measure("grüsse", "grüße", Against::Whole), None);
        assert_eq!(measure("münchen", "munchen", Against::Whole), Some((1, 7)));
        // Six characters compared: "münche", seven bytes.
        assert_eq!(
            measure("münchn", "münchen", Against::Beginning),
            Some((1, 7))
        );
    }

    #[test]
    fn name_words_split_on_punctuation() {
        let words: Vec<&[u8]> = name_words(b"annual-report_2024 (final).pdf").collect();
        let words: Vec<&str> = words
            .iter()
            .map(|w| std::str::from_utf8(w).unwrap())
            .collect();
        assert_eq!(words, ["annual", "report", "2024", "final", "pdf"]);
    }

    #[test]
    fn picks_the_nearest_then_the_most_common() {
        let mut candidates = Candidates::new();
        add_candidate(&mut candidates, b"receive", 1, 7, 10);
        add_candidate(&mut candidates, b"receive", 1, 7, 5);
        add_candidate(&mut candidates, b"relieve", 1, 7, 40);
        add_candidate(&mut candidates, b"recipe", 2, 6, 500);
        let picked = pick(candidates);
        let texts: Vec<(&str, u64)> = picked.iter().map(|r| (r.text.as_str(), r.weight)).collect();
        assert_eq!(texts, [("relieve", 40), ("receive", 15)]);
    }

    #[test]
    fn rare_near_words_are_left_out() {
        // "necesara" and "neccesary" are someone's misspellings.
        let mut candidates = Candidates::new();
        add_candidate(&mut candidates, b"necessary", 1, 9, 600);
        add_candidate(&mut candidates, b"necesara", 1, 8, 3);
        add_candidate(&mut candidates, b"neccesary", 1, 9, 149);
        let picked = pick(candidates);
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].text, "necessary");
        // At most three, however close they are.
        let mut candidates = Candidates::new();
        for (word, weight) in [("tool", 9), ("toml", 12), ("tmpl", 8), ("tmux", 7)] {
            add_candidate(&mut candidates, word.as_bytes(), 1, 4, weight);
        }
        let texts: Vec<String> = pick(candidates).into_iter().map(|r| r.text).collect();
        assert_eq!(texts, ["toml", "tool", "tmpl"]);
    }

    #[test]
    fn beginnings_are_grouped_under_one_search_text() {
        let mut candidates = Candidates::new();
        add_candidate(&mut candidates, b"receive", 1, 6, 10);
        add_candidate(&mut candidates, b"received", 1, 6, 30);
        add_candidate(&mut candidates, b"receiver", 1, 6, 2);
        let picked = pick(candidates);
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].text, "receiv");
        assert_eq!(picked[0].example, "received");
        assert_eq!(picked[0].weight, 42);
    }
}
