//! The content index: the full text of every indexed document, stored in a
//! [tantivy](https://docs.rs/tantivy) index.
//!
//! Each document has four fields:
//!
//! | field  | purpose                                                        |
//! |--------|----------------------------------------------------------------|
//! | `id`   | the file table's stable entry id (fast field + exact term)     |
//! | `name` | tokens of the file name                                        |
//! | `path` | tokens of the parent directory path                            |
//! | `body` | tokens of the extracted text; the text itself is stored (LZ4)  |
//!
//! Searching "as you type" means the last word of a query is usually
//! incomplete, so words match by *prefix* (`repo` finds `report`) unless the
//! query asks for whole words.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::RwLock;
use rayon::prelude::*;
use tantivy::collector::{Collector, SegmentCollector};
use tantivy::columnar::Column;
use tantivy::directory::MmapDirectory;
use tantivy::query::{
    AllQuery, AutomatonWeight, BooleanQuery, BoostQuery, EnableScoring, Occur, PhrasePrefixQuery,
    PhraseQuery, Query as TantivyQuery, RegexQuery, TermQuery, Weight,
};
use tantivy::schema::{
    Field, IndexRecordOption, Schema, TextFieldIndexing, TextOptions, Value, FAST, INDEXED,
};
use tantivy::{
    DocId, DocSet, Index, IndexReader, IndexWriter, ReloadPolicy, Score, SegmentOrdinal,
    SegmentReader, TantivyDocument, TantivyError, Term, TERMINATED,
};
use tantivy_fst::Automaton;

use crate::indexdir::{Faults, PatientDirectory};
use crate::matcher::atom_is_content_evaluable;
use crate::query::{AtomKind, Query, Scope, SearchMode, SearchOptions};
use crate::textmatch::{PhrasePattern, TextMatcher, TextPattern, TokenGlob};
use crate::tokenizer::{AnythingTokenizer, TOKENIZER_NAME};

/// Bumped whenever the schema or the tokenizer changes incompatibly; an
/// index written by a different version is discarded and rebuilt.
const FORMAT_VERSION: &str = "1";
const VERSION_FILE: &str = "anything-format";

/// Upper bound on the number of words a trailing prefix in a phrase expands
/// to (`"annual rep` → `annual report`, `annual reply`, …).
const MAX_PHRASE_EXPANSIONS: u32 = 4096;

/// Documents verified per work unit when a search has to read stored text.
const VERIFY_CHUNK: usize = 128;

#[derive(Debug)]
pub enum ContentError {
    /// The search was cancelled.
    Cancelled,
    /// Another process is writing to the index.
    Locked,
    Io(io::Error),
    Index(String),
}

impl fmt::Display for ContentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ContentError::Cancelled => write!(f, "cancelled"),
            ContentError::Locked => write!(
                f,
                "the index is being updated by another running instance of Anything"
            ),
            ContentError::Io(e) => write!(f, "I/O error: {e}"),
            ContentError::Index(m) => write!(f, "index error: {m}"),
        }
    }
}

impl std::error::Error for ContentError {}

impl From<io::Error> for ContentError {
    fn from(e: io::Error) -> Self {
        ContentError::Io(e)
    }
}

impl From<TantivyError> for ContentError {
    fn from(e: TantivyError) -> Self {
        match e {
            TantivyError::LockFailure(..) => ContentError::Locked,
            TantivyError::IoError(e) => ContentError::Io(io::Error::new(e.kind(), e.to_string())),
            other => ContentError::Index(other.to_string()),
        }
    }
}

pub type Result<T> = std::result::Result<T, ContentError>;

// ---------------------------------------------------------------------------
// Query plan
// ---------------------------------------------------------------------------

/// Which fields an alternative may match in.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FieldSet {
    /// Document text only.
    Body,
    /// Document text, file name or folder path.
    All,
}

#[derive(Copy, Clone, Debug)]
pub struct ContentAlt {
    /// Index into [`ContentPlan::matcher`].
    pub pattern: u32,
    pub fields: FieldSet,
}

/// The content-related part of a query.
#[derive(Clone, Debug, Default)]
pub struct ContentPlan {
    /// All positive patterns; also used for highlighting.
    pub matcher: TextMatcher,
    /// Conjunction of disjunctions over `matcher` patterns.
    pub groups: Vec<Vec<ContentAlt>>,
    /// Documents containing any of these are excluded.
    pub excluded: TextMatcher,
    /// The index alone cannot decide matches (case-sensitive or regex
    /// search): candidates are checked against their stored text.
    pub verify: bool,
    /// The query cannot match any document (e.g. an invalid regex).
    pub impossible: bool,
    pub warnings: Vec<String>,
}

impl ContentPlan {
    pub fn compile(query: &Query, options: &SearchOptions) -> ContentPlan {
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
        let mut warnings = Vec::new();
        let mut compile_atom = |kind: &AtomKind| -> Option<(TextPattern, FieldSet)> {
            let (pattern, scope) = match kind {
                AtomKind::Text {
                    text,
                    scope,
                    quoted,
                    open_quote,
                } => {
                    let prefix = !options.whole_word && (!*quoted || *open_quote);
                    let pattern = PhrasePattern::new(text, prefix, options.match_case)?;
                    (TextPattern::Phrase(pattern), *scope)
                }
                AtomKind::Glob { pattern, scope } => (
                    TextPattern::Glob(TokenGlob::new(pattern, options.match_case)?),
                    *scope,
                ),
                AtomKind::Regex { pattern, scope } => {
                    let regex = regex::RegexBuilder::new(pattern)
                        .case_insensitive(!options.match_case)
                        .multi_line(true)
                        .size_limit(8 << 20)
                        .build();
                    match regex {
                        Ok(regex) => (TextPattern::Regex(regex), *scope),
                        Err(e) => {
                            let message = e.to_string();
                            let reason = message.lines().last().unwrap_or("").trim();
                            warnings.push(format!("Invalid regular expression: {reason}"));
                            return None;
                        }
                    }
                }
                _ => return None,
            };
            let fields = match resolve(scope) {
                Scope::Any => FieldSet::All,
                Scope::Content => FieldSet::Body,
                Scope::Name | Scope::Path | Scope::Folder => return None,
            };
            Some((pattern, fields))
        };

        let mut patterns = Vec::new();
        let mut groups = Vec::new();
        let mut excluded = Vec::new();
        let mut impossible = false;
        for group in &query.groups {
            if let [atom] = group.alts.as_slice() {
                if atom.negated {
                    if let Some((pattern, _)) = compile_atom(&atom.kind) {
                        excluded.push(pattern);
                    }
                    continue;
                }
            }
            let enforced = group
                .alts
                .iter()
                .any(|a| !a.negated && atom_is_content_evaluable(a, default_scope));
            if !enforced {
                continue;
            }
            let mut alts = Vec::new();
            for atom in group.alts.iter().filter(|a| !a.negated) {
                if let Some((pattern, fields)) = compile_atom(&atom.kind) {
                    alts.push(ContentAlt {
                        pattern: patterns.len() as u32,
                        fields,
                    });
                    patterns.push(pattern);
                }
            }
            if alts.is_empty() {
                impossible = true;
            } else {
                groups.push(alts);
            }
        }
        let verify = patterns
            .iter()
            .chain(&excluded)
            .any(TextPattern::needs_text);
        if verify || groups.len() < 2 {
            // Verification reads the document text, and a single term has to
            // be found in the text anyway: no name/path alternatives.
            for alt in groups.iter_mut().flatten() {
                alt.fields = FieldSet::Body;
            }
        }
        ContentPlan {
            matcher: TextMatcher::new(patterns),
            groups,
            excluded: TextMatcher::new(excluded),
            verify,
            impossible,
            warnings,
        }
    }

    /// Does the plan select documents by content?
    pub fn has_positive(&self) -> bool {
        !self.groups.is_empty() && !self.impossible
    }

    /// Exact evaluation against a document's text.
    pub fn text_matches(&self, text: &str) -> bool {
        if !self.excluded.is_empty() {
            let any = |seen: &[bool]| seen.iter().any(|&s| s);
            if any(&self.excluded.presence(text, any)) {
                return false;
            }
        }
        let satisfied = |seen: &[bool]| {
            self.groups
                .iter()
                .all(|g| g.iter().any(|a| seen[a.pattern as usize]))
        };
        satisfied(&self.matcher.presence(text, satisfied))
    }
}

// ---------------------------------------------------------------------------
// Prefix query
// ---------------------------------------------------------------------------

/// Matches every term starting with `prefix`.
#[derive(Clone, Debug)]
struct PrefixAutomaton {
    prefix: Vec<u8>,
}

const DEAD: usize = usize::MAX;

impl Automaton for PrefixAutomaton {
    /// Number of prefix bytes matched so far, or [`DEAD`].
    type State = usize;

    fn start(&self) -> usize {
        0
    }

    fn is_match(&self, state: &usize) -> bool {
        *state != DEAD && *state >= self.prefix.len()
    }

    fn can_match(&self, state: &usize) -> bool {
        *state != DEAD
    }

    fn will_always_match(&self, state: &usize) -> bool {
        self.is_match(state)
    }

    fn accept(&self, state: &usize, byte: u8) -> usize {
        if *state == DEAD {
            DEAD
        } else if *state >= self.prefix.len() {
            *state
        } else if self.prefix[*state] == byte {
            *state + 1
        } else {
            DEAD
        }
    }
}

#[derive(Clone, Debug)]
struct PrefixQuery {
    field: Field,
    prefix: Vec<u8>,
}

impl TantivyQuery for PrefixQuery {
    fn weight(&self, _scoring: EnableScoring<'_>) -> tantivy::Result<Box<dyn Weight>> {
        Ok(Box::new(AutomatonWeight::new(
            self.field,
            PrefixAutomaton {
                prefix: self.prefix.clone(),
            },
        )))
    }
}

// ---------------------------------------------------------------------------
// Collector
// ---------------------------------------------------------------------------

#[derive(Copy, Clone)]
struct RawHit {
    doc: DocId,
    score: Score,
    id: u64,
}

/// Collects every matching document with its entry id and score.
struct IdCollector<'a> {
    cancel: &'a AtomicBool,
}

struct IdSegmentCollector {
    ord: SegmentOrdinal,
    ids: Column<u64>,
    hits: Vec<RawHit>,
}

impl Collector for IdCollector<'_> {
    type Fruit = Vec<(SegmentOrdinal, Vec<RawHit>)>;
    type Child = IdSegmentCollector;

    fn for_segment(
        &self,
        ord: SegmentOrdinal,
        segment: &SegmentReader,
    ) -> tantivy::Result<IdSegmentCollector> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(TantivyError::InternalError("cancelled".into()));
        }
        Ok(IdSegmentCollector {
            ord,
            ids: segment.fast_fields().u64("id")?,
            hits: Vec::new(),
        })
    }

    fn requires_scoring(&self) -> bool {
        true
    }

    fn merge_fruits(
        &self,
        fruits: Vec<(SegmentOrdinal, Vec<RawHit>)>,
    ) -> tantivy::Result<Self::Fruit> {
        Ok(fruits)
    }
}

impl SegmentCollector for IdSegmentCollector {
    type Fruit = (SegmentOrdinal, Vec<RawHit>);

    fn collect(&mut self, doc: DocId, score: Score) {
        if let Some(id) = self.ids.first(doc) {
            self.hits.push(RawHit { doc, score, id });
        }
    }

    fn harvest(self) -> Self::Fruit {
        (self.ord, self.hits)
    }
}

// ---------------------------------------------------------------------------
// Index
// ---------------------------------------------------------------------------

#[derive(Copy, Clone)]
struct Fields {
    id: Field,
    name: Field,
    path: Field,
    body: Field,
}

/// A content match: table entry index (as returned by the `accept` callback
/// of [`ContentIndex::search`]) and relevance score.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct ContentHit {
    pub index: u32,
    pub score: f32,
}

/// A word of the document text, as it is in the index, and the number of
/// documents of one index segment that it occurs in.
pub type TermCount = (Vec<u8>, u32);

pub struct ContentIndex {
    dir: PathBuf,
    index: Index,
    reader: IndexReader,
    writer: RwLock<Option<IndexWriter>>,
    /// Threads and memory of the writer, once one was asked for.
    writing: parking_lot::Mutex<Option<(usize, usize)>>,
    faults: Faults,
    fields: Fields,
    /// The index was created (or re-created) by this `open` call.
    fresh: bool,
}

fn build_schema() -> (Schema, Fields) {
    let mut builder = Schema::builder();
    let text = |stored: bool| {
        let options = TextOptions::default().set_indexing_options(
            TextFieldIndexing::default()
                .set_tokenizer(TOKENIZER_NAME)
                .set_index_option(IndexRecordOption::WithFreqsAndPositions),
        );
        if stored {
            options.set_stored()
        } else {
            options
        }
    };
    let id = builder.add_u64_field("id", INDEXED | FAST);
    let name = builder.add_text_field("name", text(false));
    let path = builder.add_text_field("path", text(false));
    let body = builder.add_text_field("body", text(true));
    (
        builder.build(),
        Fields {
            id,
            name,
            path,
            body,
        },
    )
}

impl ContentIndex {
    /// Open the index in `dir`, creating it when missing. An index written
    /// by an incompatible version, or one that fails to open, is replaced by
    /// an empty one (see [`ContentIndex::is_fresh`]).
    pub fn open(dir: &Path) -> Result<ContentIndex> {
        let version_path = dir.join(VERSION_FILE);
        let version_ok = std::fs::read_to_string(&version_path)
            .map(|v| v.trim() == FORMAT_VERSION)
            .unwrap_or(false);
        if version_ok {
            match Self::open_existing(dir) {
                Ok(index) => return Ok(index),
                Err(ContentError::Locked) => return Err(ContentError::Locked),
                Err(e) => log::warn!("content index unusable, rebuilding: {e}"),
            }
        }
        if dir.exists() {
            std::fs::remove_dir_all(dir)?;
        }
        std::fs::create_dir_all(dir)?;
        let (schema, fields) = build_schema();
        let faults = Faults::default();
        let index = Index::create(
            Self::directory(dir, &faults)?,
            schema,
            tantivy::IndexSettings::default(),
        )?;
        std::fs::write(&version_path, FORMAT_VERSION)?;
        Self::finish_open(dir, index, fields, faults, true)
    }

    /// The folder as tantivy gets it: one that waits when a file is in
    /// another program's hands for a moment (see [`crate::indexdir`]).
    fn directory(dir: &Path, faults: &Faults) -> Result<PatientDirectory> {
        let files = MmapDirectory::open(dir).map_err(|e| ContentError::Index(e.to_string()))?;
        Ok(PatientDirectory::new(files, faults.clone()))
    }

    fn open_existing(dir: &Path) -> Result<ContentIndex> {
        let faults = Faults::default();
        let index = Index::open(Self::directory(dir, &faults)?)?;
        let (schema, fields) = build_schema();
        if index.schema() != schema {
            return Err(ContentError::Index("schema mismatch".into()));
        }
        Self::finish_open(dir, index, fields, faults, false)
    }

    fn finish_open(
        dir: &Path,
        mut index: Index,
        fields: Fields,
        faults: Faults,
        fresh: bool,
    ) -> Result<ContentIndex> {
        index
            .tokenizers()
            .register(TOKENIZER_NAME, AnythingTokenizer::default());
        index.set_default_multithread_executor()?;
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .doc_store_cache_num_blocks(2)
            .try_into()?;
        Ok(ContentIndex {
            dir: dir.to_path_buf(),
            index,
            reader,
            writer: RwLock::new(None),
            writing: parking_lot::Mutex::new(None),
            faults,
            fields,
            fresh,
        })
    }

    /// True when `open` had to create an empty index.
    pub fn is_fresh(&self) -> bool {
        self.fresh
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Number of searchable documents.
    pub fn num_docs(&self) -> u64 {
        self.reader.searcher().num_docs()
    }

    /// Bytes used on disk.
    pub fn disk_usage(&self) -> u64 {
        std::fs::read_dir(&self.dir)
            .map(|entries| {
                entries
                    .flatten()
                    .filter_map(|e| e.metadata().ok())
                    .filter(|m| m.is_file())
                    .map(|m| m.len())
                    .sum()
            })
            .unwrap_or(0)
    }

    // -- writing ------------------------------------------------------------

    /// Acquire the index writer. Fails with [`ContentError::Locked`] when
    /// another process holds it.
    pub fn begin_write(&self, threads: usize, memory_bytes: usize) -> Result<()> {
        let mut guard = self.writer.write();
        if guard.is_none() {
            let threads = threads.clamp(1, 8);
            let memory = memory_bytes.clamp(threads * (16 << 20), threads * (1 << 30));
            *guard = Some(self.index.writer_with_num_threads(threads, memory)?);
            *self.writing.lock() = Some((threads, memory));
        }
        Ok(())
    }

    /// Start writing afresh after a write or a commit has failed. tantivy
    /// gives up a writer for good when one of its threads meets an error;
    /// what was added since the last commit is lost with it and has to be
    /// added again.
    pub fn restart_writer(&self) -> Result<()> {
        let (threads, memory) = (*self.writing.lock())
            .ok_or_else(|| ContentError::Index("index opened read-only".into()))?;
        let mut guard = self.writer.write();
        // The old one first: it holds the lock on the folder.
        drop(guard.take());
        *guard = Some(self.index.writer_with_num_threads(threads, memory)?);
        drop(guard);
        self.reader.reload()?;
        Ok(())
    }

    /// For tests: makes writing to the folder fail.
    #[doc(hidden)]
    pub fn faults(&self) -> &Faults {
        &self.faults
    }

    pub fn is_writable(&self) -> bool {
        self.writer.read().is_some()
    }

    fn with_writer<T>(&self, f: impl FnOnce(&IndexWriter) -> tantivy::Result<T>) -> Result<T> {
        let guard = self.writer.read();
        let writer = guard
            .as_ref()
            .ok_or_else(|| ContentError::Index("index opened read-only".into()))?;
        Ok(f(writer)?)
    }

    /// Queue a document for indexing, replacing any document with the same
    /// id. Visible to searches after the next [`commit`](Self::commit).
    pub fn add(&self, id: u64, name: &str, dir: &str, body: &str) -> Result<()> {
        let fields = self.fields;
        self.with_writer(|writer| {
            writer.delete_term(Term::from_field_u64(fields.id, id));
            let mut doc = TantivyDocument::new();
            doc.add_u64(fields.id, id);
            doc.add_text(fields.name, name);
            doc.add_text(fields.path, dir);
            doc.add_text(fields.body, body);
            writer.add_document(doc).map(|_| ())
        })
    }

    /// Queue the removal of a document.
    pub fn delete(&self, id: u64) -> Result<()> {
        let fields = self.fields;
        self.with_writer(|writer| {
            writer.delete_term(Term::from_field_u64(fields.id, id));
            Ok(())
        })
    }

    /// Remove every document.
    pub fn clear(&self) -> Result<()> {
        self.with_writer(|writer| writer.delete_all_documents().map(|_| ()))?;
        self.commit()
    }

    /// Make queued changes durable and visible to searches.
    pub fn commit(&self) -> Result<()> {
        {
            let mut guard = self.writer.write();
            let writer = guard
                .as_mut()
                .ok_or_else(|| ContentError::Index("index opened read-only".into()))?;
            writer.commit()?;
        }
        self.reader.reload()?;
        Ok(())
    }

    /// Pick up changes committed by another process.
    pub fn reload(&self) -> Result<()> {
        Ok(self.reader.reload()?)
    }

    /// Release the writer, waiting for background merges to finish.
    pub fn end_write(&self) -> Result<()> {
        let writer = self.writer.write().take();
        if let Some(writer) = writer {
            writer.wait_merging_threads()?;
        }
        Ok(())
    }

    // -- reading ------------------------------------------------------------

    /// The stored text of a document.
    pub fn text(&self, id: u64) -> Result<Option<String>> {
        let searcher = self.reader.searcher();
        let term = Term::from_field_u64(self.fields.id, id);
        for segment in searcher.segment_readers() {
            let inverted = segment.inverted_index(self.fields.id)?;
            let Some(mut postings) = inverted.read_postings(&term, IndexRecordOption::Basic)?
            else {
                continue;
            };
            loop {
                let doc = postings.doc();
                if doc == TERMINATED {
                    break;
                }
                if !segment.is_deleted(doc) {
                    let store = segment.get_store_reader(1)?;
                    let document: TantivyDocument = store.get(doc)?;
                    let text = document
                        .get_first(self.fields.body)
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    return Ok(Some(text));
                }
                postings.advance();
            }
        }
        Ok(None)
    }

    /// Ids of all searchable documents (unordered).
    pub fn all_ids(&self) -> Result<Vec<u64>> {
        let searcher = self.reader.searcher();
        let mut out = Vec::with_capacity(searcher.num_docs() as usize);
        for segment in searcher.segment_readers() {
            let ids = segment.fast_fields().u64("id")?;
            for doc in 0..segment.max_doc() {
                if !segment.is_deleted(doc) {
                    out.extend(ids.first(doc));
                }
            }
        }
        Ok(out)
    }

    fn pattern_query(&self, pattern: &TextPattern, field: Field) -> Option<Box<dyn TantivyQuery>> {
        match pattern {
            TextPattern::Phrase(p) => {
                let term = |token: &String| Term::from_field_text(field, token);
                if let [token] = p.tokens.as_slice() {
                    let exact = TermQuery::new(term(token), IndexRecordOption::WithFreqs);
                    if !p.prefix_last {
                        return Some(Box::new(exact));
                    }
                    // Whole-word occurrences rank above mere prefixes.
                    Some(Box::new(BooleanQuery::union(vec![
                        Box::new(BoostQuery::new(Box::new(exact), 2.0)),
                        Box::new(PrefixQuery {
                            field,
                            prefix: token.as_bytes().to_vec(),
                        }),
                    ])))
                } else {
                    let terms: Vec<Term> = p.tokens.iter().map(term).collect();
                    if p.prefix_last {
                        let mut query = PhrasePrefixQuery::new(terms);
                        query.set_max_expansions(MAX_PHRASE_EXPANSIONS);
                        Some(Box::new(query))
                    } else {
                        Some(Box::new(PhraseQuery::new(terms)))
                    }
                }
            }
            TextPattern::Glob(g) => RegexQuery::from_pattern(&g.index_pattern, field)
                .ok()
                .map(|q| Box::new(q) as Box<dyn TantivyQuery>),
            TextPattern::Regex(_) => None,
        }
    }

    /// Calls `visit` with every word of the document text that `automaton`
    /// accepts, and the number of documents it occurs in. A word is reported
    /// once per index segment that has it.
    pub fn visit_body_terms<A>(
        &self,
        automaton: &A,
        mut visit: impl FnMut(&[u8], u32),
    ) -> Result<()>
    where
        A: Automaton,
        A::State: Clone,
    {
        let searcher = self.reader.searcher();
        for segment in searcher.segment_readers() {
            let inverted = segment.inverted_index(self.fields.body)?;
            let mut stream = inverted.terms().search(automaton).into_stream()?;
            while stream.advance() {
                visit(stream.key(), stream.value().doc_freq);
            }
        }
        Ok(())
    }

    /// Every word of the document text that `automaton` accepts, with the
    /// number of documents it occurs in; once for each index segment that
    /// has it. As [`ContentIndex::visit_body_terms`], with the segments
    /// gone through side by side: for an automaton that can leave no part
    /// of the dictionary out, and so goes through all of it.
    pub fn body_terms<A>(&self, automaton: &A) -> Result<Vec<TermCount>>
    where
        A: Automaton + Sync,
        A::State: Clone,
    {
        let searcher = self.reader.searcher();
        let body = self.fields.body;
        let per_segment: Vec<Result<Vec<TermCount>>> = searcher
            .segment_readers()
            .par_iter()
            .map(|segment| {
                let inverted = segment.inverted_index(body)?;
                let mut stream = inverted.terms().search(automaton).into_stream()?;
                let mut found = Vec::new();
                while stream.advance() {
                    found.push((stream.key().to_vec(), stream.value().doc_freq));
                }
                Ok(found)
            })
            .collect();
        let mut all = Vec::new();
        for found in per_segment {
            all.append(&mut found?);
        }
        Ok(all)
    }

    /// How often `word` (or, with `prefix`, any word starting with it)
    /// occurs: the number of documents, summed over the matching words.
    pub fn body_word_frequency(&self, word: &str, prefix: bool) -> u64 {
        let automaton = PrefixAutomaton {
            prefix: word.as_bytes().to_vec(),
        };
        let mut frequency = 0u64;
        let visited = self.visit_body_terms(&automaton, |term, doc_freq| {
            if prefix || term.len() == word.len() {
                frequency += u64::from(doc_freq);
            }
        });
        if visited.is_ok() {
            frequency
        } else {
            0
        }
    }

    /// The index query selecting a superset of the plan's matches (exactly
    /// the matches when `plan.verify` is false).
    fn candidates_query(&self, plan: &ContentPlan) -> Box<dyn TantivyQuery> {
        let fields = self.fields;
        let mut clauses: Vec<(Occur, Box<dyn TantivyQuery>)> = Vec::new();
        let mut body_alternatives: Vec<Box<dyn TantivyQuery>> = Vec::new();
        let mut mixed = false;
        for group in &plan.groups {
            let mut alternatives: Vec<Box<dyn TantivyQuery>> = Vec::new();
            let mut indexable = true;
            for alt in group {
                let pattern = &plan.matcher.patterns()[alt.pattern as usize];
                let Some(query) = self.pattern_query(pattern, fields.body) else {
                    indexable = false;
                    break;
                };
                body_alternatives.push(query.box_clone());
                alternatives.push(query);
                if alt.fields == FieldSet::All {
                    mixed = true;
                    for field in [fields.name, fields.path] {
                        alternatives.extend(self.pattern_query(pattern, field));
                    }
                }
            }
            if indexable {
                clauses.push((Occur::Must, Box::new(BooleanQuery::union(alternatives))));
            }
        }
        if mixed {
            // Terms may be spread over name, path and text, but at least one
            // has to be found in the text: this is the content side.
            clauses.push((
                Occur::Must,
                Box::new(BooleanQuery::union(body_alternatives)),
            ));
        }
        for pattern in plan.excluded.patterns() {
            if !pattern.needs_text() {
                if let Some(query) = self.pattern_query(pattern, fields.body) {
                    clauses.push((Occur::MustNot, query));
                }
            }
        }
        if !clauses.iter().any(|(occur, _)| *occur == Occur::Must) {
            clauses.push((Occur::Must, Box::new(AllQuery)));
        }
        Box::new(BooleanQuery::new(clauses))
    }

    /// Find the documents matching `plan`.
    ///
    /// `accept` maps a document's entry id to a caller-defined index (the
    /// file table position) or rejects the document; it is called from
    /// several threads. Hits are returned in no particular order.
    pub fn search<F>(
        &self,
        plan: &ContentPlan,
        accept: F,
        cancel: &AtomicBool,
    ) -> Result<Vec<ContentHit>>
    where
        F: Fn(u64) -> Option<u32> + Sync,
    {
        if !plan.has_positive() {
            return Ok(Vec::new());
        }
        let cancelled = || cancel.load(Ordering::Relaxed);
        let searcher = self.reader.searcher();
        let query = self.candidates_query(plan);
        let raw = match searcher.search(&query, &IdCollector { cancel }) {
            Ok(raw) => raw,
            Err(_) if cancelled() => return Err(ContentError::Cancelled),
            Err(e) => return Err(e.into()),
        };
        let body = self.fields.body;
        let per_segment: Vec<Vec<ContentHit>> = raw
            .into_par_iter()
            .map(|(ord, hits)| {
                let accepted: Vec<(DocId, ContentHit)> = hits
                    .into_iter()
                    .filter_map(|hit| {
                        accept(hit.id).map(|index| {
                            (
                                hit.doc,
                                ContentHit {
                                    index,
                                    score: hit.score,
                                },
                            )
                        })
                    })
                    .collect();
                if !plan.verify {
                    return accepted.into_iter().map(|(_, hit)| hit).collect();
                }
                let segment = searcher.segment_reader(ord);
                accepted
                    .par_chunks(VERIFY_CHUNK)
                    .flat_map_iter(|chunk| {
                        let store = if cancelled() {
                            None
                        } else {
                            segment.get_store_reader(2).ok()
                        };
                        let mut kept = Vec::new();
                        if let Some(store) = store {
                            for (doc, hit) in chunk {
                                let Ok(document) = store.get::<TantivyDocument>(*doc) else {
                                    continue;
                                };
                                let text = document.get_first(body).and_then(|v| v.as_str());
                                if text.is_some_and(|text| plan.text_matches(text)) {
                                    kept.push(*hit);
                                }
                            }
                        }
                        kept
                    })
                    .collect()
            })
            .collect();
        if cancelled() {
            return Err(ContentError::Cancelled);
        }
        let mut out = Vec::with_capacity(per_segment.iter().map(Vec::len).sum());
        for mut hits in per_segment {
            out.append(&mut hits);
        }
        Ok(out)
    }

    /// Entry ids of documents whose text contains any of the plan's
    /// excluded patterns (as far as the index can tell).
    pub fn excluded_ids(&self, plan: &ContentPlan, cancel: &AtomicBool) -> Result<Vec<u64>> {
        let alternatives: Vec<Box<dyn TantivyQuery>> = plan
            .excluded
            .patterns()
            .iter()
            .filter_map(|p| self.pattern_query(p, self.fields.body))
            .collect();
        if alternatives.is_empty() {
            return Ok(Vec::new());
        }
        let searcher = self.reader.searcher();
        let query = BooleanQuery::union(alternatives);
        let raw = match searcher.search(&query, &IdCollector { cancel }) {
            Ok(raw) => raw,
            Err(_) if cancel.load(Ordering::Relaxed) => return Err(ContentError::Cancelled),
            Err(e) => return Err(e.into()),
        };
        Ok(raw
            .into_iter()
            .flat_map(|(_, hits)| hits.into_iter().map(|h| h.id))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::{parse, Now};

    const NOW: Now = Now {
        unix_secs: 1_715_774_400,
        offset_secs: 0,
    };

    const DOCS: &[(u64, &str, &str, &str)] = &[
        (
            1,
            "report-2023.pdf",
            "/home/ann/Taxes",
            "Annual report for fiscal year 2023. Revenue grew.",
        ),
        (
            2,
            "notes.txt",
            "/home/ann/Work",
            "Meeting notes: the quick brown fox reported a bug.",
        ),
        (
            3,
            "Résumé.docx",
            "/home/ann/Work",
            "Curriculum vitae of Ann. Experienced reporter and analyst.",
        ),
        (
            4,
            "budget.xlsx",
            "/home/ann/Taxes",
            "Budget 2023\nRent 1200\nFood 400\nAnnual total 19200",
        ),
        (
            5,
            "readme.md",
            "/home/ann/src/project",
            "Build with cargo. Call 555-1234 for Apple support.",
        ),
        (
            6,
            "apple.txt",
            "/home/ann/Fruit",
            "an apple a day keeps the doctor away. APPLE pie.",
        ),
        (
            7,
            "tokyo.txt",
            "/home/ann/Travel",
            "私は東京都に住んでいます",
        ),
        (
            8,
            "invoice-acme.pdf",
            "/home/ann/Invoices",
            "Amount due: 300 USD. Thank you for your business.",
        ),
    ];

    fn build() -> (tempfile::TempDir, ContentIndex) {
        let tmp = tempfile::tempdir().unwrap();
        let index = ContentIndex::open(&tmp.path().join("content")).unwrap();
        assert!(index.is_fresh());
        index.begin_write(1, 32 << 20).unwrap();
        for (id, name, dir, body) in DOCS {
            index.add(*id, name, dir, body).unwrap();
        }
        index.commit().unwrap();
        (tmp, index)
    }

    fn search_with(index: &ContentIndex, q: &str, options: SearchOptions) -> Vec<u32> {
        let query = parse(q, &options, NOW);
        let plan = ContentPlan::compile(&query, &options);
        let cancel = AtomicBool::new(false);
        let mut hits = index.search(&plan, |id| Some(id as u32), &cancel).unwrap();
        hits.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.index.cmp(&b.index)));
        hits.iter().map(|h| h.index).collect()
    }

    fn sorted(mut v: Vec<u32>) -> Vec<u32> {
        v.sort_unstable();
        v
    }

    fn search(index: &ContentIndex, q: &str) -> Vec<u32> {
        search_with(index, q, SearchOptions::default())
    }

    fn contents(index: &ContentIndex, q: &str) -> Vec<u32> {
        sorted(search_with(
            index,
            q,
            SearchOptions {
                mode: SearchMode::Contents,
                ..Default::default()
            },
        ))
    }

    #[test]
    fn words_match_by_prefix() {
        let (_tmp, index) = build();
        assert_eq!(contents(&index, "report"), [1, 2, 3]);
        assert_eq!(contents(&index, "repo"), [1, 2, 3]);
        assert_eq!(contents(&index, "reporter"), [3]);
        assert_eq!(contents(&index, "nomatch"), Vec::<u32>::new());
        // The exact word ranks first.
        assert_eq!(search(&index, "report")[0], 1);
    }

    #[test]
    fn whole_word_and_quotes_disable_prefix_matching() {
        let (_tmp, index) = build();
        let whole = SearchOptions {
            mode: SearchMode::Contents,
            whole_word: true,
            ..Default::default()
        };
        assert_eq!(search_with(&index, "report", whole), [1]);
        assert_eq!(contents(&index, "\"report\""), [1]);
        // An unterminated quote is still being typed.
        assert_eq!(contents(&index, "\"repor"), [1, 2, 3]);
    }

    #[test]
    fn folding_and_cjk() {
        let (_tmp, index) = build();
        assert_eq!(contents(&index, "CURRICULUM"), [3]);
        assert_eq!(contents(&index, "東京"), [7]);
        assert_eq!(contents(&index, "京都"), [7]);
        assert_eq!(contents(&index, "大阪"), Vec::<u32>::new());
    }

    #[test]
    fn phrases() {
        let (_tmp, index) = build();
        assert_eq!(contents(&index, "\"quick brown fox\""), [2]);
        assert_eq!(contents(&index, "\"brown quick\""), Vec::<u32>::new());
        assert_eq!(contents(&index, "\"fiscal ye"), [1]);
        // Punctuated terms are phrases.
        assert_eq!(contents(&index, "555-1234"), [5]);
        assert_eq!(contents(&index, "555-12"), [5]);
    }

    #[test]
    fn boolean_logic() {
        let (_tmp, index) = build();
        assert_eq!(contents(&index, "annual 2023"), [1, 4]);
        assert_eq!(contents(&index, "annual revenue"), [1]);
        assert_eq!(contents(&index, "fox | rent"), [2, 4]);
        assert_eq!(contents(&index, "annual -revenue"), [4]);
        assert_eq!(contents(&index, "annual | fox -bug"), [1, 4]);
    }

    #[test]
    fn terms_may_be_spread_over_name_path_and_text() {
        let (_tmp, index) = build();
        // "invoice"/"acme" only occur in the name, "due" only in the text.
        assert_eq!(search(&index, "acme due"), [8]);
        assert_eq!(search(&index, "invoices amount"), [8]);
        // "taxes" is a folder; "rent" is in the text.
        assert_eq!(search(&index, "taxes rent"), [4]);
        // ...but a content match needs at least one term in the text.
        assert_eq!(search(&index, "acme invoice"), Vec::<u32>::new());
        // Explicitly content-scoped terms must be in the text.
        assert_eq!(search(&index, "content:acme due"), Vec::<u32>::new());
        // A single term is looked for in the text only.
        assert_eq!(search(&index, "acme"), Vec::<u32>::new());
    }

    #[test]
    fn names_mode_has_no_content_side() {
        let (_tmp, index) = build();
        let names = SearchOptions {
            mode: SearchMode::Names,
            ..Default::default()
        };
        assert_eq!(search_with(&index, "report", names), Vec::<u32>::new());
        assert_eq!(
            sorted(search_with(&index, "content:report", names)),
            [1, 2, 3]
        );
    }

    #[test]
    fn wildcards_match_single_words() {
        let (_tmp, index) = build();
        assert_eq!(contents(&index, "rep*ed"), [2]);
        assert_eq!(contents(&index, "b?dget"), [4]);
        assert_eq!(contents(&index, "*port"), [1, 5]);
    }

    #[test]
    fn case_sensitive_search_verifies_text() {
        let (_tmp, index) = build();
        let exact = SearchOptions {
            mode: SearchMode::Contents,
            match_case: true,
            ..Default::default()
        };
        assert_eq!(sorted(search_with(&index, "apple", exact)), [6]);
        assert_eq!(sorted(search_with(&index, "Apple", exact)), [5]);
        assert_eq!(sorted(search_with(&index, "APPLE", exact)), [6]);
        assert_eq!(sorted(search_with(&index, "Annual", exact)), [1, 4]);
        assert_eq!(sorted(search_with(&index, "Annual -Revenue", exact)), [4]);
        assert_eq!(
            sorted(search_with(&index, "Annual -revenue", exact)),
            [1, 4]
        );
    }

    #[test]
    fn regex_search_scans_text() {
        let (_tmp, index) = build();
        assert_eq!(contents(&index, r"regex:\d{3}-\d{4}"), [5]);
        assert_eq!(contents(&index, r"regex:^rent\s+\d+$"), [4]);
        assert_eq!(
            contents(&index, r"regex:quick.*fox annual"),
            Vec::<u32>::new()
        );
        assert_eq!(contents(&index, r"regex:quick.*fox notes"), [2]);
        let regex_mode = SearchOptions {
            mode: SearchMode::Contents,
            regex: true,
            ..Default::default()
        };
        assert_eq!(
            sorted(search_with(&index, r"apple (a day|support)", regex_mode)),
            [5, 6]
        );
        // Invalid patterns match nothing.
        let query = parse("regex:(oops", &regex_mode, NOW);
        let plan = ContentPlan::compile(&query, &regex_mode);
        assert!(plan.impossible);
        assert_eq!(plan.warnings.len(), 1);
        assert_eq!(contents(&index, "regex:(oops"), Vec::<u32>::new());
    }

    #[test]
    fn accept_filters_and_maps() {
        let (_tmp, index) = build();
        let options = SearchOptions {
            mode: SearchMode::Contents,
            ..Default::default()
        };
        let plan = ContentPlan::compile(&parse("report", &options, NOW), &options);
        let cancel = AtomicBool::new(false);
        let hits = index
            .search(&plan, |id| (id != 2).then_some(id as u32 * 10), &cancel)
            .unwrap();
        let mut ids: Vec<u32> = hits.iter().map(|h| h.index).collect();
        ids.sort_unstable();
        assert_eq!(ids, [10, 30]);
    }

    #[test]
    fn cancellation() {
        let (_tmp, index) = build();
        let options = SearchOptions::default();
        let plan = ContentPlan::compile(&parse("report", &options, NOW), &options);
        let cancel = AtomicBool::new(true);
        assert!(matches!(
            index.search(&plan, |id| Some(id as u32), &cancel),
            Err(ContentError::Cancelled)
        ));
    }

    #[test]
    fn stored_text_and_ids() {
        let (_tmp, index) = build();
        assert_eq!(index.num_docs(), DOCS.len() as u64);
        assert_eq!(index.text(4).unwrap().unwrap(), DOCS[3].3);
        assert_eq!(index.text(99).unwrap(), None);
        let mut ids = index.all_ids().unwrap();
        ids.sort_unstable();
        assert_eq!(ids, (1..=8).collect::<Vec<u64>>());
        assert!(index.disk_usage() > 0);
    }

    #[test]
    fn update_and_delete() {
        let (_tmp, index) = build();
        index
            .add(
                2,
                "notes.txt",
                "/home/ann/Work",
                "Completely different words.",
            )
            .unwrap();
        index.delete(3).unwrap();
        // Not visible before the commit.
        assert_eq!(contents(&index, "report"), [1, 2, 3]);
        index.commit().unwrap();
        assert_eq!(contents(&index, "report"), [1]);
        assert_eq!(contents(&index, "different"), [2]);
        assert_eq!(
            index.text(2).unwrap().unwrap(),
            "Completely different words."
        );
        assert_eq!(index.text(3).unwrap(), None);
        assert_eq!(index.num_docs(), 7);
    }

    #[test]
    fn excluded_ids_for_name_side() {
        let (_tmp, index) = build();
        let options = SearchOptions::default();
        let plan = ContentPlan::compile(&parse("budget -rent", &options, NOW), &options);
        let cancel = AtomicBool::new(false);
        assert_eq!(index.excluded_ids(&plan, &cancel).unwrap(), [4]);
    }

    #[test]
    fn persists_and_detects_incompatible_versions() {
        let (tmp, index) = build();
        let dir = index.dir().to_path_buf();
        index.end_write().unwrap();
        drop(index);

        let index = ContentIndex::open(&dir).unwrap();
        assert!(!index.is_fresh());
        assert_eq!(contents(&index, "fiscal"), [1]);
        // Read-only handles cannot write.
        assert!(index.add(9, "x", "/", "y").is_err());
        drop(index);

        std::fs::write(dir.join(VERSION_FILE), "0").unwrap();
        let index = ContentIndex::open(&dir).unwrap();
        assert!(index.is_fresh());
        assert_eq!(index.num_docs(), 0);
        drop(index);
        drop(tmp);
    }

    #[test]
    fn second_writer_is_rejected() {
        let (_tmp, index) = build();
        let other = ContentIndex::open(index.dir()).unwrap();
        assert!(matches!(
            other.begin_write(1, 32 << 20),
            Err(ContentError::Locked)
        ));
        // Reading through the second handle works, and sees commits after a reload.
        assert_eq!(contents(&other, "fiscal"), [1]);
        index.add(20, "new.txt", "/", "fiscal policy").unwrap();
        index.commit().unwrap();
        other.reload().unwrap();
        assert_eq!(contents(&other, "fiscal"), [1, 20]);
    }

    #[test]
    fn prefix_automaton() {
        let automaton = PrefixAutomaton {
            prefix: b"ab".to_vec(),
        };
        let run = |input: &[u8]| {
            let mut state = automaton.start();
            for &b in input {
                state = automaton.accept(&state, b);
            }
            (automaton.is_match(&state), automaton.can_match(&state))
        };
        assert_eq!(run(b""), (false, true));
        assert_eq!(run(b"a"), (false, true));
        assert_eq!(run(b"ab"), (true, true));
        assert_eq!(run(b"abc"), (true, true));
        assert_eq!(run(b"ac"), (false, false));
    }
}
