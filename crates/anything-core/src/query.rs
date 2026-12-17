//! The search query language.
//!
//! ```text
//! budget 2024              both words (`budget AND 2024` says the same)
//! "annual report"          exact phrase
//! invoice | receipt        either (also `invoice OR receipt`)
//! report -draft            exclude (also `!draft`, `NOT draft`)
//! *.pdf  rep?rt*           wildcards (a whole word, or the whole file name)
//! ext:pdf;docx             extension filter
//! type:audio;video         category filter
//! ext:!tmp  type:!folder   all but these; `type:audio ext:!wav`
//! name:foo  path:src  content:foo    restrict where a term matches
//! size:>10mb  size:1kb..1mb  size:empty
//! modified:today  modified:7d  modified:2024-05  modified:>2024-01-01
//! folder:  file:           only folders / only files
//! folder:src  file:a;b     only those of them with such a name
//! in:video                 only what is in a folder with such a name
//! in:/mnt/video            only what is in that folder, or further in
//! in:~/a;~/b;!~/a/tmp      in one of several folders, and not in another
//! regex:^IMG_\d+           regular expression
//! ```
//!
//! `folder:` says what an entry is, and `in:` where it is. `folder:video`
//! lists the folders named so, and `in:video` what those folders hold.
//!
//! `AND`, `OR` and `NOT` are operators in capital letters only; in small
//! letters, and in quotes, they are words like any other.
//!
//! Parsing never fails: anything that is not recognised as syntax is treated
//! as literal text, which is what a search box should do. Problems worth
//! telling the user about (an unknown `type:` value, a malformed size) are
//! collected in [`Query::warnings`].

use crate::filetypes::Category;

/// Which index unqualified terms are matched against.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Hash)]
pub enum SearchMode {
    /// File names and file contents.
    #[default]
    All,
    /// File names (and paths) only.
    Names,
    /// File contents only.
    Contents,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Hash)]
pub struct SearchOptions {
    pub mode: SearchMode,
    /// Match upper/lower case exactly (and accents) in file names.
    pub match_case: bool,
    /// Terms must match whole words.
    pub whole_word: bool,
    /// Treat the whole query as one regular expression.
    pub regex: bool,
    /// Do not replace misspelt words when nothing is found (see
    /// [`crate::fuzzy`]).
    pub no_fuzzy: bool,
    /// Among results that match about as well, list those first that were
    /// opened before (see [`crate::usage`]). Only where results are ordered
    /// by relevance.
    pub favor_used: bool,
}

/// Where a text term is allowed to match.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scope {
    /// File name or content, depending on the search mode.
    Any,
    /// File name only.
    Name,
    /// Anywhere in the full path.
    Path,
    /// File content only.
    Content,
    /// The name of a folder the entry is in: the one that holds it, or one
    /// further up (`in:video`). Never the entry's own name.
    Folder,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Range<T> {
    /// Inclusive lower bound.
    pub min: Option<T>,
    /// Inclusive upper bound.
    pub max: Option<T>,
}

impl<T: PartialOrd + Copy> Range<T> {
    pub fn contains(&self, v: T) -> bool {
        self.min.is_none_or(|m| v >= m) && self.max.is_none_or(|m| v <= m)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum AtomKind {
    Text {
        text: String,
        scope: Scope,
        /// Written in double quotes: match exactly as typed (a phrase).
        quoted: bool,
        /// The closing quote has not been typed yet.
        open_quote: bool,
    },
    /// `*` and `?` wildcards, matched against a whole word or the whole
    /// file name.
    Glob {
        pattern: String,
        scope: Scope,
    },
    Regex {
        pattern: String,
        scope: Scope,
    },
    /// Lower-case extensions without the dot.
    Ext(Vec<String>),
    Type(Vec<Category>),
    /// Size in bytes.
    Size(Range<u64>),
    /// Modification time, nanoseconds since the Unix epoch.
    Modified(Range<i64>),
    IsDir(bool),
    /// Where the entry is: in one of the folders `any` (if there are any)
    /// and in none of the folders `none`. In a folder is what the folder
    /// holds, and what the folders inside it hold; the folder itself is
    /// not.
    ///
    /// The folders are paths as they were typed (see [`crate::matcher`] for
    /// how they are read): `/mnt/video` and `C:\Videos` are those folders,
    /// `~/Music` is in the home folder, and `projects/atlas` or `video/` is
    /// any folder whose path ends that way. A folder that is asked for by
    /// its name alone (`in:video`) is a term of [`Scope::Folder`] instead.
    In {
        any: Vec<String>,
        none: Vec<String>,
    },
    /// A filter that could not be understood: matches nothing.
    Never,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Atom {
    pub negated: bool,
    pub kind: AtomKind,
    /// The entry has to be a folder (`Some(true)`) or a file
    /// (`Some(false)`) for the atom to match it: `folder:src`, `file:src`.
    pub is_dir: Option<bool>,
}

impl Atom {
    /// An atom that matches what `kind` matches.
    pub fn new(kind: AtomKind) -> Atom {
        Atom {
            negated: false,
            kind,
            is_dir: None,
        }
    }
}

/// Alternatives: the group matches if any atom matches.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Group {
    pub alts: Vec<Atom>,
}

/// A parsed query: all groups must match.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Query {
    pub groups: Vec<Group>,
    pub warnings: Vec<String>,
}

impl Query {
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    pub fn atoms(&self) -> impl Iterator<Item = &Atom> {
        self.groups.iter().flat_map(|g| g.alts.iter())
    }

    /// Why the query finds nothing, or not what was most likely meant,
    /// where each part of it makes sense and only the whole does not.
    ///
    /// `folder:video ext:avi` asks for folders that are files with an
    /// extension, and can find nothing. `folder:/mnt/video holiday` asks
    /// for the folders of that path that are named `holiday`, and not for
    /// what is in the folder — which is what `folder:` with a path meant
    /// before there was `in:`. Both are what somebody writes who wants what
    /// is *in* a folder, so that is what the answer is about.
    pub fn contradiction(&self) -> Option<String> {
        let folders = |atom: &Atom| {
            !atom.negated && (atom.is_dir == Some(true) || atom.kind == AtomKind::IsDir(true))
        };
        // What was written after `folder:`, to say it again after `in:`.
        let folder_of = |group: &Group| {
            group.alts.iter().find_map(|atom| match &atom.kind {
                AtomKind::Text { text, .. } | AtomKind::Glob { pattern: text, .. } => {
                    let quote = if text.contains(char::is_whitespace) {
                        "\""
                    } else {
                        ""
                    };
                    Some(format!("in:{quote}{text}{quote}"))
                }
                _ => None,
            })
        };
        let files = |atom: &Atom| {
            !atom.negated
                && (atom.is_dir == Some(false)
                    || match &atom.kind {
                        AtomKind::IsDir(false) | AtomKind::Ext(_) | AtomKind::Size(_) => true,
                        AtomKind::Type(cats) => !cats.contains(&Category::Folder),
                        _ => false,
                    })
        };
        let only_folders = self.groups.iter().find(|g| g.alts.iter().all(folders));
        let only_files = self.groups.iter().any(|g| g.alts.iter().all(files));
        if let (Some(group), true) = (only_folders, only_files) {
            let example = folder_of(group).unwrap_or_else(|| "in:video".to_string());
            return Some(format!(
                "\u{201c}folder:\u{201d} lists folders only, so nothing here can match. \
                 To search inside a folder, write \u{201c}in:\u{201d} instead: {example}"
            ));
        }
        // A path after `folder:`, and something else to look for.
        let at_a_path = |atom: &Atom| {
            folders(atom)
                && match &atom.kind {
                    AtomKind::Text { text, .. } | AtomKind::Glob { pattern: text, .. } => {
                        is_place(text)
                    }
                    _ => false,
                }
        };
        let group = self.groups.iter().find(|g| g.alts.iter().all(at_a_path))?;
        (self.groups.len() > 1).then(|| {
            format!(
                "\u{201c}folder:\u{201d} lists folders, here those of a path. \
                 To search inside a folder, write \u{201c}in:\u{201d} instead: {}",
                folder_of(group).unwrap_or_default()
            )
        })
    }
}

/// The current time, needed to resolve relative dates such as `today`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Now {
    /// Seconds since the Unix epoch (UTC).
    pub unix_secs: i64,
    /// Local time zone offset from UTC, in seconds.
    pub offset_secs: i32,
}

impl Now {
    pub fn system() -> Now {
        let now = chrono::Local::now();
        Now {
            unix_secs: now.timestamp(),
            offset_secs: chrono::Offset::fix(now.offset()).local_minus_utc(),
        }
    }
}

const NS: i64 = 1_000_000_000;
const DAY: i64 = 86_400;

/// Parse a query string.
pub fn parse(input: &str, options: &SearchOptions, now: Now) -> Query {
    let mut query = Query::default();
    let input = input.trim();
    if input.is_empty() {
        return query;
    }
    if options.regex {
        query.groups.push(Group {
            alts: vec![Atom::new(AtomKind::Regex {
                pattern: input.to_string(),
                scope: Scope::Any,
            })],
        });
        return query;
    }
    let mut pending_or = false;
    // The word before, if it came to more than one group.
    let mut several: Option<String> = None;
    // A filter was written apart from its value, and that has been said.
    let mut apart = false;
    let mut words = split_words(input).into_iter().peekable();
    while let Some(word) = words.next() {
        match word {
            Word::Or => {
                pending_or = !query.groups.is_empty();
            }
            Word::Text(raw) => {
                if let Some(Word::Text(next)) = words.peek() {
                    if let Some(together) = written_apart(&raw, next, now) {
                        query.warnings.push(format!(
                            "Nothing comes after \u{201c}{}\u{201d}. A filter and its value \
                             are written without a space between them: {together}",
                            raw.text
                        ));
                        apart = true;
                    }
                }
                let clauses = parse_word(&raw, now, &mut query.warnings);
                if clauses.is_empty() {
                    continue;
                }
                let alternative = std::mem::take(&mut pending_or);
                let before = several.take();
                if !alternative {
                    if clauses.len() > 1 {
                        several = Some(raw.text.clone());
                    }
                    query
                        .groups
                        .extend(clauses.into_iter().map(|alts| Group { alts }));
                } else if before.is_none() && clauses.len() == 1 {
                    let last = query.groups.last_mut().unwrap();
                    last.alts.extend(clauses.into_iter().flatten());
                } else {
                    // Groups all have to match, and an alternative is in
                    // one group: a word that is several groups would have
                    // to be written out once for each of them.
                    let word = before.unwrap_or(raw.text);
                    query.warnings.push(format!(
                        "\u{201c}{word}\u{201d} asks for several things at once, and so \
                         cannot be one of two alternatives (|, OR)."
                    ));
                    query.groups.push(Group {
                        alts: vec![Atom::new(AtomKind::Never)],
                    });
                }
            }
        }
    }
    // One thing at a time: `in: /mnt/video ext:avi` is put right by taking
    // the space out.
    if let Some(contradiction) = query.contradiction().filter(|_| !apart) {
        query.warnings.push(contradiction);
    }
    query
}

/// `type: video`, `in: /mnt/video`: a filter and, after a space, what was
/// meant to be its value. Returns the two as they are written together.
///
/// The words are read as they stand all the same, a filter that asks for
/// nothing and a word to search for: what is pasted into the search box
/// (`Name: Ann`) is not a filter because it looks like one.
fn written_apart(word: &RawWord, next: &RawWord, now: Now) -> Option<String> {
    let known = |word: &RawWord| {
        let (key, value) = key_and_value(word)?;
        let asks_for = parse_filter(&key, &RawWord::default(), now, &mut Vec::new())?;
        Some((key, value, asks_for))
    };
    let mut filter = word.clone();
    if matches!(filter.first_unquoted(), Some('-' | '!')) {
        filter = filter.skip_chars(1);
    }
    let (_, value, asks_for) = known(&filter)?;
    if !value.is_empty() || next.not || known(next).is_some() {
        return None;
    }
    // `folder:` and `file:` say something alone, and what comes after them
    // is a word of its own.
    let quote = if next.had_quotes { "\"" } else { "" };
    asks_for
        .is_empty()
        .then(|| format!("{}{quote}{}{quote}", word.text, next.text))
}

enum Word {
    Text(RawWord),
    Or,
}

/// Groups that all have to match: what one word of a query asks for. One
/// group of one atom for nearly every word.
type Clauses = Vec<Vec<Atom>>;

/// The alternatives one excluded word may come to, at most.
const MAX_NEGATED: usize = 64;

/// One whitespace-delimited word of the query, with quote information kept.
#[derive(Debug, Default, Clone)]
struct RawWord {
    /// The characters of the word, quotes removed.
    text: String,
    /// For each char in `text`: was it inside quotes?
    quoted_mask: Vec<bool>,
    /// The word ended inside an unterminated quote.
    open_quote: bool,
    /// The word contained at least one quote character.
    had_quotes: bool,
    /// Byte offset in the input just past the word.
    end: usize,
    /// `NOT` was written before the word.
    not: bool,
}

impl RawWord {
    fn push(&mut self, c: char, quoted: bool) {
        self.text.push(c);
        self.quoted_mask.push(quoted);
    }

    fn is_empty(&self) -> bool {
        self.text.is_empty() && !self.had_quotes
    }

    /// Split off the first `n` chars.
    fn skip_chars(&self, n: usize) -> RawWord {
        let byte = self
            .text
            .char_indices()
            .nth(n)
            .map_or(self.text.len(), |(i, _)| i);
        RawWord {
            text: self.text[byte..].to_string(),
            quoted_mask: self.quoted_mask[n.min(self.quoted_mask.len())..].to_vec(),
            open_quote: self.open_quote,
            had_quotes: self.had_quotes,
            end: self.end,
            not: self.not,
        }
    }

    fn first_unquoted(&self) -> Option<char> {
        match (self.text.chars().next(), self.quoted_mask.first()) {
            (Some(c), Some(false)) => Some(c),
            _ => None,
        }
    }

    fn fully_quoted(&self) -> bool {
        self.had_quotes && self.quoted_mask.iter().all(|q| *q)
    }

    fn has_unquoted(&self, pred: impl Fn(char) -> bool) -> bool {
        self.text
            .chars()
            .zip(&self.quoted_mask)
            .any(|(c, q)| !*q && pred(c))
    }
}

fn split_words(input: &str) -> Vec<Word> {
    let mut words = Vec::new();
    let mut cur = RawWord::default();
    let mut in_quote = false;
    // `NOT` was written, and the word it excludes is still to come.
    let mut not = false;
    let mut flush = |cur: &mut RawWord, words: &mut Vec<Word>, end: usize| {
        if cur.is_empty() {
            return;
        }
        let mut w = std::mem::take(cur);
        if !w.had_quotes {
            match w.text.as_str() {
                "OR" => return words.push(Word::Or),
                // Words are and-ed as it is.
                "AND" => return,
                "NOT" => return not = !not,
                _ => {}
            }
        }
        w.end = end;
        w.not = std::mem::take(&mut not);
        words.push(Word::Text(w));
    };
    for (at, c) in input.char_indices() {
        if in_quote {
            if c == '"' {
                in_quote = false;
            } else {
                cur.push(c, true);
            }
            continue;
        }
        match c {
            '"' => {
                in_quote = true;
                cur.had_quotes = true;
            }
            '|' => {
                flush(&mut cur, &mut words, at);
                words.push(Word::Or);
            }
            c if c.is_whitespace() => flush(&mut cur, &mut words, at),
            c => cur.push(c, false),
        }
    }
    cur.open_quote = in_quote;
    flush(&mut cur, &mut words, input.len());
    words
}

/// A plain search term in a query string: text that is not quoted, not
/// excluded, and neither a wildcard nor the value of a filter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlainTerm {
    /// Where the term's text is in the query string.
    pub range: std::ops::Range<usize>,
    pub scope: Scope,
}

/// The plain terms of a query string, in the order they were typed. These
/// are the parts of a query that may be rewritten when a word is corrected.
pub fn plain_terms(input: &str, options: &SearchOptions, now: Now) -> Vec<PlainTerm> {
    let mut terms = Vec::new();
    if options.regex {
        return terms;
    }
    let offset = input.len() - input.trim_start().len();
    let mut warnings = Vec::new();
    for word in split_words(input.trim()) {
        let Word::Text(raw) = word else { continue };
        if raw.had_quotes {
            continue;
        }
        for atom in parse_word(&raw, now, &mut warnings).into_iter().flatten() {
            let AtomKind::Text { text, scope, .. } = &atom.kind else {
                continue;
            };
            // Without quotes the term's text is the end of the word as typed.
            let end = offset + raw.end;
            if atom.negated || !input[..end].ends_with(text.as_str()) {
                continue;
            }
            let range = end - text.len()..end;
            // One place in the text is one term, whatever the word came to.
            if terms.iter().all(|term: &PlainTerm| term.range != range) {
                terms.push(PlainTerm {
                    range,
                    scope: *scope,
                });
            }
        }
    }
    terms
}

/// Parse one word into the groups it asks for: none for a word that asks
/// for nothing yet (`ext:`), one for nearly every other.
fn parse_word(word: &RawWord, now: Now, warnings: &mut Vec<String>) -> Clauses {
    let mut negated = word.not;
    let mut word = word.clone();
    if matches!(word.first_unquoted(), Some('-' | '!')) && word.text.chars().count() > 1 {
        negated = !negated;
        word = word.skip_chars(1);
    }
    let clauses = parse_positive(&word, now, warnings);
    if !negated {
        return clauses;
    }
    negate(&clauses).unwrap_or_else(|| {
        warnings.push(format!(
            "\u{201c}{}\u{201d} lists too much to be excluded as a whole.",
            word.text
        ));
        vec![vec![Atom::new(AtomKind::Never)]]
    })
}

/// A word without what excludes it.
fn parse_positive(word: &RawWord, now: Now, warnings: &mut Vec<String>) -> Clauses {
    // key:value — the key must be unquoted and known.
    if let Some((key, value)) = key_and_value(word) {
        if let Some(clauses) = parse_filter(&key, &value, now, warnings) {
            return clauses;
        }
    }
    one(text_atom(word, Scope::Any).map(Atom::new))
}

/// A word taken apart at its first colon outside quotes: what is before it
/// in small letters, and what is after it.
fn key_and_value(word: &RawWord) -> Option<(String, RawWord)> {
    let colon = word
        .text
        .char_indices()
        .zip(&word.quoted_mask)
        .find(|((_, c), q)| *c == ':' && !**q)
        .map(|((i, _), _)| i)?;
    let key = word.text[..colon].to_ascii_lowercase();
    let key_chars = word.text[..colon].chars().count();
    Some((key, word.skip_chars(key_chars + 1)))
}

/// The groups of one atom, if there is one.
fn one(atom: Option<Atom>) -> Clauses {
    atom.into_iter().map(|atom| vec![atom]).collect()
}

/// What matches where `clauses` do not, or `None` if that is more than
/// [`MAX_NEGATED`] groups.
///
/// Not all of the groups match where one of them does not, and a group does
/// not where none of its atoms does. As groups that all have to match, that
/// is one group for every way of taking one atom from each: `-folder:a;b`
/// is two groups (not `a`, not `b`), and the two groups of `folder:a;!b`
/// are excluded by one (not `a`, or `b`).
fn negate(clauses: &Clauses) -> Option<Clauses> {
    if clauses.is_empty() {
        // Nothing was asked for, and nothing is excluded.
        return Some(Vec::new());
    }
    let mut negated: Clauses = vec![Vec::new()];
    for clause in clauses {
        if negated.len() * clause.len() > MAX_NEGATED {
            return None;
        }
        negated = negated
            .iter()
            .flat_map(|so_far| {
                clause.iter().map(move |atom| {
                    let mut group = so_far.clone();
                    group.push(Atom {
                        negated: !atom.negated,
                        ..atom.clone()
                    });
                    group
                })
            })
            .collect();
    }
    Some(negated)
}

fn text_atom(word: &RawWord, scope: Scope) -> Option<AtomKind> {
    if word.text.is_empty() {
        return None;
    }
    if !word.fully_quoted() && word.has_unquoted(|c| c == '*' || c == '?') {
        // A lone "*" matches everything and is therefore no constraint.
        if word.text.chars().all(|c| c == '*') {
            return None;
        }
        return Some(AtomKind::Glob {
            pattern: word.text.clone(),
            scope,
        });
    }
    Some(AtomKind::Text {
        text: word.text.clone(),
        scope,
        quoted: word.had_quotes,
        open_quote: word.open_quote,
    })
}

/// The value of a filter without the `!` before it, and whether there was
/// one: `name:!draft` is what `-name:draft` is. A `!` in quotes is a
/// character like any other, and one with nothing after it says nothing
/// yet.
fn without_not(value: &RawWord) -> (RawWord, bool) {
    if value.first_unquoted() == Some('!') {
        (value.skip_chars(1), value.text.chars().count() > 1)
    } else {
        (value.clone(), false)
    }
}

/// The values of a filter that takes several, `a;b;!c`, each with whether
/// it is one to leave out (`!c`). Separators and `!` in quotes are
/// characters like any other.
fn list_items(value: &RawWord, separators: &[char]) -> Vec<(RawWord, bool)> {
    let mut items = Vec::new();
    let mut flush = |item: &mut RawWord| {
        let (item, excluded) = without_not(&std::mem::take(item));
        if !item.text.is_empty() {
            items.push((item, excluded));
        }
    };
    let mut item = RawWord::default();
    for (c, quoted) in value.text.chars().zip(value.quoted_mask.iter().copied()) {
        if !quoted && separators.contains(&c) {
            flush(&mut item);
        } else {
            item.push(c, quoted);
            item.had_quotes |= quoted;
        }
    }
    item.open_quote = value.open_quote;
    flush(&mut item);
    items
}

/// The atom for a list of things an entry is one of (`ext:`, `type:`): one
/// of `any` that is not among `none`, or, with nothing in `any`, whatever
/// is none of `none`.
fn one_of<T: PartialEq>(
    mut any: Vec<T>,
    none: Vec<T>,
    kind: impl Fn(Vec<T>) -> AtomKind,
) -> Clauses {
    if any.is_empty() {
        return one((!none.is_empty()).then(|| Atom {
            negated: true,
            ..Atom::new(kind(none))
        }));
    }
    any.retain(|wanted| !none.contains(wanted));
    one(Some(Atom::new(kind(any))))
}

/// Is this value of `in:` a path, and so one folder (or the end of the
/// path of some), and not part of a folder's name?
fn is_place(text: &str) -> bool {
    let drive = matches!(text.as_bytes(), [letter, b':'] if letter.is_ascii_alphabetic());
    text.contains(['/', '\\']) || text == "~" || drive
}

/// `folder:` and `file:`: only folders, only files. With names
/// (`folder:src`, `file:a;b`), those of them whose name matches one, and
/// none whose name matches one after a `!`.
///
/// They say what an entry is, never where it is: a path after one of them
/// (`folder:projects/atlas`) is looked for in the entry's own path, as a
/// word with a separator in it is anywhere else. Where to look is said
/// with `in:` (see [`inside`]).
fn entry_kind(value: &RawWord, folders: bool) -> Clauses {
    let (mut names, mut not_names) = (Vec::new(), Vec::new());
    for (item, excluded) in list_items(value, &[';']) {
        if let Some(kind) = text_atom(&item, Scope::Name) {
            let atom = Atom {
                negated: excluded,
                kind,
                is_dir: Some(folders),
            };
            if excluded {
                not_names.push(atom);
            } else {
                names.push(atom);
            }
        }
    }
    if names.is_empty() && not_names.is_empty() {
        return one(Some(Atom::new(AtomKind::IsDir(folders))));
    }
    let mut clauses = Clauses::new();
    if !names.is_empty() {
        clauses.push(names);
    }
    clauses.extend(not_names.into_iter().map(|atom| vec![atom]));
    clauses
}

/// `in:`: where to look. It lets through what is in a folder — what the
/// folder holds, and what the folders in it hold — and not the folder
/// itself.
///
/// The folder is said by its name or by its path. A name (`in:video`) is
/// every folder whose name matches it, as `folder:video` lists them,
/// wherever they are. A path (`in:/mnt/video`, `in:~/Music`,
/// `in:projects/atlas`) is that folder; see [`AtomKind::In`]. Several are
/// separated by `;`, and one after a `!` is left out.
fn inside(value: &RawWord) -> Clauses {
    let (mut any, mut none) = (Vec::new(), Vec::new());
    let (mut names, mut not_names) = (Vec::new(), Vec::new());
    for (item, excluded) in list_items(value, &[';']) {
        if is_place(&item.text) {
            if excluded {
                none.push(item.text);
            } else {
                any.push(item.text);
            }
        } else if let Some(kind) = text_atom(&item, Scope::Folder) {
            let atom = Atom {
                negated: excluded,
                ..Atom::new(kind)
            };
            if excluded {
                not_names.push(atom);
            } else {
                names.push(atom);
            }
        }
    }
    let mut clauses = Clauses::new();
    let mut wanted = Vec::new();
    if !any.is_empty() {
        // Paths alone are one atom, so that they can be an alternative
        // and be excluded like any other filter.
        let none = if names.is_empty() {
            std::mem::take(&mut none)
        } else {
            Vec::new()
        };
        wanted.push(Atom::new(AtomKind::In { any, none }));
    }
    wanted.append(&mut names);
    if !wanted.is_empty() {
        clauses.push(wanted);
    }
    if !none.is_empty() {
        let any = Vec::new();
        clauses.push(vec![Atom::new(AtomKind::In { any, none })]);
    }
    clauses.extend(not_names.into_iter().map(|atom| vec![atom]));
    clauses
}

/// A search as it was written before `in:` said where to look: `folder:`
/// with a path after it (`folder:/mnt/video`, `folder:~/a;!~/a/tmp`) meant
/// what is in that folder, which is `in:` with the same path now. Returns
/// the search as it is written today, or `None` if it is that already.
///
/// For searches that were kept by an earlier version (filters, saved and
/// recent searches). Only a `folder:` whose every value is a path is
/// rewritten; with a name among them it said two things at once, and is
/// left as it is.
pub fn folder_paths_to_in(input: &str) -> Option<String> {
    // The words, as `split_words` takes the text apart.
    let mut spans = Vec::new();
    let (mut start, mut in_quote) = (None, false);
    for (at, c) in input.char_indices() {
        let ends = !in_quote && (c == '|' || c.is_whitespace());
        if c == '"' {
            in_quote = !in_quote;
        }
        match (start, ends) {
            (Some(from), true) => {
                spans.push(from..at);
                start = None;
            }
            (None, false) => start = Some(at),
            _ => {}
        }
    }
    spans.extend(start.map(|from| from..input.len()));

    let mut rewritten = input.to_string();
    // Back to front, so that the places of earlier words stay valid.
    for span in spans.into_iter().rev() {
        let word = &input[span.clone()];
        let excluded = usize::from(word.starts_with(['-', '!']));
        let body = &word[excluded..];
        let Some(key) = ["folder:", "folders:", "dir:"].into_iter().find(|key| {
            body.get(..key.len())
                .is_some_and(|written| written.eq_ignore_ascii_case(key))
        }) else {
            continue;
        };
        let [Word::Text(value)] = &split_words(&body[key.len()..])[..] else {
            continue;
        };
        let items = list_items(value, &[';']);
        if !items.is_empty() && items.iter().all(|(item, _)| is_place(&item.text)) {
            let at = span.start + excluded;
            rewritten.replace_range(at..at + key.len(), "in:");
        }
    }
    (rewritten != input).then_some(rewritten)
}

/// Returns `None` when `key` is not a filter keyword (the word is then plain
/// text, e.g. `C:\dir` or `http://x`).
fn parse_filter(
    key: &str,
    value: &RawWord,
    now: Now,
    warnings: &mut Vec<String>,
) -> Option<Clauses> {
    let never = || one(Some(Atom::new(AtomKind::Never)));
    // A term that is matched in one place only.
    let scoped = |scope: Scope| {
        let (value, negated) = without_not(value);
        one(text_atom(&value, scope).map(|kind| Atom {
            negated,
            ..Atom::new(kind)
        }))
    };
    Some(match key {
        "ext" | "extension" => {
            let (mut any, mut none) = (Vec::new(), Vec::new());
            for (item, excluded) in list_items(value, &[',', ';']) {
                let ext = item
                    .text
                    .trim()
                    .trim_start_matches("*.")
                    .trim_start_matches('.')
                    .to_lowercase();
                if ext.is_empty() {
                    continue;
                }
                let list = if excluded { &mut none } else { &mut any };
                if !list.contains(&ext) {
                    list.push(ext);
                }
            }
            // Nothing in either: still typing "ext:", no constraint yet.
            one_of(any, none, AtomKind::Ext)
        }
        "type" | "kind" => {
            let (mut any, mut none) = (Vec::new(), Vec::new());
            for (item, excluded) in list_items(value, &[',', ';']) {
                let part = item.text.trim();
                match Category::parse(part) {
                    Some(cats) if excluded => none.extend(cats),
                    Some(cats) => any.extend(cats),
                    None => {
                        warnings.push(format!(
                            "Unknown type \u{201c}{part}\u{201d}. Try: doc, pdf, sheet, slides, text, code, image, audio, video, archive, exe, ebook, folder."
                        ));
                        return Some(never());
                    }
                }
            }
            one_of(any, none, |mut cats| {
                cats.sort_by_key(|c| *c as u8);
                cats.dedup();
                AtomKind::Type(cats)
            })
        }
        "name" => scoped(Scope::Name),
        "path" => scoped(Scope::Path),
        "in" => inside(value),
        "content" | "contents" | "text" => scoped(Scope::Content),
        "regex" | "re" => {
            // As it is written: a `!` is the expression's.
            let pattern = value.text.clone();
            one((!pattern.is_empty()).then(|| {
                Atom::new(AtomKind::Regex {
                    pattern,
                    scope: Scope::Any,
                })
            }))
        }
        "folder" | "folders" | "dir" => entry_kind(value, true),
        "file" | "files" => entry_kind(value, false),
        "size" => {
            let (value, negated) = without_not(value);
            let v = value.text.as_str();
            if v.is_empty() {
                return Some(Vec::new());
            }
            match parse_size_filter(v) {
                Some(range) => one(Some(Atom {
                    negated,
                    ..Atom::new(AtomKind::Size(range))
                })),
                None => {
                    warnings.push(format!(
                        "Cannot understand size \u{201c}{v}\u{201d}. Examples: size:>10mb, size:1kb..1mb, size:empty."
                    ));
                    never()
                }
            }
        }
        "modified" | "dm" | "date" | "datemodified" => {
            let (value, negated) = without_not(value);
            let v = value.text.as_str();
            if v.is_empty() {
                return Some(Vec::new());
            }
            match parse_date_filter(v, now) {
                Some(range) => one(Some(Atom {
                    negated,
                    ..Atom::new(AtomKind::Modified(range))
                })),
                None => {
                    warnings.push(format!(
                        "Cannot understand date \u{201c}{v}\u{201d}. Examples: modified:today, modified:7d, modified:2024-05, modified:>2024-01-01."
                    ));
                    never()
                }
            }
        }
        _ => return None,
    })
}

// ------------------------------------------------------------------- sizes

fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim().to_ascii_lowercase();
    let split = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let value: f64 = num.parse().ok()?;
    let mult: u64 = match unit.trim() {
        "" | "b" | "byte" | "bytes" => 1,
        "k" | "kb" | "kib" => 1 << 10,
        "m" | "mb" | "mib" => 1 << 20,
        "g" | "gb" | "gib" => 1 << 30,
        "t" | "tb" | "tib" => 1 << 40,
        _ => return None,
    };
    Some((value * mult as f64).round() as u64)
}

fn parse_size_filter(v: &str) -> Option<Range<u64>> {
    let v = v.trim();
    let range = |min, max| Some(Range { min, max });
    match v.to_ascii_lowercase().as_str() {
        "empty" => return range(Some(0), Some(0)),
        "tiny" => return range(None, Some(10 << 10)),
        "small" => return range(Some((10 << 10) + 1), Some(100 << 10)),
        "medium" => return range(Some((100 << 10) + 1), Some(1 << 20)),
        "large" => return range(Some((1 << 20) + 1), Some(16 << 20)),
        "huge" => return range(Some((16 << 20) + 1), Some(128 << 20)),
        "gigantic" => return range(Some((128 << 20) + 1), None),
        _ => {}
    }
    if let Some((a, b)) = v.split_once("..") {
        let min = if a.is_empty() {
            None
        } else {
            Some(parse_size(a)?)
        };
        let max = if b.is_empty() {
            None
        } else {
            Some(parse_size(b)?)
        };
        return range(min, max);
    }
    if let Some(rest) = v.strip_prefix(">=") {
        return range(Some(parse_size(rest)?), None);
    }
    if let Some(rest) = v.strip_prefix("<=") {
        return range(None, Some(parse_size(rest)?));
    }
    if let Some(rest) = v.strip_prefix('>') {
        return range(Some(parse_size(rest)?.saturating_add(1)), None);
    }
    if let Some(rest) = v.strip_prefix('<') {
        let n = parse_size(rest)?;
        if n == 0 {
            return None;
        }
        return range(None, Some(n - 1));
    }
    let exact = parse_size(v.strip_prefix('=').unwrap_or(v))?;
    range(Some(exact), Some(exact))
}

// ------------------------------------------------------------------- dates

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's
/// `days_from_civil`).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Inverse of [`days_from_civil`].
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (y, m, d)
}

fn days_in_month(y: i64, m: u32) -> u32 {
    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    (days_from_civil(ny, nm, 1) - days_from_civil(y, m, 1)) as u32
}

/// A calendar period expressed as local days: `[start, end)`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Period {
    start_day: i64,
    end_day: i64,
}

/// Parse an absolute date: `2024`, `2024-05`, `2024-05-17` (also with `/` or
/// `.` separators).
fn parse_absolute(s: &str) -> Option<Period> {
    let parts: Vec<&str> = s.split(['-', '/', '.']).collect();
    if parts.is_empty() || parts.len() > 3 || parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    if !parts.iter().all(|p| p.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let y: i64 = parts[0].parse().ok()?;
    if parts[0].len() != 4 || !(1601..=9999).contains(&y) {
        return None;
    }
    match parts.len() {
        1 => Some(Period {
            start_day: days_from_civil(y, 1, 1),
            end_day: days_from_civil(y + 1, 1, 1),
        }),
        2 => {
            let m: u32 = parts[1].parse().ok()?;
            if !(1..=12).contains(&m) {
                return None;
            }
            let start = days_from_civil(y, m, 1);
            Some(Period {
                start_day: start,
                end_day: start + days_in_month(y, m) as i64,
            })
        }
        _ => {
            let m: u32 = parts[1].parse().ok()?;
            let d: u32 = parts[2].parse().ok()?;
            if !(1..=12).contains(&m) || d == 0 || d > days_in_month(y, m) {
                return None;
            }
            let start = days_from_civil(y, m, d);
            Some(Period {
                start_day: start,
                end_day: start + 1,
            })
        }
    }
}

fn parse_named_period(s: &str, today: i64) -> Option<Period> {
    let (y, m, _) = civil_from_days(today);
    // ISO weeks start on Monday; 1970-01-01 was a Thursday.
    let weekday = (today + 3).rem_euclid(7); // 0 = Monday
    let week_start = today - weekday;
    let month_start = days_from_civil(y, m, 1);
    let (py, pm) = if m == 1 { (y - 1, 12) } else { (y, m - 1) };
    let p = |start_day, end_day| Some(Period { start_day, end_day });
    match s {
        "today" => p(today, today + 1),
        "yesterday" => p(today - 1, today),
        "week" | "thisweek" => p(week_start, week_start + 7),
        "lastweek" => p(week_start - 7, week_start),
        "month" | "thismonth" => p(month_start, month_start + days_in_month(y, m) as i64),
        "lastmonth" => p(days_from_civil(py, pm, 1), month_start),
        "year" | "thisyear" => p(days_from_civil(y, 1, 1), days_from_civil(y + 1, 1, 1)),
        "lastyear" => p(days_from_civil(y - 1, 1, 1), days_from_civil(y, 1, 1)),
        _ => None,
    }
}

/// `7d`, `2w`, `3m`, `1y`, `12h`, `30min`: a duration counted back from now.
fn parse_relative_secs(s: &str) -> Option<i64> {
    let split = s.find(|c: char| !c.is_ascii_digit())?;
    let (num, unit) = s.split_at(split);
    let n: i64 = num.parse().ok()?;
    let unit_secs = match unit {
        "min" | "mins" | "minute" | "minutes" => 60,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3600,
        "d" | "day" | "days" => DAY,
        "w" | "wk" | "week" | "weeks" => 7 * DAY,
        "m" | "mo" | "month" | "months" => 30 * DAY,
        "y" | "yr" | "year" | "years" => 365 * DAY,
        _ => return None,
    };
    n.checked_mul(unit_secs)
}

fn parse_date_filter(v: &str, now: Now) -> Option<Range<i64>> {
    let v = v.trim().to_ascii_lowercase();
    let offset = now.offset_secs as i64;
    let today = (now.unix_secs + offset).div_euclid(DAY);
    // Local day number -> UTC nanoseconds of local midnight.
    let day_ns = |day: i64| (day * DAY - offset).saturating_mul(NS);
    let period = |s: &str| parse_named_period(s, today).or_else(|| parse_absolute(s));
    let range = |min, max| Some(Range { min, max });

    if let Some((a, b)) = v.split_once("..") {
        let min = if a.is_empty() {
            None
        } else {
            Some(day_ns(period(a)?.start_day))
        };
        let max = if b.is_empty() {
            None
        } else {
            Some(day_ns(period(b)?.end_day).saturating_sub(1))
        };
        return range(min, max);
    }
    for (prefix, inclusive) in [(">=", true), ("<=", true), (">", false), ("<", false)] {
        if let Some(rest) = v.strip_prefix(prefix) {
            let newer = prefix.starts_with('>');
            if let Some(secs) = parse_relative_secs(rest) {
                // "<7d": modified less than 7 days ago; ">7d": longer ago.
                let cut = (now.unix_secs - secs).saturating_mul(NS);
                return if newer {
                    range(None, Some(cut))
                } else {
                    range(Some(cut), None)
                };
            }
            let p = period(rest)?;
            return match (newer, inclusive) {
                (true, true) => range(Some(day_ns(p.start_day)), None),
                (true, false) => range(Some(day_ns(p.end_day)), None),
                (false, true) => range(None, Some(day_ns(p.end_day).saturating_sub(1))),
                (false, false) => range(None, Some(day_ns(p.start_day).saturating_sub(1))),
            };
        }
    }
    if let Some(secs) = parse_relative_secs(&v) {
        return range(Some((now.unix_secs - secs).saturating_mul(NS)), None);
    }
    let p = period(v.strip_prefix('=').unwrap_or(&v))?;
    range(
        Some(day_ns(p.start_day)),
        Some(day_ns(p.end_day).saturating_sub(1)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2024-05-15 12:00:00 UTC, a Wednesday.
    const NOW: Now = Now {
        unix_secs: 1_715_774_400,
        offset_secs: 0,
    };

    fn p(s: &str) -> Query {
        parse(s, &SearchOptions::default(), NOW)
    }

    fn text(t: &str) -> AtomKind {
        AtomKind::Text {
            text: t.into(),
            scope: Scope::Any,
            quoted: false,
            open_quote: false,
        }
    }

    fn kinds(q: &Query) -> Vec<Vec<(bool, AtomKind)>> {
        q.groups
            .iter()
            .map(|g| g.alts.iter().map(|a| (a.negated, a.kind.clone())).collect())
            .collect()
    }

    #[test]
    fn empty() {
        assert!(p("").is_empty());
        assert!(p("   ").is_empty());
        assert!(p("*").is_empty());
    }

    #[test]
    fn words_are_anded() {
        let q = p("budget  2024");
        assert_eq!(
            kinds(&q),
            [[(false, text("budget"))], [(false, text("2024"))]]
        );
    }

    #[test]
    fn quotes_make_phrases() {
        let q = p(r#""annual report" x"#);
        assert_eq!(
            kinds(&q)[0],
            [(
                false,
                AtomKind::Text {
                    text: "annual report".into(),
                    scope: Scope::Any,
                    quoted: true,
                    open_quote: false
                }
            )]
        );
        // An unterminated quote is still usable while typing.
        let q = p(r#""annual rep"#);
        assert_eq!(
            kinds(&q)[0],
            [(
                false,
                AtomKind::Text {
                    text: "annual rep".into(),
                    scope: Scope::Any,
                    quoted: true,
                    open_quote: true
                }
            )]
        );
    }

    #[test]
    fn or_and_not() {
        let q = p("invoice | receipt -draft !old a OR b");
        assert_eq!(
            kinds(&q),
            [
                vec![(false, text("invoice")), (false, text("receipt"))],
                vec![(true, text("draft"))],
                vec![(true, text("old"))],
                vec![(false, text("a")), (false, text("b"))],
            ]
        );
        // Leading/trailing/double operators are harmless.
        assert_eq!(
            kinds(&p("| a || b |")),
            [vec![(false, text("a")), (false, text("b"))]]
        );
        // A lone dash is literal text.
        assert_eq!(kinds(&p("-")), [[(false, text("-"))]]);
        // "or" in lower case is a word, not an operator.
        assert_eq!(p("a or b").groups.len(), 3);
    }

    #[test]
    fn filters() {
        let q = p("ext:PDF,.docx type:image name:foo path:src content:bar -ext:tmp");
        assert_eq!(
            kinds(&q),
            [
                vec![(false, AtomKind::Ext(vec!["pdf".into(), "docx".into()]))],
                vec![(false, AtomKind::Type(vec![Category::Image]))],
                vec![(
                    false,
                    AtomKind::Text {
                        text: "foo".into(),
                        scope: Scope::Name,
                        quoted: false,
                        open_quote: false
                    }
                )],
                vec![(
                    false,
                    AtomKind::Text {
                        text: "src".into(),
                        scope: Scope::Path,
                        quoted: false,
                        open_quote: false
                    }
                )],
                vec![(
                    false,
                    AtomKind::Text {
                        text: "bar".into(),
                        scope: Scope::Content,
                        quoted: false,
                        open_quote: false
                    }
                )],
                vec![(true, AtomKind::Ext(vec!["tmp".into()]))],
            ]
        );
    }

    #[test]
    fn scoped_phrases_and_incomplete_filters() {
        let q = p(r#"content:"exact phrase" ext: type:"#);
        assert_eq!(q.groups.len(), 1);
        assert_eq!(
            kinds(&q)[0],
            [(
                false,
                AtomKind::Text {
                    text: "exact phrase".into(),
                    scope: Scope::Content,
                    quoted: true,
                    open_quote: false
                }
            )]
        );
    }

    #[test]
    fn unknown_keys_are_text() {
        assert_eq!(kinds(&p(r"C:\Users")), [[(false, text(r"C:\Users"))]]);
        assert_eq!(kinds(&p("http://x.y")), [[(false, text("http://x.y"))]]);
        assert_eq!(kinds(&p("12:30")), [[(false, text("12:30"))]]);
        // A quoted colon never starts a filter.
        let q = p(r#""ext:pdf""#);
        assert!(
            matches!(&q.groups[0].alts[0].kind, AtomKind::Text { text, .. } if text == "ext:pdf")
        );
    }

    #[test]
    fn globs() {
        assert_eq!(
            kinds(&p("*.pdf rep?rt")),
            [
                vec![(
                    false,
                    AtomKind::Glob {
                        pattern: "*.pdf".into(),
                        scope: Scope::Any
                    }
                )],
                vec![(
                    false,
                    AtomKind::Glob {
                        pattern: "rep?rt".into(),
                        scope: Scope::Any
                    }
                )],
            ]
        );
        // Quoted wildcards are literal.
        assert!(matches!(
            &p(r#""what?""#).groups[0].alts[0].kind,
            AtomKind::Text { .. }
        ));
    }

    fn name(t: &str) -> AtomKind {
        AtomKind::Text {
            text: t.into(),
            scope: Scope::Name,
            quoted: false,
            open_quote: false,
        }
    }

    /// The atom of `folder:t` (or `file:t`).
    fn named(t: &str, is_dir: bool) -> Atom {
        Atom {
            negated: false,
            kind: name(t),
            is_dir: Some(is_dir),
        }
    }

    fn not(atom: Atom) -> Atom {
        Atom {
            negated: !atom.negated,
            ..atom
        }
    }

    fn places(any: &[&str], none: &[&str]) -> Atom {
        let list = |places: &[&str]| places.iter().map(|place| place.to_string()).collect();
        Atom::new(AtomKind::In {
            any: list(any),
            none: list(none),
        })
    }

    fn groups(q: &Query) -> Vec<Vec<Atom>> {
        q.groups.iter().map(|group| group.alts.clone()).collect()
    }

    #[test]
    fn folder_and_file() {
        assert_eq!(kinds(&p("folder:")), [[(false, AtomKind::IsDir(true))]]);
        assert_eq!(kinds(&p("file:")), [[(false, AtomKind::IsDir(false))]]);
        // With a name: one atom, which only a folder (a file) can match.
        assert_eq!(groups(&p("folder:src")), [[named("src", true)]]);
        assert_eq!(groups(&p("dir:src")), [[named("src", true)]]);
        assert_eq!(groups(&p("file:src")), [[named("src", false)]]);
        let q = p("folder:pro*");
        assert_eq!(q.groups[0].alts[0].is_dir, Some(true));
        assert!(matches!(&q.groups[0].alts[0].kind, AtomKind::Glob { .. }));
        // Several names: any of them.
        assert_eq!(
            groups(&p("folder:src;lib")),
            [[named("src", true), named("lib", true)]]
        );
        assert_eq!(
            groups(&p("file:a;b")),
            [[named("a", false), named("b", false)]]
        );
        // A comma belongs to a name.
        assert_eq!(groups(&p("folder:a,b")), [[named("a,b", true)]]);
        // Excluded: not a folder of that name, which is one atom too.
        assert_eq!(groups(&p("-folder:src")), [[not(named("src", true))]]);
        assert_eq!(groups(&p("folder:!src")), [[not(named("src", true))]]);
        assert_eq!(
            groups(&p("-folder:")),
            [[not(Atom::new(AtomKind::IsDir(true)))]]
        );
        // A name and a name to leave out are two things to ask for.
        assert_eq!(
            groups(&p("folder:src;!lib")),
            [vec![named("src", true)], vec![not(named("lib", true))]]
        );
        // Still being typed.
        for typing in ["folder:;", "folder:!", "folder:*", "folder:;;!"] {
            assert_eq!(
                kinds(&p(typing)),
                [[(false, AtomKind::IsDir(true))]],
                "{typing}"
            );
        }
        // As an alternative.
        assert_eq!(
            groups(&p("budget | folder:src")),
            [[Atom::new(text("budget")), named("src", true)]]
        );
        assert!(p("budget | folder:src").warnings.is_empty());
        // A path is no other thing than a name: it is the folder's own
        // that is looked at, and never what is in the folder.
        for place in ["/mnt/video", "~/Music", "projects/atlas", r"C:\Videos"] {
            let q = p(&format!("folder:{place}"));
            assert_eq!(groups(&q), [[named(place, true)]], "{place}");
            assert_eq!(q.warnings, Vec::<String>::new(), "{place}");
        }
        assert_eq!(
            groups(&p("folder:/mnt/video;music")),
            [[named("/mnt/video", true), named("music", true)]]
        );
        assert_eq!(groups(&p("file:src/main")), [[named("src/main", false)]]);
    }

    /// The atom of `in:t`, where `t` is a name.
    fn in_named(t: &str) -> Atom {
        Atom::new(AtomKind::Text {
            text: t.into(),
            scope: Scope::Folder,
            quoted: false,
            open_quote: false,
        })
    }

    #[test]
    fn in_with_a_path_is_where_to_look() {
        assert_eq!(
            groups(&p("in:/mnt/video ext:avi")),
            [
                vec![places(&["/mnt/video"], &[])],
                vec![Atom::new(AtomKind::Ext(vec!["avi".into()]))],
            ]
        );
        assert!(p("in:/mnt/video ext:avi").warnings.is_empty());
        // The paths of other systems, of the home folder, and ends of paths.
        for place in [
            r"C:\Videos",
            "C:",
            "~",
            "~/Music",
            "video/",
            "projects/atlas",
            "/",
        ] {
            assert_eq!(
                groups(&p(&format!("in:{place}"))),
                [[places(&[place], &[])]],
                "{place}"
            );
        }
        // Several folders, and folders to leave out, are one atom.
        assert_eq!(
            groups(&p("in:/mnt/video;~/Music")),
            [[places(&["/mnt/video", "~/Music"], &[])]]
        );
        assert_eq!(
            groups(&p("in:/mnt/video;!/mnt/video/tmp;/mnt/music")),
            [[places(&["/mnt/video", "/mnt/music"], &["/mnt/video/tmp"])]]
        );
        assert_eq!(
            groups(&p("in:!/mnt/tmp;!/mnt/old")),
            [[places(&[], &["/mnt/tmp", "/mnt/old"])]]
        );
        // And so can be excluded, or be an alternative, like any filter.
        assert_eq!(
            groups(&p("-in:/mnt/video")),
            [[not(places(&["/mnt/video"], &[]))]]
        );
        assert_eq!(
            groups(&p("in:/mnt/video | in:/mnt/music | budget")),
            [[
                places(&["/mnt/video"], &[]),
                places(&["/mnt/music"], &[]),
                Atom::new(text("budget")),
            ]]
        );
        // In quotes a path may have spaces, and separators of lists.
        assert_eq!(
            groups(&p(r#"in:"/mnt/my videos;old";/mnt/music"#)),
            [[places(&["/mnt/my videos;old", "/mnt/music"], &[])]]
        );
    }

    #[test]
    fn in_with_a_name_is_every_folder_named_so() {
        // One atom, which is no word of the name of what is found.
        assert_eq!(groups(&p("in:video")), [[in_named("video")]]);
        assert_eq!(
            groups(&p("in:video ext:avi")),
            [
                vec![in_named("video")],
                vec![Atom::new(AtomKind::Ext(vec!["avi".into()]))],
            ]
        );
        assert!(p("in:video ext:avi").warnings.is_empty());
        let q = p("in:vid*");
        assert_eq!(
            q.groups[0].alts[0].kind,
            AtomKind::Glob {
                pattern: "vid*".into(),
                scope: Scope::Folder
            }
        );
        let q = p(r#"in:"my films""#);
        assert_eq!(
            q.groups[0].alts[0].kind,
            AtomKind::Text {
                text: "my films".into(),
                scope: Scope::Folder,
                quoted: true,
                open_quote: false
            }
        );
        // Several names: in any of them. One left out: in none such.
        assert_eq!(
            groups(&p("in:video;music")),
            [[in_named("video"), in_named("music")]]
        );
        assert_eq!(
            groups(&p("in:video;!tmp")),
            [vec![in_named("video")], vec![not(in_named("tmp"))]]
        );
        assert_eq!(groups(&p("in:!tmp")), [[not(in_named("tmp"))]]);
        assert_eq!(groups(&p("-in:tmp")), [[not(in_named("tmp"))]]);
        assert_eq!(
            groups(&p("budget | in:video")),
            [[Atom::new(text("budget")), in_named("video")]]
        );
        // A path next to a name: in the one, or in a folder named the other.
        assert_eq!(
            groups(&p("in:/mnt/video;music;!/mnt/video/tmp")),
            [
                vec![places(&["/mnt/video"], &[]), in_named("music")],
                vec![places(&[], &["/mnt/video/tmp"])],
            ]
        );
        // Still being typed: nothing is asked for yet.
        for typing in ["in:", "in:;", "in:!", "in:*"] {
            assert!(p(typing).is_empty(), "{typing}");
            assert!(p(typing).warnings.is_empty(), "{typing}");
        }
        // It is not what `path:` is any more, which looks at the entry's
        // own path.
        assert_ne!(p("in:video"), p("path:video"));
    }

    #[test]
    fn searches_of_before_are_written_as_they_are_now() {
        for (before, now) in [
            ("folder:/mnt/video ext:avi", "in:/mnt/video ext:avi"),
            (
                "holiday folder:~/Music;~/Videos;!~/Videos/tmp",
                "holiday in:~/Music;~/Videos;!~/Videos/tmp",
            ),
            ("-folder:/mnt/video", "-in:/mnt/video"),
            ("folder:!/mnt/video", "in:!/mnt/video"),
            (
                "NOT Folder:video/ | dir:projects/atlas",
                "NOT in:video/ | in:projects/atlas",
            ),
            (
                r"folders:C:\Videos;D: type:video",
                r"in:C:\Videos;D: type:video",
            ),
            (
                r#"a folder:"/mnt/my films" "folder:/x" b"#,
                r#"a in:"/mnt/my films" "folder:/x" b"#,
            ),
            ("ext:avi|folder:/mnt/video", "ext:avi|in:/mnt/video"),
            (
                "caf\u{e9} folder:/caf\u{e9}/\u{fc}",
                "caf\u{e9} in:/caf\u{e9}/\u{fc}",
            ),
        ] {
            assert_eq!(folder_paths_to_in(before).as_deref(), Some(now), "{before}");
            // Once is enough.
            assert_eq!(folder_paths_to_in(now), None, "{now}");
        }
        // What it means now is what it meant then.
        assert_eq!(
            groups(&p(&folder_paths_to_in("folder:/a;!/a/b x").unwrap())),
            [vec![places(&["/a"], &["/a/b"])], vec![Atom::new(text("x"))]]
        );
        // Nothing to do: folders by their name, a name among the paths,
        // nothing after it, and what is no filter at all.
        for as_it_is in [
            "",
            "budget 2024",
            "folder:",
            "folder:src",
            "folder:src;lib ext:rs",
            "folder:/mnt/video;music",
            "file:src/main",
            "path:/mnt/video",
            "myfolder:/mnt/video",
            r#""folder:/mnt/video""#,
            "folder: /mnt/video",
        ] {
            assert_eq!(folder_paths_to_in(as_it_is), None, "{as_it_is}");
        }
    }

    #[test]
    fn several_values_and_values_left_out() {
        let ext = |exts: &[&str]| AtomKind::Ext(exts.iter().map(|e| e.to_string()).collect());
        assert_eq!(
            kinds(&p("type:audio;video")),
            [[(
                false,
                AtomKind::Type(vec![Category::Audio, Category::Video])
            )]]
        );
        assert_eq!(
            kinds(&p("type:audio ext:!wav")),
            [
                vec![(false, AtomKind::Type(vec![Category::Audio]))],
                vec![(true, ext(&["wav"]))],
            ]
        );
        assert_eq!(kinds(&p("ext:!wav;!avi")), [[(true, ext(&["wav", "avi"]))]]);
        assert_eq!(
            kinds(&p("ext:!.WAV,!*.avi")),
            [[(true, ext(&["wav", "avi"]))]]
        );
        // Excluded twice is asked for.
        assert_eq!(kinds(&p("-ext:!wav")), [[(false, ext(&["wav"]))]]);
        assert_eq!(kinds(&p("NOT -ext:wav")), [[(false, ext(&["wav"]))]]);
        // Among those asked for, the ones left out are left out.
        assert_eq!(kinds(&p("ext:mp3;wav;!wav")), [[(false, ext(&["mp3"]))]]);
        assert_eq!(kinds(&p("ext:mp3;!wav")), [[(false, ext(&["mp3"]))]]);
        assert_eq!(kinds(&p("ext:wav;!wav")), [[(false, ext(&[]))]]);
        assert_eq!(
            kinds(&p("type:!audio;!video")),
            [[(true, AtomKind::Type(vec![Category::Audio, Category::Video]))]]
        );
        assert_eq!(
            kinds(&p("type:doc;!pdf")),
            [[(
                false,
                AtomKind::Type(vec![
                    Category::Document,
                    Category::Spreadsheet,
                    Category::Presentation,
                    Category::Ebook,
                ])
            )]]
        );
        let q = p("type:!spaceship");
        assert_eq!(kinds(&q), [[(false, AtomKind::Never)]]);
        assert!(q.warnings[0].contains("\u{201c}spaceship\u{201d}"), "{q:?}");
        // One atom each, so alternatives like any other.
        assert_eq!(
            kinds(&p("budget | ext:!wav | type:!audio")),
            [[
                (false, text("budget")),
                (true, ext(&["wav"])),
                (true, AtomKind::Type(vec![Category::Audio])),
            ]]
        );
        // Still being typed: nothing is asked for yet.
        for typing in [
            "ext:!",
            "ext:;",
            "type:!",
            "type:audio;",
            "-ext:",
            "NOT ext:!",
        ] {
            let q = p(&format!("budget {typing}"));
            let rest = if typing == "type:audio;" { 2 } else { 1 };
            assert_eq!(q.groups.len(), rest, "{typing}");
            assert!(q.warnings.is_empty(), "{typing}");
        }
    }

    #[test]
    fn a_value_after_an_exclamation_mark_is_excluded() {
        assert_eq!(kinds(&p("name:!draft")), [[(true, name("draft"))]]);
        assert_eq!(kinds(&p("name:!draft")), kinds(&p("-name:draft")));
        assert_eq!(
            kinds(&p("path:!node_modules")),
            kinds(&p("-path:node_modules"))
        );
        assert_eq!(kinds(&p("content:!secret")), kinds(&p("-content:secret")));
        assert_eq!(kinds(&p("size:!empty")), kinds(&p("-size:empty")));
        assert_eq!(kinds(&p("modified:!today")), kinds(&p("-modified:today")));
        assert_eq!(kinds(&p("-name:!draft")), [[(false, name("draft"))]]);
        // In quotes it is a character, and so it is in an expression.
        assert!(matches!(
            &p(r#"name:"!draft""#).groups[0].alts[0],
            Atom { negated: false, kind: AtomKind::Text { text, .. }, .. } if text == "!draft"
        ));
        assert!(matches!(
            &p("regex:!x").groups[0].alts[0],
            Atom { negated: false, kind: AtomKind::Regex { pattern, .. }, .. } if pattern == "!x"
        ));
        // Alone it says nothing yet.
        for typing in ["name:!", "size:!", "modified:!"] {
            let q = p(typing);
            assert!(q.is_empty() && q.warnings.is_empty(), "{typing}");
        }
    }

    #[test]
    fn and_or_not_in_capitals() {
        assert_eq!(
            kinds(&p("budget AND 2024")),
            [[(false, text("budget"))], [(false, text("2024"))]]
        );
        assert_eq!(
            kinds(&p("report NOT draft")),
            [[(false, text("report"))], [(true, text("draft"))]]
        );
        assert_eq!(kinds(&p("report NOT draft")), kinds(&p("report -draft")));
        assert_eq!(
            kinds(&p("type:audio AND NOT ext:wav")),
            kinds(&p("type:audio ext:!wav"))
        );
        assert_eq!(
            kinds(&p("budget OR NOT draft")),
            [[(false, text("budget")), (true, text("draft"))]]
        );
        // Twice is not at all.
        assert_eq!(kinds(&p("NOT NOT draft")), [[(false, text("draft"))]]);
        assert_eq!(kinds(&p("NOT -draft")), [[(false, text("draft"))]]);
        // With nothing after them they are harmless, as `|` is.
        assert_eq!(kinds(&p("AND budget AND")), [[(false, text("budget"))]]);
        assert_eq!(kinds(&p("budget NOT")), [[(false, text("budget"))]]);
        assert!(p("AND").is_empty() && p("NOT").is_empty());
        // In small letters, and in quotes, they are words.
        assert_eq!(p("this and that").groups.len(), 3);
        assert_eq!(kinds(&p("not draft"))[0], [(false, text("not"))]);
        let q = p(r#"do "NOT" enter"#);
        assert_eq!(q.groups.len(), 3);
        assert!(q.atoms().all(|atom| !atom.negated));
    }

    #[test]
    fn excluding_what_asks_for_several_things() {
        // Neither of the names.
        assert_eq!(
            groups(&p("-folder:src;lib")),
            [vec![not(named("src", true))], vec![not(named("lib", true))]]
        );
        // Not (src and not lib): not src, or lib after all.
        assert_eq!(
            groups(&p("NOT folder:src;!lib")),
            [[not(named("src", true)), named("lib", true)]]
        );
        // Such a word is no alternative, and says so.
        for (query, word) in [
            ("budget | folder:src;!lib", "folder:src;!lib"),
            ("folder:src;!lib | budget", "folder:src;!lib"),
            ("budget | -folder:src;lib", "folder:src;lib"),
        ] {
            let q = p(query);
            assert_eq!(q.warnings.len(), 1, "{query}");
            assert!(q.warnings[0].contains(word), "{query}: {:?}", q.warnings);
            assert!(
                q.groups
                    .iter()
                    .any(|g| g.alts == [Atom::new(AtomKind::Never)]),
                "{query}"
            );
        }
        // What follows such a word is not its alternative, but the next is
        // one again.
        let q = p("folder:src;!lib budget | plan");
        assert!(q.warnings.is_empty());
        assert_eq!(q.groups.len(), 3);
        assert_eq!(q.groups[2].alts.len(), 2);
        // More names than can be excluded together.
        let many: Vec<String> = (0..=MAX_NEGATED).map(|i| format!("n{i}")).collect();
        let q = p(&format!("-folder:{}", many.join(";")));
        assert_eq!(kinds(&q), [[(false, AtomKind::Never)]]);
        assert_eq!(q.warnings.len(), 1);
        assert_eq!(
            p(&format!("-folder:{}", many[1..].join(";"))).groups.len(),
            MAX_NEGATED
        );
    }

    #[test]
    fn a_filter_written_apart_from_its_value_is_explained() {
        for (query, together) in [
            ("type: audio;video", "type:audio;video"),
            ("budget ext: pdf plan", "ext:pdf"),
            ("-ext: tmp", "-ext:tmp"),
            ("Size: >10mb", "Size:>10mb"),
            ("content: invoice", "content:invoice"),
            (r#"content: "net revenue""#, r#"content:"net revenue""#),
            ("in: /mnt/video ext:avi", "in:/mnt/video"),
            (r"in: C:\Videos", r"in:C:\Videos"),
            ("budget in: video", "in:video"),
        ] {
            let q = p(query);
            assert_eq!(q.warnings.len(), 1, "{query}: {:?}", q.warnings);
            assert!(
                q.warnings[0].ends_with(&format!("between them: {together}")),
                "{query}: {:?}",
                q.warnings
            );
        }
        // What is searched for is what it would be without the remark.
        assert_eq!(kinds(&p("type: video")), [[(false, text("video"))]]);
        // Nothing to remark on: still being typed, a value that is there,
        // another filter or an operator next, and `folder:` or `file:`
        // before a word, which say something alone.
        for query in [
            "type:",
            "budget ext:",
            "ext: ",
            "type:video budget",
            "ext: type:video",
            "ext: | budget",
            "ext: NOT budget",
            "folder: budget",
            "folder: /mnt/video",
            "file: /mnt/video",
            "file: budget",
            r#""type:" video"#,
            "http: video",
            "12: video",
        ] {
            assert_eq!(p(query).warnings, Vec::<String>::new(), "{query}");
        }
    }

    #[test]
    fn folders_that_would_have_to_be_files_are_explained() {
        for query in [
            "folder:video ext:avi",
            "ext:avi folder:video",
            "folder: size:>1mb",
            "folder:a;b type:video",
            "folder: file:",
            "folder:src file:main",
        ] {
            let q = p(query);
            assert_eq!(q.warnings.len(), 1, "{query}");
            assert!(q.warnings[0].contains("nothing here can match"), "{query}");
            assert_eq!(q.contradiction().as_ref(), q.warnings.first(), "{query}");
        }
        // What to write instead is said with what was written.
        for (query, instead) in [
            ("folder:video ext:avi", "instead: in:video"),
            ("folder:/mnt/video ext:avi", "instead: in:/mnt/video"),
            (r#"folder:"my films" ext:avi"#, r#"instead: in:"my films""#),
            ("folder:vid* ext:avi", "instead: in:vid*"),
            ("folder: ext:avi", "instead: in:video"),
            ("folder: /mnt/video ext:avi", "instead: in:video"),
        ] {
            let q = p(query);
            assert_eq!(q.warnings.len(), 1, "{query}");
            assert!(
                q.warnings[0].ends_with(instead),
                "{query}: {:?}",
                q.warnings
            );
        }
        // A path after `folder:` next to something else to look for is what
        // was written for "in that folder" once.
        for (query, instead) in [
            ("folder:/mnt/video holiday", "instead: in:/mnt/video"),
            ("holiday folder:~/Videos", "instead: in:~/Videos"),
            ("folder:video/ modified:today", "instead: in:video/"),
        ] {
            let q = p(query);
            assert_eq!(q.warnings.len(), 1, "{query}");
            assert!(q.warnings[0].contains("those of a path"), "{query}");
            assert!(
                q.warnings[0].ends_with(instead),
                "{query}: {:?}",
                q.warnings
            );
        }
        for query in [
            "folder:",
            "folder:video budget",
            "folder:/mnt/video",
            "folder:/mnt/video | holiday",
            "in:/mnt/video ext:avi",
            "in:video/ ext:avi",
            "in:video ext:avi",
            "in:video folder:",
            "folder:video | ext:avi",
            "folder:video -ext:avi",
            "folder:video ext:!avi",
            "folder:video type:folder",
            "folder:video modified:today",
            "-folder:video ext:avi",
            "type:video ext:avi",
        ] {
            assert_eq!(p(query).warnings, Vec::<String>::new(), "{query}");
        }
    }

    #[test]
    fn regex_mode_takes_everything() {
        let opts = SearchOptions {
            regex: true,
            ..Default::default()
        };
        let q = parse(r"^IMG_\d+ | x", &opts, NOW);
        assert_eq!(
            kinds(&q),
            [[(
                false,
                AtomKind::Regex {
                    pattern: r"^IMG_\d+ | x".into(),
                    scope: Scope::Any
                }
            )]]
        );
        let q = p(r"regex:^a.*z$");
        assert!(
            matches!(&q.groups[0].alts[0].kind, AtomKind::Regex { pattern, .. } if pattern == "^a.*z$")
        );
    }

    #[test]
    fn sizes() {
        let r = |s: &str| parse_size_filter(s).unwrap();
        assert_eq!(
            r(">10mb"),
            Range {
                min: Some((10 << 20) + 1),
                max: None
            }
        );
        assert_eq!(
            r(">=1k"),
            Range {
                min: Some(1024),
                max: None
            }
        );
        assert_eq!(
            r("<1kb"),
            Range {
                min: None,
                max: Some(1023)
            }
        );
        assert_eq!(
            r("1kb..1mb"),
            Range {
                min: Some(1024),
                max: Some(1 << 20)
            }
        );
        assert_eq!(
            r("..5"),
            Range {
                min: None,
                max: Some(5)
            }
        );
        assert_eq!(
            r("empty"),
            Range {
                min: Some(0),
                max: Some(0)
            }
        );
        assert_eq!(
            r("1.5gb"),
            Range {
                min: Some(1610612736),
                max: Some(1610612736)
            }
        );
        assert!(parse_size_filter("big").is_none());
        assert!(parse_size_filter(">x").is_none());
        let q = p("size:wat");
        assert_eq!(kinds(&q), [[(false, AtomKind::Never)]]);
        assert_eq!(q.warnings.len(), 1);
    }

    #[test]
    fn civil_dates_round_trip() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2024, 5, 15), 19_858);
        for day in [-800_000, -1, 0, 1, 19_858, 11_016, 2_932_896] {
            let (y, m, d) = civil_from_days(day);
            assert_eq!(days_from_civil(y, m, d), day);
        }
        assert_eq!(civil_from_days(19_858), (2024, 5, 15));
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2023, 2), 28);
        assert_eq!(days_in_month(2024, 12), 31);
    }

    fn ns(y: i64, m: u32, d: u32) -> i64 {
        days_from_civil(y, m, d) * DAY * NS
    }

    #[test]
    fn dates() {
        let r = |s: &str| parse_date_filter(s, NOW).unwrap();
        assert_eq!(
            r("today"),
            Range {
                min: Some(ns(2024, 5, 15)),
                max: Some(ns(2024, 5, 16) - 1)
            }
        );
        assert_eq!(
            r("yesterday"),
            Range {
                min: Some(ns(2024, 5, 14)),
                max: Some(ns(2024, 5, 15) - 1)
            }
        );
        // Week containing Wed 15 May 2024 starts Monday 13 May.
        assert_eq!(
            r("thisweek"),
            Range {
                min: Some(ns(2024, 5, 13)),
                max: Some(ns(2024, 5, 20) - 1)
            }
        );
        assert_eq!(
            r("lastmonth"),
            Range {
                min: Some(ns(2024, 4, 1)),
                max: Some(ns(2024, 5, 1) - 1)
            }
        );
        assert_eq!(
            r("2023"),
            Range {
                min: Some(ns(2023, 1, 1)),
                max: Some(ns(2024, 1, 1) - 1)
            }
        );
        assert_eq!(
            r("2024-02"),
            Range {
                min: Some(ns(2024, 2, 1)),
                max: Some(ns(2024, 3, 1) - 1)
            }
        );
        assert_eq!(
            r("2024/02/29"),
            Range {
                min: Some(ns(2024, 2, 29)),
                max: Some(ns(2024, 3, 1) - 1)
            }
        );
        assert_eq!(
            r(">2024-01-01"),
            Range {
                min: Some(ns(2024, 1, 2)),
                max: None
            }
        );
        assert_eq!(
            r(">=2024-01-01"),
            Range {
                min: Some(ns(2024, 1, 1)),
                max: None
            }
        );
        assert_eq!(
            r("<2023"),
            Range {
                min: None,
                max: Some(ns(2023, 1, 1) - 1)
            }
        );
        assert_eq!(
            r("2022..2023"),
            Range {
                min: Some(ns(2022, 1, 1)),
                max: Some(ns(2024, 1, 1) - 1)
            }
        );
        assert_eq!(
            r("7d"),
            Range {
                min: Some((NOW.unix_secs - 7 * DAY) * NS),
                max: None
            }
        );
        assert_eq!(
            r("<12h"),
            Range {
                min: Some((NOW.unix_secs - 12 * 3600) * NS),
                max: None
            }
        );
        assert_eq!(
            r(">1y"),
            Range {
                min: None,
                max: Some((NOW.unix_secs - 365 * DAY) * NS)
            }
        );
        assert!(parse_date_filter("2023-02-30", NOW).is_none());
        assert!(parse_date_filter("someday", NOW).is_none());
        assert!(parse_date_filter("24-01-01", NOW).is_none());
    }

    #[test]
    fn dates_before_nanosecond_range_do_not_wrap() {
        // Accepted calendar dates can predate i64 nanoseconds. Turning an
        // exclusive end into an inclusive bound must preserve saturation,
        // rather than panic in debug builds or wrap to i64::MAX in release.
        for value in ["1601", "1601-01-01", "<1601", "<=1601", "..1601"] {
            let range = parse_date_filter(value, NOW).unwrap();
            assert_eq!(range.max, Some(i64::MIN), "{value}");
            assert!(!range.contains(NOW.unix_secs * NS), "{value}");
        }
    }

    #[test]
    fn dates_respect_time_zone() {
        // 2024-05-15 23:30 UTC is already the 16th at UTC+2.
        let now = Now {
            unix_secs: days_from_civil(2024, 5, 15) * DAY + 23 * 3600 + 1800,
            offset_secs: 2 * 3600,
        };
        let r = parse_date_filter("today", now).unwrap();
        let local_midnight_utc = (days_from_civil(2024, 5, 16) * DAY - 2 * 3600) * NS;
        assert_eq!(r.min, Some(local_midnight_utc));
        assert_eq!(r.max, Some(local_midnight_utc + DAY * NS - 1));
    }

    #[test]
    fn plain_terms_are_located_in_the_query_text() {
        let found = |input: &str| -> Vec<(String, Scope)> {
            plain_terms(input, &SearchOptions::default(), NOW)
                .into_iter()
                .map(|term| (input[term.range].to_string(), term.scope))
                .collect()
        };
        let any = |t: &str| (t.to_string(), Scope::Any);
        assert_eq!(
            found("  budget  report-2024 "),
            [any("budget"), any("report-2024")]
        );
        // Quoted, excluded, wildcard and filter words are not plain terms.
        assert_eq!(
            found(r#""annual report" tax -draft !old *.pdf ext:pdf size:>1mb x"#),
            [any("tax"), any("x")]
        );
        assert_eq!(found(r#"ann"ual" re"port"#), []);
        // Alternatives, with either spelling of "or".
        assert_eq!(
            found("invoice|receipt OR bill"),
            [any("invoice"), any("receipt"), any("bill")]
        );
        // Terms restricted to one place keep their restriction.
        assert_eq!(
            found("name:budget content:plan folder:src file: in:video"),
            [
                ("budget".to_string(), Scope::Name),
                ("plan".to_string(), Scope::Content),
                ("src".to_string(), Scope::Name),
                ("video".to_string(), Scope::Folder),
            ]
        );
        // Excluded in any way, a word is not a plain term; nor is a place.
        assert_eq!(
            found("tax NOT draft name:!old AND plan in:/mnt/video -in:tmp NOT"),
            [any("tax"), any("plan")]
        );
        assert_eq!(found("-folder:src NOT -bill"), [any("bill")]);
        // Of a list, the last name is where the word ends; and one place in
        // the text is one term, however often the word says it.
        assert_eq!(found("file:main;lib"), [("lib".to_string(), Scope::Name)]);
        assert_eq!(
            found("-folder:a;b;!src"),
            [("src".to_string(), Scope::Name)]
        );
        // Not a filter: the whole word is text.
        assert_eq!(
            found("C:\\dir caf\u{e9}:x"),
            [any("C:\\dir"), any("caf\u{e9}:x")]
        );
        // A regular expression has no terms.
        let regex = SearchOptions {
            regex: true,
            ..Default::default()
        };
        assert!(plain_terms("budget report", &regex, NOW).is_empty());
    }

    #[test]
    fn type_filter_reports_unknown_values() {
        let q = p("type:spaceship");
        assert_eq!(kinds(&q), [[(false, AtomKind::Never)]]);
        assert!(q.warnings[0].contains("spaceship"));
        let q = p("type:pdf,image");
        assert_eq!(
            kinds(&q),
            [[(false, AtomKind::Type(vec![Category::Pdf, Category::Image]))]]
        );
    }
}
