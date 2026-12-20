//! The in-memory file table: every file and folder under the indexed roots.
//!
//! This is the structure that makes file-name search instantaneous. The
//! layout is a struct-of-arrays with two byte arenas:
//!
//! * `names` — the file names exactly as on disk, concatenated;
//! * `keys`  — the *folded* names (lower-case, accents stripped), concatenated.
//!
//! A substring query is a single SIMD `memmem` pass over an arena, with match
//! positions mapped back to entries through the offset arrays. No per-file
//! pointer chasing, no allocation.
//!
//! Entries are append-only and carry a stable, monotonically increasing `id`
//! (the key used by the content index). Deleting sets a tombstone flag;
//! [`FileTable::compact`] reclaims the space and preserves order, so the `id`
//! column stays sorted and id→index lookups are a binary search.

use std::fs::File;
use std::hash::BuildHasher;
use std::io::{self, BufWriter, Read, Write};
use std::ops::Range;
use std::path::{Path, MAIN_SEPARATOR};

use hashbrown::{DefaultHashBuilder, HashMap, HashTable};
use memchr::memmem;

use crate::filetypes::{category_for_ext, extension_of, Category, ContentKind};
use crate::text::fold_into;

pub const NO_ENTRY: u32 = u32::MAX;

const FLAG_DIR: u8 = 1 << 0;
const FLAG_DELETED: u8 = 1 << 1;
const FLAG_SEEN: u8 = 1 << 2;
/// The contents of the file are kept elsewhere (see [`Meta::online`]).
const FLAG_ONLINE: u8 = 1 << 3;
const CONTENT_SHIFT: u8 = 4;
const CONTENT_BITS: u8 = 0b111;
const CONTENT_MASK: u8 = CONTENT_BITS << CONTENT_SHIFT;

/// Where a file stands with respect to the content index.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ContentState {
    /// Content is not indexed for this entry (unsupported type, folder, …).
    None = 0,
    /// Waiting to be extracted and indexed.
    Pending = 1,
    /// Text is in the content index.
    Indexed = 2,
    /// Extraction failed or produced no text; retried when the file changes.
    Failed = 3,
    /// A scan: some or all of its pages are pictures of text, waiting to be
    /// read by text recognition. What text the file has of its own is in
    /// the content index already.
    Scanned = 4,
}

impl ContentState {
    fn from_bits(bits: u8) -> ContentState {
        match bits & CONTENT_BITS {
            1 => ContentState::Pending,
            2 => ContentState::Indexed,
            3 => ContentState::Failed,
            4 => ContentState::Scanned,
            _ => ContentState::None,
        }
    }

    /// The content index may hold a document for an entry in this state.
    fn has_document(self) -> bool {
        matches!(self, ContentState::Indexed | ContentState::Scanned)
    }
}

/// How many files stand where with respect to the content index.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ContentCounts {
    /// Waiting to be read as text.
    pub pending: usize,
    /// Text is in the content index.
    pub indexed: usize,
    /// Nothing could be read from them (pictures aside).
    pub failed: usize,
    /// Scans and pictures waiting for text recognition.
    pub unread: usize,
    /// Pictures without any text in them: nothing wrong with those.
    pub wordless: usize,
    /// Files whose contents are kept online and have not been read as
    /// text: they are in none of the counts above.
    pub online_unread: usize,
    /// Scans and pictures whose contents are kept online, waiting for
    /// text recognition: in none of the counts above either.
    pub online_scans: usize,
    /// All files whose contents are kept online, read or not.
    pub online: usize,
}

/// File metadata supplied by the scanner.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Meta {
    pub is_dir: bool,
    pub size: u64,
    /// Modification time, nanoseconds since the Unix epoch.
    pub mtime: i64,
    /// How the content should be extracted, or `None` if it is not indexed.
    pub kind: Option<ContentKind>,
    /// The contents are not on this computer: cloud storage keeps them
    /// online, and reading the file would fetch them. Such a file is not
    /// read like the others (see [`crate::cloud`]); what was read of it
    /// before stays in the content index for as long as the file is the
    /// same.
    pub online: bool,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Change {
    New,
    Modified,
    Unchanged,
}

#[derive(Copy, Clone, Debug)]
pub struct Upsert {
    pub index: u32,
    pub change: Change,
}

/// A directory known to the table. Files reference their directory by index.
#[derive(Clone, Debug)]
pub struct DirRec {
    /// Full path, without a trailing separator (except for roots like `/`).
    pub path: Box<str>,
    /// Folded `path`, for case-insensitive path matching.
    pub key: Box<str>,
    /// Index of the entry that represents this directory, [`NO_ENTRY`] for roots.
    pub entry: u32,
    /// Index of the root directory this directory lives under.
    pub root: u32,
    pub deleted: bool,
}

/// Interned, lower-cased file extensions. Id 0 means "no extension".
#[derive(Default, Clone)]
struct ExtTable {
    map: HashMap<Box<str>, u16>,
    list: Vec<Box<str>>,
    cats: Vec<Category>,
}

impl ExtTable {
    fn new() -> Self {
        let mut t = ExtTable::default();
        t.list.push("".into());
        t.cats.push(Category::Other);
        t
    }

    fn intern(&mut self, ext: &str) -> u16 {
        let mut buf = String::new();
        let lower: &str = if ext.bytes().all(|b| !b.is_ascii_uppercase() && b.is_ascii()) {
            ext
        } else {
            buf.push_str(&ext.to_lowercase());
            &buf
        };
        if let Some(&id) = self.map.get(lower) {
            return id;
        }
        if self.list.len() >= u16::MAX as usize {
            return 0;
        }
        let id = self.list.len() as u16;
        self.list.push(lower.into());
        self.cats.push(category_for_ext(lower));
        self.map.insert(lower.into(), id);
        id
    }

    fn lookup(&self, ext_lower: &str) -> Option<u16> {
        self.map.get(ext_lower).copied()
    }
}

/// Read-only snapshot of one entry, for display.
#[derive(Clone, Debug)]
pub struct EntryInfo {
    pub id: u64,
    pub name: String,
    /// Directory containing the entry.
    pub dir: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime: i64,
    pub category: Category,
    pub content: ContentState,
    pub kind: Option<ContentKind>,
    /// The contents are kept online: opening the file fetches them.
    pub online: bool,
}

impl EntryInfo {
    pub fn path(&self) -> String {
        join_path(&self.dir, &self.name)
    }
}

/// Join a directory path and a file name with the platform separator.
pub fn join_path(dir: &str, name: &str) -> String {
    let mut s = String::with_capacity(dir.len() + 1 + name.len());
    s.push_str(dir);
    if !dir.ends_with(MAIN_SEPARATOR) && !dir.ends_with('/') {
        s.push(MAIN_SEPARATOR);
    }
    s.push_str(name);
    s
}

/// Split a path into (parent directory, file name).
pub fn split_path(path: &str) -> Option<(&str, &str)> {
    let trimmed = path.trim_end_matches(['/', MAIN_SEPARATOR]);
    let cut = trimmed.rfind(['/', MAIN_SEPARATOR])?;
    let name = &trimmed[cut + 1..];
    if name.is_empty() {
        return None;
    }
    // Keep the separator for roots: "/file" -> "/", "C:\file" -> "C:\".
    let parent = &trimmed[..cut];
    let parent = if parent.is_empty() || parent.ends_with(':') {
        &trimmed[..cut + 1]
    } else {
        parent
    };
    Some((parent, name))
}

pub struct FileTable {
    // ---- per entry (struct of arrays) ----
    ids: Vec<u64>,
    sizes: Vec<u64>,
    mtimes: Vec<i64>,
    parents: Vec<u32>,
    exts: Vec<u16>,
    flags: Vec<u8>,
    kinds: Vec<u8>,
    /// `names[name_offs[i]..name_offs[i + 1]]` is the name of entry `i`.
    name_offs: Vec<u32>,
    key_offs: Vec<u32>,
    names: Vec<u8>,
    keys: Vec<u8>,
    // ---- directories ----
    dirs: Vec<DirRec>,
    // ---- auxiliary ----
    ext_table: ExtTable,
    hasher: DefaultHashBuilder,
    /// path -> directory index. Built lazily.
    dir_lookup: Option<HashTable<u32>>,
    /// (directory index, name) -> entry index. Built lazily.
    entry_lookup: Option<HashTable<u32>>,
    next_id: u64,
    live: usize,
    /// Incremented on every mutation; lets observers detect staleness cheaply.
    generation: u64,
    fold_buf: String,
}

impl Default for FileTable {
    fn default() -> Self {
        Self::new()
    }
}

impl FileTable {
    pub fn new() -> Self {
        FileTable {
            ids: Vec::new(),
            sizes: Vec::new(),
            mtimes: Vec::new(),
            parents: Vec::new(),
            exts: Vec::new(),
            flags: Vec::new(),
            kinds: Vec::new(),
            name_offs: vec![0],
            key_offs: vec![0],
            names: Vec::new(),
            keys: Vec::new(),
            dirs: Vec::new(),
            ext_table: ExtTable::new(),
            hasher: DefaultHashBuilder::default(),
            dir_lookup: None,
            entry_lookup: None,
            next_id: 1,
            live: 0,
            generation: 0,
            fold_buf: String::new(),
        }
    }

    // ------------------------------------------------------------------ read

    /// Number of entry slots, including tombstones.
    #[inline]
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.live == 0
    }

    /// Number of live (non-deleted) entries.
    pub fn live_count(&self) -> usize {
        self.live
    }

    pub fn tombstones(&self) -> usize {
        self.len() - self.live
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    #[inline]
    pub fn is_live(&self, idx: u32) -> bool {
        self.flags[idx as usize] & FLAG_DELETED == 0
    }

    #[inline]
    pub fn is_dir(&self, idx: u32) -> bool {
        self.flags[idx as usize] & FLAG_DIR != 0
    }

    #[inline]
    pub fn id(&self, idx: u32) -> u64 {
        self.ids[idx as usize]
    }

    #[inline]
    pub fn size(&self, idx: u32) -> u64 {
        self.sizes[idx as usize]
    }

    #[inline]
    pub fn mtime(&self, idx: u32) -> i64 {
        self.mtimes[idx as usize]
    }

    #[inline]
    pub fn parent(&self, idx: u32) -> u32 {
        self.parents[idx as usize]
    }

    #[inline]
    pub fn ext_id(&self, idx: u32) -> u16 {
        self.exts[idx as usize]
    }

    pub fn ext_str(&self, idx: u32) -> &str {
        &self.ext_table.list[self.exts[idx as usize] as usize]
    }

    /// Id of an interned (lower-case) extension, if any file has it.
    pub fn lookup_ext(&self, ext_lower: &str) -> Option<u16> {
        self.ext_table.lookup(ext_lower)
    }

    /// The extensions that files here have, lower-case and without the
    /// dot, each with how many files have it: the most common first, and
    /// those of as many files in the order of the alphabet. Folders are
    /// not counted, nor are files without an extension.
    pub fn extension_counts(&self) -> Vec<(String, usize)> {
        let mut counts = vec![0usize; self.ext_table.list.len()];
        for idx in 0..self.len() as u32 {
            if self.is_live(idx) && !self.is_dir(idx) {
                counts[self.exts[idx as usize] as usize] += 1;
            }
        }
        let mut found: Vec<(String, usize)> = self
            .ext_table
            .list
            .iter()
            .zip(counts)
            .filter(|(ext, count)| !ext.is_empty() && *count > 0)
            .map(|(ext, count)| (ext.to_string(), count))
            .collect();
        found.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        found
    }

    /// Category of every interned extension, indexed by extension id.
    pub fn ext_categories(&self) -> &[Category] {
        &self.ext_table.cats
    }

    #[inline]
    pub fn category(&self, idx: u32) -> Category {
        if self.is_dir(idx) {
            Category::Folder
        } else {
            self.ext_table.cats[self.exts[idx as usize] as usize]
        }
    }

    #[inline]
    pub fn kind(&self, idx: u32) -> Option<ContentKind> {
        ContentKind::from_u8(self.kinds[idx as usize])
    }

    /// Are the contents of the file kept online (see [`Meta::online`])?
    #[inline]
    pub fn is_online(&self, idx: u32) -> bool {
        self.flags[idx as usize] & FLAG_ONLINE != 0
    }

    #[inline]
    pub fn content_state(&self, idx: u32) -> ContentState {
        ContentState::from_bits(self.flags[idx as usize] >> CONTENT_SHIFT)
    }

    #[inline]
    pub fn name(&self, idx: u32) -> &str {
        let i = idx as usize;
        let bytes = &self.names[self.name_offs[i] as usize..self.name_offs[i + 1] as usize];
        // SAFETY: the arena only ever receives whole `&str` values.
        unsafe { std::str::from_utf8_unchecked(bytes) }
    }

    /// Folded name of the entry.
    #[inline]
    pub fn key(&self, idx: u32) -> &[u8] {
        let i = idx as usize;
        &self.keys[self.key_offs[i] as usize..self.key_offs[i + 1] as usize]
    }

    pub fn dirs(&self) -> &[DirRec] {
        &self.dirs
    }

    /// Path of the directory containing the entry.
    #[inline]
    pub fn dir_path(&self, idx: u32) -> &str {
        &self.dirs[self.parents[idx as usize] as usize].path
    }

    pub fn path(&self, idx: u32) -> String {
        join_path(self.dir_path(idx), self.name(idx))
    }

    pub fn info(&self, idx: u32) -> EntryInfo {
        EntryInfo {
            id: self.id(idx),
            name: self.name(idx).to_string(),
            dir: self.dir_path(idx).to_string(),
            is_dir: self.is_dir(idx),
            size: self.size(idx),
            mtime: self.mtime(idx),
            category: self.category(idx),
            content: self.content_state(idx),
            kind: self.kind(idx),
            online: self.is_online(idx),
        }
    }

    /// Index of the live entry with the given id.
    pub fn index_of_id(&self, id: u64) -> Option<u32> {
        let idx = self.ids.binary_search(&id).ok()? as u32;
        self.is_live(idx).then_some(idx)
    }

    /// Live root directories (indices into [`Self::dirs`]).
    pub fn roots(&self) -> Vec<u32> {
        self.dirs
            .iter()
            .enumerate()
            .filter(|(i, d)| !d.deleted && d.root == *i as u32)
            .map(|(i, _)| i as u32)
            .collect()
    }

    /// Entries whose text is waiting to be extracted. Pictures are not
    /// among them: see [`Self::awaiting_recognition`]. Neither are files
    /// whose contents are kept online: see [`Self::awaiting_fetch`].
    pub fn pending_content(&self) -> Vec<u32> {
        let want = (ContentState::Pending as u8) << CONTENT_SHIFT;
        let picture = ContentKind::Image as u8;
        self.flags
            .iter()
            .zip(&self.kinds)
            .enumerate()
            .filter(|(_, (f, kind))| {
                **f & (CONTENT_MASK | FLAG_DELETED | FLAG_ONLINE) == want && **kind != picture
            })
            .map(|(i, _)| i as u32)
            .collect()
    }

    /// Entries that text recognition has yet to read: scans, and pictures
    /// that are new or changed. Only those whose contents are on this
    /// computer.
    pub fn awaiting_recognition(&self) -> Vec<u32> {
        let pending = (ContentState::Pending as u8) << CONTENT_SHIFT;
        let scanned = (ContentState::Scanned as u8) << CONTENT_SHIFT;
        let picture = ContentKind::Image as u8;
        self.flags
            .iter()
            .zip(&self.kinds)
            .enumerate()
            .filter(|(_, (f, kind))| {
                let state = **f & (CONTENT_MASK | FLAG_DELETED | FLAG_ONLINE);
                state == scanned || (state == pending && **kind == picture)
            })
            .map(|(i, _)| i as u32)
            .collect()
    }

    /// Entries whose contents are kept online and have yet to be read:
    /// they have to be fetched for it. With `scans`, those that text
    /// recognition has to read are among them — scans, of which the text
    /// they have of their own is read already, and pictures.
    pub fn awaiting_fetch(&self, scans: bool) -> Vec<u32> {
        let pending = FLAG_ONLINE | (ContentState::Pending as u8) << CONTENT_SHIFT;
        let scanned = FLAG_ONLINE | (ContentState::Scanned as u8) << CONTENT_SHIFT;
        let picture = ContentKind::Image as u8;
        self.flags
            .iter()
            .zip(&self.kinds)
            .enumerate()
            .filter(|(_, (f, kind))| {
                let state = **f & (CONTENT_MASK | FLAG_DELETED | FLAG_ONLINE);
                if state == pending {
                    scans || **kind != picture
                } else {
                    scans && state == scanned
                }
            })
            .map(|(i, _)| i as u32)
            .collect()
    }

    /// Content counts over live entries.
    pub fn content_counts(&self) -> ContentCounts {
        let mut counts = ContentCounts::default();
        let picture = ContentKind::Image as u8;
        for (f, kind) in self.flags.iter().zip(&self.kinds) {
            if f & FLAG_DELETED != 0 {
                continue;
            }
            let is_picture = *kind == picture;
            let online = f & FLAG_ONLINE != 0;
            counts.online += usize::from(online);
            match ContentState::from_bits(f >> CONTENT_SHIFT) {
                ContentState::Pending if online && !is_picture => counts.online_unread += 1,
                ContentState::Pending | ContentState::Scanned if online => counts.online_scans += 1,
                ContentState::Pending if is_picture => counts.unread += 1,
                ContentState::Pending => counts.pending += 1,
                ContentState::Indexed => counts.indexed += 1,
                ContentState::Failed if is_picture => counts.wordless += 1,
                ContentState::Failed => counts.failed += 1,
                ContentState::Scanned => counts.unread += 1,
                ContentState::None => {}
            }
        }
        counts
    }

    // ------------------------------------------------------------ name search

    /// Find entries whose (folded or exact) name contains `needle`, among the
    /// entries in `range`. Appends `(entry index, byte offset of the first
    /// match within the name)` in ascending entry order. Tombstones are
    /// skipped.
    pub fn scan_names(
        &self,
        finder: &memmem::Finder<'_>,
        folded: bool,
        range: Range<u32>,
        out: &mut Vec<(u32, u32)>,
    ) {
        let (arena, offs) = if folded {
            (&self.keys, &self.key_offs)
        } else {
            (&self.names, &self.name_offs)
        };
        let needle_len = finder.needle().len();
        let lo = offs[range.start as usize] as usize;
        let hi = offs[range.end as usize] as usize;
        let hay = &arena[lo..hi];
        let mut pos = 0usize;
        let mut entry = range.start as usize;
        let end_entry = range.end as usize;
        while let Some(rel) = finder.find(&hay[pos..]) {
            let abs = lo + pos + rel;
            // Advance `entry` to the one containing `abs`. Matches are sparse
            // more often than not, so gallop instead of stepping.
            if offs[entry + 1] as usize <= abs {
                let mut step = 1usize;
                let mut base = entry;
                while base + step < end_entry && (offs[base + step] as usize) <= abs {
                    base += step;
                    step *= 2;
                }
                let upper = (base + step).min(end_entry);
                // Invariant: offs[base] <= abs < offs[upper]
                let slice = &offs[base..=upper];
                let p = slice.partition_point(|&o| (o as usize) <= abs);
                entry = base + p - 1;
            }
            let entry_end = offs[entry + 1] as usize;
            if abs + needle_len <= entry_end {
                if self.flags[entry] & FLAG_DELETED == 0 {
                    out.push((entry as u32, (abs - offs[entry] as usize) as u32));
                }
                // One hit per entry is enough: continue after this name.
                pos = entry_end - lo;
            } else {
                // The match straddles two names: not a real match.
                pos = abs + 1 - lo;
            }
            if pos >= hay.len() {
                break;
            }
        }
    }

    // --------------------------------------------------------------- lookups

    fn hash_dir(&self, path: &str) -> u64 {
        self.hasher.hash_one(path)
    }

    fn hash_entry(&self, dir: u32, name: &str) -> u64 {
        self.hasher.hash_one((dir, name))
    }

    fn ensure_lookups(&mut self) {
        if self.dir_lookup.is_none() {
            let mut table = HashTable::with_capacity(self.dirs.len());
            for (i, d) in self.dirs.iter().enumerate() {
                if d.deleted {
                    continue;
                }
                let hash = self.hasher.hash_one(&*d.path);
                table.insert_unique(hash, i as u32, |&j| {
                    self.hasher.hash_one(&*self.dirs[j as usize].path)
                });
            }
            self.dir_lookup = Some(table);
        }
        if self.entry_lookup.is_none() {
            let mut table = HashTable::with_capacity(self.live);
            for i in 0..self.len() as u32 {
                if !self.is_live(i) {
                    continue;
                }
                let hash = self.hash_entry(self.parents[i as usize], self.name(i));
                table.insert_unique(hash, i, |&j| {
                    self.hash_entry(self.parents[j as usize], self.name(j))
                });
            }
            self.entry_lookup = Some(table);
        }
    }

    /// Index of the directory record for `path`.
    pub fn dir_index(&mut self, path: &str) -> Option<u32> {
        self.ensure_lookups();
        let hash = self.hash_dir(path);
        self.dir_lookup
            .as_ref()
            .unwrap()
            .find(hash, |&j| &*self.dirs[j as usize].path == path)
            .copied()
    }

    /// Entry named `name` inside directory `dir`.
    pub fn find(&mut self, dir: u32, name: &str) -> Option<u32> {
        self.ensure_lookups();
        let hash = self.hash_entry(dir, name);
        self.entry_lookup
            .as_ref()
            .unwrap()
            .find(hash, |&j| {
                self.parents[j as usize] == dir && self.name(j) == name
            })
            .copied()
    }

    /// Entry for a full path.
    pub fn find_path(&mut self, path: &str) -> Option<u32> {
        let (parent, name) = split_path(path)?;
        let dir = self.dir_index(parent)?;
        self.find(dir, name)
    }

    // -------------------------------------------------------------- mutation

    fn touch(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }

    fn add_dir_rec(&mut self, path: &str, entry: u32, root: Option<u32>) -> u32 {
        self.ensure_lookups();
        let idx = self.dirs.len() as u32;
        let mut key = String::with_capacity(path.len());
        fold_into(path, &mut key);
        self.dirs.push(DirRec {
            path: path.into(),
            key: key.into(),
            entry,
            root: root.unwrap_or(idx),
            deleted: false,
        });
        let hash = self.hash_dir(path);
        let (dirs, hasher) = (&self.dirs, &self.hasher);
        self.dir_lookup
            .as_mut()
            .unwrap()
            .insert_unique(hash, idx, |&j| hasher.hash_one(&*dirs[j as usize].path));
        idx
    }

    /// Register `path` as an indexed root (idempotent). Returns its directory
    /// index.
    pub fn ensure_root(&mut self, path: &str) -> u32 {
        if let Some(idx) = self.dir_index(path) {
            if self.dirs[idx as usize].root == idx {
                return idx;
            }
            // The path is currently known as a sub-directory of another root;
            // callers normalise roots so that this does not happen, but stay
            // correct regardless.
            return idx;
        }
        self.touch();
        self.add_dir_rec(path, NO_ENTRY, None)
    }

    /// Directory index for the directory entry `idx` (which must be a dir).
    pub fn dir_of_entry(&mut self, idx: u32) -> Option<u32> {
        if !self.is_dir(idx) {
            return None;
        }
        let path = self.path(idx);
        self.dir_index(&path)
    }

    /// Insert or update the entry `name` in directory `dir`.
    ///
    /// Ids of documents that must be deleted from the content index as a
    /// consequence (the entry lost its indexable content, or was replaced by
    /// an entry of a different type) are appended to `removed_content`.
    pub fn upsert(
        &mut self,
        dir: u32,
        name: &str,
        meta: Meta,
        removed_content: &mut Vec<u64>,
    ) -> Upsert {
        if let Some(idx) = self.find(dir, name) {
            let i = idx as usize;
            if self.is_dir(idx) != meta.is_dir {
                // A file was replaced by a directory or vice versa.
                self.remove(idx, removed_content);
                return self.insert_new(dir, name, meta);
            }
            self.flags[i] |= FLAG_SEEN;
            let old_state = self.content_state(idx);
            let old_kind = self.kinds[i];
            let new_kind = if meta.is_dir {
                0
            } else {
                meta.kind.map_or(0, |k| k as u8)
            };
            let online = meta.online && !meta.is_dir;
            let changed = self.sizes[i] != meta.size || self.mtimes[i] != meta.mtime;
            if !changed && old_kind == new_kind && self.is_online(idx) == online {
                return Upsert {
                    index: idx,
                    change: Change::Unchanged,
                };
            }
            self.touch();
            self.sizes[i] = meta.size;
            self.mtimes[i] = meta.mtime;
            self.kinds[i] = new_kind;
            // Where the contents are kept says nothing about what they
            // are: a file that was read stays read when its contents go
            // online, and one that waits goes on waiting, in the other
            // line.
            self.set_online_bit(idx, online);
            let new_state = if new_kind != 0 {
                if changed || old_state == ContentState::None {
                    ContentState::Pending
                } else {
                    old_state
                }
            } else {
                if old_state.has_document() {
                    removed_content.push(self.ids[i]);
                }
                ContentState::None
            };
            self.set_state_bits(idx, new_state);
            return Upsert {
                index: idx,
                change: if changed {
                    Change::Modified
                } else {
                    Change::Unchanged
                },
            };
        }
        self.insert_new(dir, name, meta)
    }

    fn insert_new(&mut self, dir: u32, name: &str, meta: Meta) -> Upsert {
        self.ensure_lookups();
        self.touch();
        let idx = self.len() as u32;
        let ext = if meta.is_dir {
            0
        } else {
            extension_of(name).map_or(0, |e| self.ext_table.intern(e))
        };
        let mut flags = FLAG_SEEN;
        if meta.is_dir {
            flags |= FLAG_DIR;
        }
        if meta.kind.is_some() && !meta.is_dir {
            flags |= (ContentState::Pending as u8) << CONTENT_SHIFT;
        }
        if meta.online && !meta.is_dir {
            flags |= FLAG_ONLINE;
        }
        self.ids.push(self.next_id);
        self.next_id += 1;
        self.sizes.push(meta.size);
        self.mtimes.push(meta.mtime);
        self.parents.push(dir);
        self.exts.push(ext);
        self.flags.push(flags);
        self.kinds.push(if meta.is_dir {
            0
        } else {
            meta.kind.map_or(0, |k| k as u8)
        });
        self.names.extend_from_slice(name.as_bytes());
        self.name_offs.push(self.names.len() as u32);
        self.fold_buf.clear();
        fold_into(name, &mut self.fold_buf);
        self.keys.extend_from_slice(self.fold_buf.as_bytes());
        self.key_offs.push(self.keys.len() as u32);
        self.live += 1;

        let hash = self.hash_entry(dir, name);
        // Split borrows for the rehash closure.
        let (parents, names, name_offs, hasher) =
            (&self.parents, &self.names, &self.name_offs, &self.hasher);
        self.entry_lookup
            .as_mut()
            .unwrap()
            .insert_unique(hash, idx, |&j| {
                let j = j as usize;
                let bytes = &names[name_offs[j] as usize..name_offs[j + 1] as usize];
                // SAFETY: see `name`.
                let n = unsafe { std::str::from_utf8_unchecked(bytes) };
                hasher.hash_one((parents[j], n))
            });

        if meta.is_dir {
            let path = join_path(&self.dirs[dir as usize].path, name);
            let root = self.dirs[dir as usize].root;
            if let Some(existing) = self.dir_index(&path) {
                // A stale record (e.g. a former root that is now nested).
                self.dirs[existing as usize].entry = idx;
                self.dirs[existing as usize].root = root;
                self.dirs[existing as usize].deleted = false;
            } else {
                self.add_dir_rec(&path, idx, Some(root));
            }
        }
        Upsert {
            index: idx,
            change: Change::New,
        }
    }

    fn set_state_bits(&mut self, idx: u32, state: ContentState) {
        let f = &mut self.flags[idx as usize];
        *f = (*f & !CONTENT_MASK) | ((state as u8) << CONTENT_SHIFT);
    }

    fn set_online_bit(&mut self, idx: u32, online: bool) {
        let f = &mut self.flags[idx as usize];
        *f = (*f & !FLAG_ONLINE) | if online { FLAG_ONLINE } else { 0 };
    }

    /// Note where the contents of a live file are kept, when that is
    /// learnt outside of a listing.
    pub fn set_online(&mut self, idx: u32, online: bool) {
        if !self.is_dir(idx) && self.is_online(idx) != online {
            self.set_online_bit(idx, online);
            self.touch();
        }
    }

    /// Set the content state of a live entry.
    pub fn set_content_state(&mut self, idx: u32, state: ContentState) {
        if self.content_state(idx) != state {
            self.set_state_bits(idx, state);
            self.touch();
        }
    }

    /// Mark every live entry that has indexable content as pending (used when
    /// the content index has to be rebuilt).
    pub fn reset_content_states(&mut self) {
        for i in 0..self.len() as u32 {
            if self.is_live(i) && self.kinds[i as usize] != 0 && !self.is_dir(i) {
                self.set_state_bits(i, ContentState::Pending);
            }
        }
        self.touch();
    }

    /// Have every file of the given kind read again (used when a new
    /// version reads that kind differently). Returns how many there are.
    pub fn requeue_kind(&mut self, kind: ContentKind) -> usize {
        let mut count = 0;
        for i in 0..self.len() as u32 {
            if self.is_live(i)
                && self.kinds[i as usize] == kind as u8
                && self.content_state(i) != ContentState::Pending
            {
                self.set_state_bits(i, ContentState::Pending);
                count += 1;
            }
        }
        if count > 0 {
            self.touch();
        }
        count
    }

    fn tombstone(&mut self, idx: u32, removed_content: &mut Vec<u64>) {
        let i = idx as usize;
        if self.flags[i] & FLAG_DELETED != 0 {
            return;
        }
        if self.content_state(idx).has_document() {
            removed_content.push(self.ids[i]);
        }
        let hash = self.hash_entry(self.parents[i], self.name(idx));
        if let Some(lookup) = self.entry_lookup.as_mut() {
            if let Ok(occupied) = lookup.find_entry(hash, |&j| j == idx) {
                occupied.remove();
            }
        }
        self.flags[i] |= FLAG_DELETED;
        self.live -= 1;
    }

    /// Remove an entry. Removing a directory removes everything below it.
    /// Ids of removed entries that have documents in the content index are
    /// appended to `removed_content`.
    pub fn remove(&mut self, idx: u32, removed_content: &mut Vec<u64>) {
        self.remove_many(&[idx], removed_content);
    }

    /// Remove several entries at once. The cost is one pass over the table
    /// regardless of how many directories are removed, which matters when a
    /// large tree disappears (`rm -rf node_modules`).
    pub fn remove_many(&mut self, idxs: &[u32], removed_content: &mut Vec<u64>) {
        self.ensure_lookups();
        let mut doomed: Vec<bool> = Vec::new();
        let mut changed = false;
        for &idx in idxs {
            if (idx as usize) >= self.len() || !self.is_live(idx) {
                continue;
            }
            changed = true;
            if self.is_dir(idx) {
                if let Some(d) = self.dir_of_entry(idx) {
                    if doomed.is_empty() {
                        doomed = vec![false; self.dirs.len()];
                    }
                    doomed[d as usize] = true;
                }
            }
            self.tombstone(idx, removed_content);
        }
        if !doomed.is_empty() {
            self.sweep_dirs(doomed, removed_content);
        }
        if changed {
            self.touch();
        }
    }

    /// Given a set of directories to delete, tombstone everything below them
    /// and retire the directory records of the whole subtrees.
    fn sweep_dirs(&mut self, mut doomed: Vec<bool>, removed_content: &mut Vec<u64>) {
        // Propagate to descendants. A directory record is normally created
        // after its parent's, so one pass settles it; iterate to a fixpoint to
        // stay correct for the rare re-parented record.
        loop {
            let mut grew = false;
            for d in 0..self.dirs.len() {
                if doomed[d] || self.dirs[d].deleted {
                    continue;
                }
                let entry = self.dirs[d].entry;
                if entry != NO_ENTRY && doomed[self.parents[entry as usize] as usize] {
                    doomed[d] = true;
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }
        for i in 0..self.len() as u32 {
            if doomed[self.parents[i as usize] as usize] {
                self.tombstone(i, removed_content);
            }
        }
        for (d, is_doomed) in doomed.iter().enumerate() {
            if *is_doomed && !self.dirs[d].deleted {
                self.retire_dir(d as u32);
            }
        }
    }

    fn retire_dir(&mut self, d: u32) {
        let hash = self.hash_dir(&self.dirs[d as usize].path);
        if let Some(lookup) = self.dir_lookup.as_mut() {
            if let Ok(occupied) = lookup.find_entry(hash, |&j| j == d) {
                occupied.remove();
            }
        }
        self.dirs[d as usize].deleted = true;
    }

    /// Remove a root and everything under it.
    pub fn remove_root(&mut self, path: &str, removed_content: &mut Vec<u64>) {
        let Some(d) = self.dir_index(path) else {
            return;
        };
        self.touch();
        let mut doomed = vec![false; self.dirs.len()];
        doomed[d as usize] = true;
        self.sweep_dirs(doomed, removed_content);
    }

    /// Names of what is right in the root `path`, `at_most` of them: enough
    /// to tell the folder from another one (see [`crate::place`]).
    pub fn names_in_root(&mut self, path: &str, at_most: usize) -> Vec<String> {
        let Some(dir) = self.dir_index(path) else {
            return Vec::new();
        };
        (0..self.len() as u32)
            .filter(|&i| self.is_live(i) && self.parents[i as usize] == dir)
            .take(at_most)
            .map(|i| self.name(i).to_string())
            .collect()
    }

    /// The root `from` is found at `to` now (see [`crate::place`]): every
    /// folder under it is under `to`, and its files with it, as they are.
    /// Nothing is read again for that; the rows and their ids stay.
    /// Returns whether there was such a root to move. One that would land
    /// on a folder the table knows already stays where it is.
    pub fn move_root(&mut self, from: &str, to: &str) -> bool {
        let Some(root) = self.dir_index(from) else {
            return false;
        };
        if from == to || self.dirs[root as usize].root != root || self.dir_index(to).is_some() {
            return false;
        }
        self.touch();
        let mut key = String::new();
        for dir in &mut self.dirs {
            if dir.root != root {
                continue;
            }
            let below = dir.path[from.len()..].trim_start_matches(['/', MAIN_SEPARATOR]);
            let path = if below.is_empty() {
                to.to_string()
            } else {
                join_path(to, below)
            };
            key.clear();
            fold_into(&path, &mut key);
            dir.path = path.into();
            dir.key = key.as_str().into();
        }
        // Folders are looked up by their paths.
        self.dir_lookup = None;
        true
    }

    /// Start a mark-and-sweep rescan of `root`: clears the "seen" marks.
    pub fn begin_scan(&mut self, root: u32) {
        for i in 0..self.len() {
            if self.dirs[self.parents[i] as usize].root == root {
                self.flags[i] &= !FLAG_SEEN;
            }
        }
    }

    /// Mark all entries directly inside directory `dir` as seen without
    /// touching them (used when a directory could not be read, so that a
    /// transient error does not wipe its contents from the index).
    pub fn mark_subtree_seen(&mut self, dir_path: &str) {
        let mut prefix = String::with_capacity(dir_path.len() + 1);
        prefix.push_str(dir_path);
        if !prefix.ends_with(MAIN_SEPARATOR) {
            prefix.push(MAIN_SEPARATOR);
        }
        let keep: Vec<bool> = self
            .dirs
            .iter()
            .map(|d| &*d.path == dir_path || d.path.starts_with(&prefix))
            .collect();
        for i in 0..self.len() {
            if keep[self.parents[i] as usize] {
                self.flags[i] |= FLAG_SEEN;
            }
        }
    }

    /// Like [`Self::mark_subtree_seen`] for several directories at once (one
    /// pass over the table).
    pub fn mark_subtrees_seen(&mut self, dir_paths: &[String]) {
        if dir_paths.is_empty() {
            return;
        }
        let wanted: hashbrown::HashSet<&str> = dir_paths.iter().map(String::as_str).collect();
        let keep: Vec<bool> = self
            .dirs
            .iter()
            .map(|d| {
                // Is the directory itself, or one of its ancestors, listed?
                let path: &str = &d.path;
                if wanted.contains(path) {
                    return true;
                }
                path.char_indices()
                    .filter(|&(_, c)| c == MAIN_SEPARATOR)
                    .any(|(pos, _)| wanted.contains(&path[..pos.max(1)]))
            })
            .collect();
        for i in 0..self.len() {
            if keep[self.parents[i] as usize] {
                self.flags[i] |= FLAG_SEEN;
            }
        }
    }

    /// Bring directories in line with complete listings of their contents:
    /// listed entries are inserted or updated and entries that are no longer
    /// listed are removed (recursively). Each item is `(directory index,
    /// entries)`.
    ///
    /// Returns the paths of sub-directories that are new to the table; their
    /// contents still have to be scanned.
    pub fn sync_dirs(
        &mut self,
        listings: &[(u32, Vec<(String, Meta)>)],
        removed_content: &mut Vec<u64>,
    ) -> Vec<String> {
        let mut selected = vec![false; self.dirs.len()];
        for (dir, _) in listings {
            selected[*dir as usize] = true;
        }
        for i in 0..self.len() {
            if selected[self.parents[i] as usize] {
                self.flags[i] &= !FLAG_SEEN;
            }
        }
        let mut new_dirs = Vec::new();
        for (dir, entries) in listings {
            for (name, meta) in entries {
                let upsert = self.upsert(*dir, name, *meta, removed_content);
                if upsert.change == Change::New && meta.is_dir {
                    new_dirs.push(join_path(&self.dirs[*dir as usize].path, name));
                }
            }
        }
        // Directories created by the upserts above have indices beyond
        // `selected` and are, by construction, not part of the sync.
        let stale: Vec<u32> = (0..self.len() as u32)
            .filter(|&i| {
                let parent = self.parents[i as usize] as usize;
                parent < selected.len()
                    && selected[parent]
                    && self.flags[i as usize] & (FLAG_SEEN | FLAG_DELETED) == 0
            })
            .collect();
        if !stale.is_empty() {
            self.remove_many(&stale, removed_content);
        }
        new_dirs
    }

    /// The id the next new entry will receive. Ids below this value may be
    /// referenced by the content index.
    pub fn next_id(&self) -> u64 {
        self.next_id
    }

    /// Number of live directories (including roots).
    pub fn dir_count(&self) -> usize {
        self.dirs.iter().filter(|d| !d.deleted).count()
    }

    /// Finish a rescan of `root`: every entry under it that was not seen since
    /// [`Self::begin_scan`] is removed.
    pub fn end_scan(&mut self, root: u32, removed_content: &mut Vec<u64>) -> usize {
        self.ensure_lookups();
        let mut removed = 0;
        let mut dead_dirs: Vec<u32> = Vec::new();
        for i in 0..self.len() as u32 {
            let iu = i as usize;
            if self.flags[iu] & (FLAG_SEEN | FLAG_DELETED) != 0 {
                continue;
            }
            if self.dirs[self.parents[iu] as usize].root != root {
                continue;
            }
            if self.is_dir(i) {
                let path = self.path(i);
                if let Some(d) = self.dir_index(&path) {
                    dead_dirs.push(d);
                }
            }
            self.tombstone(i, removed_content);
            removed += 1;
        }
        for d in dead_dirs {
            self.retire_dir(d);
        }
        if removed > 0 {
            self.touch();
        }
        removed
    }

    /// Drop tombstones. Entry indices change; ids and relative order do not.
    pub fn compact(&mut self) {
        if self.tombstones() == 0 && self.dirs.iter().all(|d| !d.deleted) {
            return;
        }
        let mut out = FileTable::new();
        out.next_id = self.next_id;
        out.generation = self.generation.wrapping_add(1);
        out.hasher = self.hasher;
        // Directories first, remembering the index mapping. A directory's
        // `entry` is fixed up once entries have been renumbered.
        let mut dir_map = vec![NO_ENTRY; self.dirs.len()];
        for (i, d) in self.dirs.iter().enumerate() {
            if !d.deleted {
                dir_map[i] = out.dirs.len() as u32;
                out.dirs.push(d.clone());
            }
        }
        let mut entry_map = vec![NO_ENTRY; self.len()];
        out.ext_table = self.ext_table.clone();
        let live = self.live;
        out.ids.reserve_exact(live);
        out.sizes.reserve_exact(live);
        out.mtimes.reserve_exact(live);
        out.parents.reserve_exact(live);
        out.exts.reserve_exact(live);
        out.flags.reserve_exact(live);
        out.kinds.reserve_exact(live);
        out.name_offs.reserve_exact(live);
        out.key_offs.reserve_exact(live);
        for i in 0..self.len() {
            if self.flags[i] & FLAG_DELETED != 0 {
                continue;
            }
            let parent = dir_map[self.parents[i] as usize];
            if parent == NO_ENTRY {
                continue; // Orphan of a deleted directory.
            }
            entry_map[i] = out.ids.len() as u32;
            out.ids.push(self.ids[i]);
            out.sizes.push(self.sizes[i]);
            out.mtimes.push(self.mtimes[i]);
            out.parents.push(parent);
            out.exts.push(self.exts[i]);
            out.flags.push(self.flags[i]);
            out.kinds.push(self.kinds[i]);
            out.names.extend_from_slice(
                &self.names[self.name_offs[i] as usize..self.name_offs[i + 1] as usize],
            );
            out.name_offs.push(out.names.len() as u32);
            out.keys.extend_from_slice(
                &self.keys[self.key_offs[i] as usize..self.key_offs[i + 1] as usize],
            );
            out.key_offs.push(out.keys.len() as u32);
        }
        out.live = out.ids.len();
        for i in 0..out.dirs.len() {
            let d = &mut out.dirs[i];
            let root = dir_map[d.root as usize];
            // A directory whose root record vanished becomes its own root.
            d.root = if root == NO_ENTRY { i as u32 } else { root };
            if d.entry != NO_ENTRY {
                d.entry = entry_map[d.entry as usize];
            }
        }
        out.names.shrink_to_fit();
        out.keys.shrink_to_fit();
        *self = out;
    }

    // ----------------------------------------------------------- persistence

    const MAGIC: &'static [u8; 8] = b"ANYTHFT\x02";

    /// Write the table to `path` atomically (temp file + rename).
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let tmp = path.with_extension("tmp");
        {
            let file = File::create(&tmp)?;
            let mut w = CrcWriter::new(BufWriter::with_capacity(1 << 20, file));
            w.write_all(Self::MAGIC)?;
            w.u64(self.next_id)?;
            w.u64(self.generation)?;
            // extensions
            w.u32(self.ext_table.list.len() as u32)?;
            for ext in &self.ext_table.list {
                w.bytes(ext.as_bytes())?;
            }
            // directories
            w.u32(self.dirs.len() as u32)?;
            for d in &self.dirs {
                w.bytes(d.path.as_bytes())?;
                w.u32(d.entry)?;
                w.u32(d.root)?;
                w.write_all(&[d.deleted as u8])?;
            }
            // entries
            let n = self.len();
            w.u64(n as u64)?;
            for v in &self.ids {
                w.write_all(&v.to_le_bytes())?;
            }
            for v in &self.sizes {
                w.write_all(&v.to_le_bytes())?;
            }
            for v in &self.mtimes {
                w.write_all(&v.to_le_bytes())?;
            }
            for v in &self.parents {
                w.write_all(&v.to_le_bytes())?;
            }
            for v in &self.exts {
                w.write_all(&v.to_le_bytes())?;
            }
            w.write_all(&self.flags)?;
            w.write_all(&self.kinds)?;
            for v in &self.name_offs {
                w.write_all(&v.to_le_bytes())?;
            }
            for v in &self.key_offs {
                w.write_all(&v.to_le_bytes())?;
            }
            w.bytes(&self.names)?;
            w.bytes(&self.keys)?;
            let crc = w.crc();
            let mut inner = w.into_inner();
            inner.write_all(&crc.to_le_bytes())?;
            inner.flush()?;
            inner.get_ref().sync_all().ok();
        }
        std::fs::rename(&tmp, path)
    }

    /// Load a table written by [`Self::save`]. Any inconsistency is reported
    /// as `InvalidData`; callers then start from an empty table.
    pub fn load(path: &Path) -> io::Result<FileTable> {
        let mut data = Vec::new();
        File::open(path)?.read_to_end(&mut data)?;
        let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_string());
        if data.len() < Self::MAGIC.len() + 4 {
            return Err(bad("file too short"));
        }
        let (body, crc_bytes) = data.split_at(data.len() - 4);
        let stored = u32::from_le_bytes(crc_bytes.try_into().unwrap());
        if crc32fast::hash(body) != stored {
            return Err(bad("checksum mismatch"));
        }
        let mut r = Cursor { data: body, pos: 0 };
        if r.take(8)? != Self::MAGIC {
            return Err(bad("unknown file format"));
        }
        let mut t = FileTable::new();
        t.next_id = r.u64()?;
        t.generation = r.u64()?;
        let n_ext = r.u32()? as usize;
        if n_ext == 0 || n_ext > u16::MAX as usize {
            return Err(bad("extension table"));
        }
        t.ext_table = ExtTable::default();
        for i in 0..n_ext {
            let ext = std::str::from_utf8(r.bytes()?).map_err(|_| bad("extension utf-8"))?;
            t.ext_table.list.push(ext.into());
            t.ext_table.cats.push(category_for_ext(ext));
            if i > 0 {
                t.ext_table.map.insert(ext.into(), i as u16);
            }
        }
        let n_dirs = r.u32()? as usize;
        t.dirs.reserve_exact(n_dirs);
        for _ in 0..n_dirs {
            let path = std::str::from_utf8(r.bytes()?).map_err(|_| bad("dir utf-8"))?;
            let entry = r.u32()?;
            let root = r.u32()?;
            let deleted = r.take(1)?[0] != 0;
            let mut key = String::with_capacity(path.len());
            fold_into(path, &mut key);
            t.dirs.push(DirRec {
                path: path.into(),
                key: key.into(),
                entry,
                root,
                deleted,
            });
        }
        let n = r.u64()? as usize;
        if n > u32::MAX as usize - 1 {
            return Err(bad("entry count"));
        }
        t.ids = r.array(n, u64::from_le_bytes)?;
        t.sizes = r.array(n, u64::from_le_bytes)?;
        t.mtimes = r.array(n, i64::from_le_bytes)?;
        t.parents = r.array(n, u32::from_le_bytes)?;
        t.exts = r.array(n, u16::from_le_bytes)?;
        t.flags = r.take(n)?.to_vec();
        t.kinds = r.take(n)?.to_vec();
        t.name_offs = r.array(n + 1, u32::from_le_bytes)?;
        t.key_offs = r.array(n + 1, u32::from_le_bytes)?;
        t.names = r.bytes()?.to_vec();
        t.keys = r.bytes()?.to_vec();
        if r.pos != body.len() {
            return Err(bad("trailing data"));
        }
        // Structural validation, so that later indexing cannot go out of
        // bounds even if the file was produced by a buggy version.
        let offsets_ok = |offs: &[u32], arena: &[u8]| {
            offs.first() == Some(&0)
                && offs.last().copied() == Some(arena.len() as u32)
                && offs.windows(2).all(|w| w[0] <= w[1])
        };
        if !offsets_ok(&t.name_offs, &t.names) || !offsets_ok(&t.key_offs, &t.keys) {
            return Err(bad("offset tables"));
        }
        if std::str::from_utf8(&t.names).is_err() || std::str::from_utf8(&t.keys).is_err() {
            return Err(bad("name arena utf-8"));
        }
        if t.name_offs
            .iter()
            .any(|&o| !is_boundary(&t.names, o as usize))
        {
            return Err(bad("name boundaries"));
        }
        let n_dirs = t.dirs.len() as u32;
        if t.parents.iter().any(|&p| p >= n_dirs)
            || t.exts.iter().any(|&e| e as usize >= n_ext)
            || t.dirs.iter().any(|d| d.root >= n_dirs)
            || t.dirs
                .iter()
                .any(|d| d.entry != NO_ENTRY && d.entry as usize >= n)
            || !t.ids.windows(2).all(|w| w[0] < w[1])
            || t.ids.last().is_some_and(|&last| last >= t.next_id)
        {
            return Err(bad("references"));
        }
        t.live = t.flags.iter().filter(|f| **f & FLAG_DELETED == 0).count();
        Ok(t)
    }
}

fn is_boundary(bytes: &[u8], at: usize) -> bool {
    at == bytes.len() || (bytes[at] as i8) >= -0x40
}

struct CrcWriter<W: Write> {
    inner: W,
    hasher: crc32fast::Hasher,
}

impl<W: Write> CrcWriter<W> {
    fn new(inner: W) -> Self {
        CrcWriter {
            inner,
            hasher: crc32fast::Hasher::new(),
        }
    }

    fn u32(&mut self, v: u32) -> io::Result<()> {
        self.write_all(&v.to_le_bytes())
    }

    fn u64(&mut self, v: u64) -> io::Result<()> {
        self.write_all(&v.to_le_bytes())
    }

    /// Length-prefixed byte string.
    fn bytes(&mut self, b: &[u8]) -> io::Result<()> {
        self.u64(b.len() as u64)?;
        self.write_all(b)
    }

    fn crc(&self) -> u32 {
        self.hasher.clone().finalize()
    }

    fn into_inner(self) -> W {
        self.inner
    }
}

impl<W: Write> Write for CrcWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.hasher.update(&buf[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|&e| e <= self.data.len())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "truncated"))?;
        let s = &self.data[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn bytes(&mut self) -> io::Result<&'a [u8]> {
        let n = self.u64()?;
        let n =
            usize::try_from(n).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "length"))?;
        self.take(n)
    }

    fn array<T, const N: usize>(&mut self, n: usize, conv: fn([u8; N]) -> T) -> io::Result<Vec<T>> {
        let total = n
            .checked_mul(N)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "length"))?;
        let raw = self.take(total)?;
        Ok(raw
            .chunks_exact(N)
            .map(|c| conv(c.try_into().unwrap()))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(size: u64, mtime: i64) -> Meta {
        Meta {
            is_dir: false,
            size,
            mtime,
            kind: None,
            online: false,
        }
    }

    fn text(size: u64, mtime: i64) -> Meta {
        Meta {
            kind: Some(ContentKind::Text),
            online: false,
            ..file(size, mtime)
        }
    }

    const DIR: Meta = Meta {
        is_dir: true,
        size: 0,
        mtime: 0,
        kind: None,
        online: false,
    };

    fn sep(s: &str) -> String {
        s.replace('/', std::path::MAIN_SEPARATOR_STR)
    }

    /// Upsert that asserts no content documents had to be dropped.
    fn put(t: &mut FileTable, dir: u32, name: &str, meta: Meta) -> Upsert {
        let mut dropped = Vec::new();
        let up = t.upsert(dir, name, meta, &mut dropped);
        assert!(
            dropped.is_empty(),
            "unexpected dropped content: {dropped:?}"
        );
        up
    }

    fn sample() -> (FileTable, u32) {
        let mut t = FileTable::new();
        let root = t.ensure_root(&sep("/data"));
        put(&mut t, root, "Report Final.PDF", file(10, 1));
        put(&mut t, root, "notes.txt", text(20, 2));
        let docs = put(&mut t, root, "Docs", DIR).index;
        let docs_dir = t.dir_of_entry(docs).unwrap();
        put(&mut t, docs_dir, "Résumé.docx", text(30, 3));
        put(&mut t, docs_dir, "budget.xlsx", file(40, 4));
        (t, root)
    }

    fn scan(t: &FileTable, needle: &str, folded: bool) -> Vec<String> {
        let finder = memmem::Finder::new(needle.as_bytes());
        let mut out = Vec::new();
        t.scan_names(&finder, folded, 0..t.len() as u32, &mut out);
        out.iter().map(|(i, _)| t.name(*i).to_string()).collect()
    }

    #[test]
    fn paths_and_lookup() {
        let (mut t, root) = sample();
        assert_eq!(t.live_count(), 5);
        let idx = t.find_path(&sep("/data/Docs/budget.xlsx")).unwrap();
        assert_eq!(t.name(idx), "budget.xlsx");
        assert_eq!(t.path(idx), sep("/data/Docs/budget.xlsx"));
        assert_eq!(t.ext_str(idx), "xlsx");
        assert_eq!(t.category(idx), Category::Spreadsheet);
        assert!(t.find_path(&sep("/data/nope")).is_none());
        assert!(t.find(root, "notes.txt").is_some());
        let pdf = t.find(root, "Report Final.PDF").unwrap();
        assert_eq!(t.ext_str(pdf), "pdf");
        assert_eq!(t.index_of_id(t.id(pdf)), Some(pdf));
        assert_eq!(t.index_of_id(9999), None);
    }

    #[test]
    fn extensions_are_counted_by_their_files() {
        let (mut t, root) = sample();
        put(&mut t, root, "more notes.TXT", text(5, 5));
        put(&mut t, root, "again.txt", text(5, 5));
        put(&mut t, root, "Makefile", text(5, 5));
        // A folder with a dot in its name is no file of that extension.
        put(&mut t, root, "old.txt", DIR);
        let counts = |t: &FileTable| -> Vec<(String, usize)> { t.extension_counts() };
        let named = |list: &[(&str, usize)]| -> Vec<(String, usize)> {
            list.iter().map(|(ext, n)| (ext.to_string(), *n)).collect()
        };
        assert_eq!(
            counts(&t),
            named(&[("txt", 3), ("docx", 1), ("pdf", 1), ("xlsx", 1)])
        );
        // What is gone is not counted, and an extension that no file has
        // any more is not named.
        let pdf = t.find(root, "Report Final.PDF").unwrap();
        let mut dropped = Vec::new();
        t.remove(pdf, &mut dropped);
        assert_eq!(counts(&t), named(&[("txt", 3), ("docx", 1), ("xlsx", 1)]));
        assert!(FileTable::new().extension_counts().is_empty());
    }

    #[test]
    fn split_and_join() {
        assert_eq!(split_path("/a/b/c.txt"), Some(("/a/b", "c.txt")));
        assert_eq!(split_path("/c.txt"), Some(("/", "c.txt")));
        assert_eq!(split_path("/a/b/"), Some(("/a", "b")));
        assert_eq!(split_path("/"), None);
        if cfg!(windows) {
            assert_eq!(split_path(r"C:\a\b.txt"), Some((r"C:\a", "b.txt")));
            assert_eq!(split_path(r"C:\b.txt"), Some((r"C:\", "b.txt")));
            assert_eq!(join_path(r"C:\", "x"), r"C:\x");
        }
        assert_eq!(join_path("/", "x"), "/x");
    }

    #[test]
    fn folded_and_exact_scan() {
        let (t, _) = sample();
        assert_eq!(scan(&t, "report", true), ["Report Final.PDF"]);
        assert_eq!(scan(&t, "resume", true), ["Résumé.docx"]);
        assert_eq!(scan(&t, "Résumé", false), ["Résumé.docx"]);
        assert_eq!(scan(&t, "report", false), Vec::<String>::new());
        assert_eq!(scan(&t, "o", true).len(), 4);
        // A needle spanning two adjacent names must not match.
        assert_eq!(scan(&t, "pdfnotes", true), Vec::<String>::new());
        assert_eq!(scan(&t, "txtdocs", true), Vec::<String>::new());
    }

    #[test]
    fn scan_reports_match_offset() {
        let (t, _) = sample();
        let finder = memmem::Finder::new(b"final");
        let mut out = Vec::new();
        t.scan_names(&finder, true, 0..t.len() as u32, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].1, 7);
    }

    #[test]
    fn scan_sub_ranges_cover_everything() {
        let mut t = FileTable::new();
        let root = t.ensure_root(&sep("/r"));
        for i in 0..1000 {
            put(&mut t, root, &format!("file{i:04}-needle.txt"), file(i, 0));
        }
        let finder = memmem::Finder::new(b"needle");
        let mut total = 0;
        for chunk in (0..1000u32).step_by(77) {
            let mut out = Vec::new();
            t.scan_names(&finder, true, chunk..(chunk + 77).min(1000), &mut out);
            assert!(out.iter().all(|(i, _)| (chunk..chunk + 77).contains(i)));
            total += out.len();
        }
        assert_eq!(total, 1000);
        // Selective needle: exercises the galloping path.
        let finder = memmem::Finder::new(b"file0999");
        let mut out = Vec::new();
        t.scan_names(&finder, true, 0..1000, &mut out);
        assert_eq!(out, [(999, 0)]);
    }

    #[test]
    fn upsert_detects_changes() {
        let (mut t, root) = sample();
        let up = put(&mut t, root, "notes.txt", text(20, 2));
        assert_eq!(up.change, Change::Unchanged);
        assert_eq!(t.content_state(up.index), ContentState::Pending);
        t.set_content_state(up.index, ContentState::Indexed);

        // Unchanged file keeps its indexed state.
        let up = put(&mut t, root, "notes.txt", text(20, 2));
        assert_eq!(up.change, Change::Unchanged);
        assert_eq!(t.content_state(up.index), ContentState::Indexed);

        // Modified file goes back to pending.
        let up = put(&mut t, root, "notes.txt", text(21, 5));
        assert_eq!(up.change, Change::Modified);
        assert_eq!(t.content_state(up.index), ContentState::Pending);
        assert_eq!(t.size(up.index), 21);

        // Content indexing switched off for an indexed file: document must go.
        t.set_content_state(up.index, ContentState::Indexed);
        let id = t.id(up.index);
        let mut dropped = Vec::new();
        let up = t.upsert(root, "notes.txt", file(21, 5), &mut dropped);
        assert_eq!(dropped, [id]);
        assert_eq!(t.content_state(up.index), ContentState::None);
    }

    #[test]
    fn remove_directory_removes_subtree() {
        let (mut t, root) = sample();
        let docs_dir = t.dir_index(&sep("/data/Docs")).unwrap();
        let sub = put(&mut t, docs_dir, "deep", DIR).index;
        let sub_dir = t.dir_of_entry(sub).unwrap();
        let leaf = put(&mut t, sub_dir, "leaf.txt", text(1, 1)).index;
        t.set_content_state(leaf, ContentState::Indexed);
        let leaf_id = t.id(leaf);
        assert_eq!(t.live_count(), 7);

        let docs = t.find(root, "Docs").unwrap();
        let mut removed = Vec::new();
        t.remove(docs, &mut removed);
        assert_eq!(removed, [leaf_id]);
        assert_eq!(t.live_count(), 2);
        assert!(t.find_path(&sep("/data/Docs/budget.xlsx")).is_none());
        assert!(t.dir_index(&sep("/data/Docs")).is_none());
        assert!(t.dir_index(&sep("/data/Docs/deep")).is_none());
        assert_eq!(scan(&t, "budget", true), Vec::<String>::new());

        // Re-adding creates fresh entries.
        let again = put(&mut t, root, "Docs", DIR);
        assert_eq!(again.change, Change::New);
        assert!(t.dir_of_entry(again.index).is_some());
    }

    #[test]
    fn a_root_that_moved_takes_everything_along() {
        let (mut t, _) = sample();
        let other = t.ensure_root(&sep("/other"));
        put(&mut t, other, "keep.txt", file(1, 1));
        let ids: Vec<u64> = (0..t.len() as u32).map(|i| t.id(i)).collect();
        let generation = t.generation();
        let budget = t.find_path(&sep("/data/Docs/budget.xlsx")).unwrap();

        assert!(t.move_root(&sep("/data"), &sep("/media/Stick")));
        assert!(t.generation() != generation);
        // Found under the new path, with the row and the id it had.
        assert_eq!(
            t.find_path(&sep("/media/Stick/Docs/budget.xlsx")),
            Some(budget)
        );
        assert_eq!(t.path(budget), sep("/media/Stick/Docs/budget.xlsx"));
        assert_eq!(t.find_path(&sep("/data/Docs/budget.xlsx")), None);
        assert_eq!(t.dir_index(&sep("/data")), None);
        assert_eq!(t.dir_index(&sep("/data/Docs")), None);
        let docs = t.dir_index(&sep("/media/Stick/Docs")).unwrap();
        // Paths are matched in their folded form.
        assert_eq!(&*t.dirs()[docs as usize].key, sep("/media/stick/docs"));
        assert_eq!(
            (0..t.len() as u32).map(|i| t.id(i)).collect::<Vec<_>>(),
            ids
        );
        let roots: Vec<&str> = t
            .roots()
            .iter()
            .map(|&d| &*t.dirs()[d as usize].path)
            .collect();
        assert_eq!(roots, [sep("/media/Stick"), sep("/other")]);
        // The other root is where it was.
        let keep = t.find_path(&sep("/other/keep.txt")).unwrap();
        assert_eq!(t.path(keep), sep("/other/keep.txt"));

        // New entries land under the new path.
        let new = put(&mut t, docs, "new.txt", file(1, 1)).index;
        assert_eq!(t.path(new), sep("/media/Stick/Docs/new.txt"));

        // And the table is the same after a round trip to disk.
        let tmp = tempfile::tempdir().unwrap();
        let saved = tmp.path().join("files.bin");
        t.save(&saved).unwrap();
        let mut loaded = FileTable::load(&saved).unwrap();
        assert_eq!(
            loaded.find_path(&sep("/media/Stick/Docs/budget.xlsx")),
            Some(budget)
        );
    }

    #[test]
    fn a_root_is_known_by_what_is_right_in_it() {
        let (mut t, _) = sample();
        let mut names = t.names_in_root(&sep("/data"), 10);
        names.sort();
        assert_eq!(names, ["Docs", "Report Final.PDF", "notes.txt"]);
        assert_eq!(t.names_in_root(&sep("/data"), 2).len(), 2);
        assert!(t.names_in_root(&sep("/nowhere"), 10).is_empty());
        // What was deleted is not known any more.
        let notes = t.find_path(&sep("/data/notes.txt")).unwrap();
        t.remove(notes, &mut Vec::new());
        assert_eq!(t.names_in_root(&sep("/data"), 10).len(), 2);
    }

    #[test]
    fn a_root_moves_only_to_where_there_is_room() {
        let (mut t, _) = sample();
        let other = t.ensure_root(&sep("/other"));
        put(&mut t, other, "keep.txt", file(1, 1));
        // Not a root, not there, onto itself, and onto another.
        assert!(!t.move_root(&sep("/data/Docs"), &sep("/elsewhere")));
        assert!(!t.move_root(&sep("/nowhere"), &sep("/elsewhere")));
        assert!(!t.move_root(&sep("/data"), &sep("/data")));
        assert!(!t.move_root(&sep("/data"), &sep("/other")));
        assert!(t.find_path(&sep("/data/Docs/budget.xlsx")).is_some());
    }

    #[test]
    fn a_whole_drive_moves_like_a_folder() {
        // The top of a drive keeps its separator; what is below has one.
        let top = MAIN_SEPARATOR.to_string();
        let mut t = FileTable::new();
        let root = t.ensure_root(&top);
        put(&mut t, root, "a.txt", file(1, 1));
        let sub = put(&mut t, root, "sub", DIR).index;
        let sub = t.dir_of_entry(sub).unwrap();
        put(&mut t, sub, "b.txt", file(1, 1));

        assert!(t.move_root(&top, &sep("/mnt/usb")));
        assert!(t.find_path(&sep("/mnt/usb/a.txt")).is_some());
        assert!(t.find_path(&sep("/mnt/usb/sub/b.txt")).is_some());
        assert!(t.move_root(&sep("/mnt/usb"), &top));
        assert!(t.find_path(&sep("/a.txt")).is_some());
        assert!(t.find_path(&sep("/sub/b.txt")).is_some());
    }

    #[test]
    fn mark_and_sweep() {
        let (mut t, root) = sample();
        t.begin_scan(root);
        // Only two things still exist on disk.
        put(&mut t, root, "notes.txt", text(20, 2));
        put(&mut t, root, "new.txt", text(1, 1));
        let mut removed = Vec::new();
        let n = t.end_scan(root, &mut removed);
        assert_eq!(n, 4); // Report, Docs, and the two files inside Docs
        assert_eq!(t.live_count(), 2);
        assert!(t.dir_index(&sep("/data/Docs")).is_none());
    }

    #[test]
    fn compaction_preserves_ids_and_lookups() {
        let (mut t, root) = sample();
        let budget = t.find_path(&sep("/data/Docs/budget.xlsx")).unwrap();
        let budget_id = t.id(budget);
        let notes = t.find(root, "notes.txt").unwrap();
        let mut removed = Vec::new();
        t.remove(notes, &mut removed);
        assert_eq!(t.tombstones(), 1);
        t.compact();
        assert_eq!(t.tombstones(), 0);
        assert_eq!(t.live_count(), 4);
        let budget = t.find_path(&sep("/data/Docs/budget.xlsx")).unwrap();
        assert_eq!(t.id(budget), budget_id);
        assert_eq!(t.index_of_id(budget_id), Some(budget));
        assert_eq!(scan(&t, "notes", true), Vec::<String>::new());
        // New entries get fresh, larger ids.
        let root = t.dir_index(&sep("/data")).unwrap();
        let up = put(&mut t, root, "later.txt", file(1, 1));
        assert!(t.id(up.index) > budget_id);
    }

    fn of_kind(kind: ContentKind, size: u64, mtime: i64) -> Meta {
        Meta {
            kind: Some(kind),
            online: false,
            ..file(size, mtime)
        }
    }

    #[test]
    fn scans_and_pictures_wait_for_recognition() {
        let mut t = FileTable::new();
        let root = t.ensure_root(&sep("/data"));
        let typed = put(&mut t, root, "typed.pdf", of_kind(ContentKind::Pdf, 10, 1)).index;
        let scan = put(&mut t, root, "scan.pdf", of_kind(ContentKind::Pdf, 10, 1)).index;
        let broken = put(&mut t, root, "broken.pdf", of_kind(ContentKind::Pdf, 10, 1)).index;
        let note = put(&mut t, root, "note.png", of_kind(ContentKind::Image, 10, 1)).index;
        let sunset = put(
            &mut t,
            root,
            "sunset.jpg",
            of_kind(ContentKind::Image, 10, 1),
        )
        .index;
        put(&mut t, root, "movie.mkv", file(10, 1));

        // Documents are read as text first; pictures have none to read.
        assert_eq!(t.pending_content(), [typed, scan, broken]);
        assert_eq!(t.awaiting_recognition(), [note, sunset]);
        assert_eq!(
            t.content_counts(),
            ContentCounts {
                pending: 3,
                unread: 2,
                ..Default::default()
            }
        );

        t.set_content_state(typed, ContentState::Indexed);
        t.set_content_state(scan, ContentState::Scanned);
        t.set_content_state(broken, ContentState::Failed);
        t.set_content_state(sunset, ContentState::Failed);
        assert!(t.pending_content().is_empty());
        assert_eq!(t.awaiting_recognition(), [scan, note]);
        let counts = ContentCounts {
            pending: 0,
            indexed: 1,
            failed: 1,
            unread: 2,
            wordless: 1,
            online_unread: 0,
            online_scans: 0,
            online: 0,
        };
        assert_eq!(t.content_counts(), counts);

        // The new state fits into the file as it is.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("table.bin");
        t.save(&path).unwrap();
        let mut t = FileTable::load(&path).unwrap();
        assert_eq!(t.content_state(scan), ContentState::Scanned);
        assert_eq!(t.content_counts(), counts);
        assert_eq!(t.awaiting_recognition(), [scan, note]);

        // A scan that changed is read as text again; what the index has of
        // it stays until then.
        put(&mut t, root, "scan.pdf", of_kind(ContentKind::Pdf, 11, 2));
        assert_eq!(t.content_state(scan), ContentState::Pending);
        assert_eq!(t.awaiting_recognition(), [note]);
        t.set_content_state(scan, ContentState::Scanned);

        // A scan that is no longer of a kind that is read gives up its
        // document, as does one that is deleted.
        let mut dropped = Vec::new();
        t.upsert(root, "scan.pdf", file(11, 2), &mut dropped);
        assert_eq!(dropped, [t.id(scan)]);
        assert_eq!(t.content_state(scan), ContentState::None);
        put(&mut t, root, "scan.pdf", of_kind(ContentKind::Pdf, 11, 2));
        t.set_content_state(scan, ContentState::Scanned);
        dropped.clear();
        t.sync_dirs(
            &[(
                root,
                vec![
                    ("typed.pdf".to_string(), of_kind(ContentKind::Pdf, 10, 1)),
                    ("note.png".to_string(), of_kind(ContentKind::Image, 10, 1)),
                ],
            )],
            &mut dropped,
        );
        assert_eq!(dropped, [t.id(scan)]);
        assert_eq!(t.awaiting_recognition(), [note]);
        assert_eq!(
            t.content_counts(),
            ContentCounts {
                indexed: 1,
                unread: 1,
                ..Default::default()
            }
        );
    }

    fn online(kind: ContentKind, size: u64, mtime: i64) -> Meta {
        Meta {
            online: true,
            ..of_kind(kind, size, mtime)
        }
    }

    #[test]
    fn files_kept_online_wait_in_a_line_of_their_own() {
        let mut t = FileTable::new();
        let root = t.ensure_root(&sep("/data"));
        let here = put(&mut t, root, "here.pdf", of_kind(ContentKind::Pdf, 10, 1)).index;
        let away = put(&mut t, root, "away.pdf", online(ContentKind::Pdf, 10, 1)).index;
        let photo = put(&mut t, root, "photo.png", online(ContentKind::Image, 10, 1)).index;
        // A kind that nobody reads is no work, wherever it is kept.
        let film = put(
            &mut t,
            root,
            "film.mkv",
            Meta {
                online: true,
                ..file(10, 1)
            },
        )
        .index;
        assert!(t.is_online(away) && t.info(away).online);
        assert!(!t.is_online(here) && !t.info(here).online);

        // Neither the first lane nor text recognition gets to see them.
        assert_eq!(t.pending_content(), [here]);
        assert!(t.awaiting_recognition().is_empty());
        assert_eq!(t.awaiting_fetch(false), [away]);
        assert_eq!(t.awaiting_fetch(true), [away, photo]);
        assert_eq!(
            t.content_counts(),
            ContentCounts {
                pending: 1,
                online_unread: 1,
                online_scans: 1,
                online: 3,
                ..Default::default()
            }
        );

        // Read, with pages left for text recognition: fetched once more
        // when there is somebody to read them.
        t.set_content_state(away, ContentState::Scanned);
        assert_eq!(t.content_counts().online_unread, 0);
        assert_eq!(t.content_counts().online_scans, 2);
        assert!(t.awaiting_fetch(false).is_empty());
        assert_eq!(t.awaiting_fetch(true), [away, photo]);
        assert!(t.awaiting_recognition().is_empty());
        t.set_content_state(away, ContentState::Indexed);
        t.set_content_state(photo, ContentState::Failed);
        assert!(t.awaiting_fetch(true).is_empty());
        let read = ContentCounts {
            pending: 1,
            indexed: 1,
            wordless: 1,
            online: 3,
            ..Default::default()
        };
        assert_eq!(t.content_counts(), read);
        assert_eq!(t.content_state(film), ContentState::None);

        // The flag is kept with the table.
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("files.bin");
        t.save(&path).unwrap();
        let loaded = FileTable::load(&path).unwrap();
        assert!(loaded.is_online(away) && !loaded.is_online(here));
        assert_eq!(loaded.content_counts(), read);
    }

    #[test]
    fn what_was_read_stays_when_the_contents_go_online() {
        let mut t = FileTable::new();
        let root = t.ensure_root(&sep("/data"));
        let mut removed = Vec::new();
        let read = put(&mut t, root, "read.pdf", of_kind(ContentKind::Pdf, 10, 1)).index;
        let waiting = put(
            &mut t,
            root,
            "waiting.pdf",
            of_kind(ContentKind::Pdf, 10, 1),
        )
        .index;
        t.set_content_state(read, ContentState::Indexed);

        // The space was given back to the cloud: the same file, and what
        // the index holds of it is as true as before.
        let up = t.upsert(
            root,
            "read.pdf",
            online(ContentKind::Pdf, 10, 1),
            &mut removed,
        );
        assert_eq!(up.change, Change::Unchanged);
        assert!(t.is_online(read));
        assert_eq!(t.content_state(read), ContentState::Indexed);
        // One that was not read yet changes lines.
        t.upsert(
            root,
            "waiting.pdf",
            online(ContentKind::Pdf, 10, 1),
            &mut removed,
        );
        assert!(t.pending_content().is_empty());
        assert_eq!(t.awaiting_fetch(false), [waiting]);
        assert!(removed.is_empty());

        // Fetched by somebody: an ordinary file again, to be read as one.
        t.upsert(
            root,
            "waiting.pdf",
            of_kind(ContentKind::Pdf, 10, 1),
            &mut removed,
        );
        assert_eq!(t.pending_content(), [waiting]);
        assert!(t.awaiting_fetch(true).is_empty());

        // Changed elsewhere while it is kept online: what was read is out
        // of date.
        let up = t.upsert(
            root,
            "read.pdf",
            online(ContentKind::Pdf, 12, 2),
            &mut removed,
        );
        assert_eq!(up.change, Change::Modified);
        assert_eq!(t.content_state(read), ContentState::Pending);
        assert_eq!(t.awaiting_fetch(false), [read]);

        // Learnt outside of a listing.
        t.set_online(read, false);
        assert_eq!(t.pending_content(), [read, waiting]);
        let generation = t.generation();
        t.set_online(read, false);
        assert_eq!(t.generation(), generation);

        // A file whose contents are no longer read loses what was read,
        // online or not.
        t.set_content_state(waiting, ContentState::Indexed);
        t.upsert(
            root,
            "waiting.pdf",
            Meta {
                online: true,
                ..file(10, 1)
            },
            &mut removed,
        );
        assert_eq!(removed, [t.id(waiting)]);
        assert_eq!(t.content_state(waiting), ContentState::None);
    }

    #[test]
    fn one_kind_of_file_can_be_read_again() {
        let mut t = FileTable::new();
        let root = t.ensure_root(&sep("/data"));
        let pdf = put(&mut t, root, "a.pdf", of_kind(ContentKind::Pdf, 10, 1)).index;
        let scan = put(&mut t, root, "b.pdf", of_kind(ContentKind::Pdf, 10, 1)).index;
        let failed = put(&mut t, root, "c.pdf", of_kind(ContentKind::Pdf, 10, 1)).index;
        let waiting = put(&mut t, root, "d.pdf", of_kind(ContentKind::Pdf, 10, 1)).index;
        let gone = put(&mut t, root, "e.pdf", of_kind(ContentKind::Pdf, 10, 1)).index;
        let other = put(&mut t, root, "notes.txt", text(20, 2)).index;
        t.set_content_state(pdf, ContentState::Indexed);
        t.set_content_state(scan, ContentState::Scanned);
        t.set_content_state(failed, ContentState::Failed);
        t.set_content_state(gone, ContentState::Indexed);
        t.set_content_state(other, ContentState::Indexed);
        let mut dropped = Vec::new();
        t.remove(gone, &mut dropped);
        let changes = t.generation();

        assert_eq!(t.requeue_kind(ContentKind::Pdf), 3);
        assert_eq!(t.pending_content(), [pdf, scan, failed, waiting]);
        assert_eq!(t.content_state(other), ContentState::Indexed);
        assert!(t.generation() > changes);
        // Nothing left to do the second time.
        let changes = t.generation();
        assert_eq!(t.requeue_kind(ContentKind::Pdf), 0);
        assert_eq!(t.generation(), changes);
    }

    #[test]
    fn save_and_load_round_trip() {
        let (mut t, root) = sample();
        let notes = t.find(root, "notes.txt").unwrap();
        t.set_content_state(notes, ContentState::Indexed);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("files.bin");
        t.save(&path).unwrap();

        let mut loaded = FileTable::load(&path).unwrap();
        assert_eq!(loaded.live_count(), t.live_count());
        assert_eq!(scan(&loaded, "resume", true), ["Résumé.docx"]);
        let notes = loaded.find_path(&sep("/data/notes.txt")).unwrap();
        assert_eq!(loaded.content_state(notes), ContentState::Indexed);
        assert_eq!(loaded.kind(notes), Some(ContentKind::Text));
        let root = loaded.dir_index(&sep("/data")).unwrap();
        assert_eq!(loaded.roots(), [root]);
        // Ids continue after the loaded maximum.
        let up = put(&mut loaded, root, "fresh", file(0, 0));
        assert!(loaded.id(up.index) > loaded.id(notes));
    }

    #[test]
    fn load_rejects_corruption() {
        let (t, _) = sample();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("files.bin");
        t.save(&path).unwrap();
        let good = std::fs::read(&path).unwrap();

        let mut flipped = good.clone();
        let mid = flipped.len() / 2;
        flipped[mid] ^= 0xff;
        std::fs::write(&path, &flipped).unwrap();
        assert!(FileTable::load(&path).is_err());

        std::fs::write(&path, &good[..good.len() - 7]).unwrap();
        assert!(FileTable::load(&path).is_err());

        std::fs::write(&path, b"").unwrap();
        assert!(FileTable::load(&path).is_err());

        std::fs::write(&path, &good).unwrap();
        assert!(FileTable::load(&path).is_ok());
    }

    #[test]
    fn file_replaced_by_directory() {
        let (mut t, root) = sample();
        let up = put(&mut t, root, "notes.txt", DIR);
        assert_eq!(up.change, Change::New);
        assert!(t.is_dir(up.index));
        assert!(t.dir_of_entry(up.index).is_some());
        assert_eq!(t.live_count(), 5);
    }

    #[test]
    fn sync_dirs_applies_listing_diffs() {
        let mut t = FileTable::new();
        let root = t.ensure_root(&sep("/r"));
        let mut dropped = Vec::new();
        let file = |size: u64| Meta {
            is_dir: false,
            size,
            mtime: 1,
            kind: Some(ContentKind::Text),
            online: false,
        };
        let dir = Meta {
            is_dir: true,
            size: 0,
            mtime: 1,
            kind: None,
            online: false,
        };
        t.upsert(root, "keep.txt", file(1), &mut dropped);
        t.upsert(root, "gone.txt", file(2), &mut dropped);
        let sub = t.upsert(root, "sub", dir, &mut dropped).index;
        let sub_dir = t.dir_of_entry(sub).unwrap();
        let inner = t.upsert(sub_dir, "inner.txt", file(3), &mut dropped).index;
        t.set_content_state(inner, ContentState::Indexed);
        let inner_id = t.id(inner);
        let old = t.upsert(root, "olddir", dir, &mut dropped).index;
        let old_dir = t.dir_of_entry(old).unwrap();
        let deep = t.upsert(old_dir, "deep.txt", file(4), &mut dropped).index;
        t.set_content_state(deep, ContentState::Indexed);
        let deep_id = t.id(deep);

        // New listing of the root: gone.txt and olddir vanished, new.txt and
        // newdir appeared, keep.txt changed; `sub` is untouched.
        let listing = vec![(
            root,
            vec![
                ("keep.txt".to_string(), file(10)),
                ("new.txt".to_string(), file(5)),
                ("sub".to_string(), dir),
                ("newdir".to_string(), dir),
            ],
        )];
        let new_dirs = t.sync_dirs(&listing, &mut dropped);
        assert_eq!(new_dirs, [sep("/r/newdir")]);
        assert_eq!(dropped, [deep_id]);
        assert!(t.find_path(&sep("/r/gone.txt")).is_none());
        assert!(t.find_path(&sep("/r/olddir")).is_none());
        assert!(t.find_path(&sep("/r/olddir/deep.txt")).is_none());
        assert!(t.find_path(&sep("/r/new.txt")).is_some());
        let keep = t.find_path(&sep("/r/keep.txt")).unwrap();
        assert_eq!(t.size(keep), 10);
        // The untouched sub-directory keeps its content.
        let inner = t.find_path(&sep("/r/sub/inner.txt")).unwrap();
        assert_eq!(t.id(inner), inner_id);
        assert_eq!(t.content_state(inner), ContentState::Indexed);
    }

    #[test]
    fn mark_subtrees_seen_protects_unreadable_directories() {
        let mut t = FileTable::new();
        let root = t.ensure_root(&sep("/r"));
        let mut dropped = Vec::new();
        let dir = Meta {
            is_dir: true,
            size: 0,
            mtime: 1,
            kind: None,
            online: false,
        };
        let file = Meta {
            is_dir: false,
            size: 1,
            mtime: 1,
            kind: None,
            online: false,
        };
        let a = t.upsert(root, "a", dir, &mut dropped).index;
        let a_dir = t.dir_of_entry(a).unwrap();
        let aa = t.upsert(a_dir, "aa", dir, &mut dropped).index;
        let aa_dir = t.dir_of_entry(aa).unwrap();
        t.upsert(aa_dir, "deep.txt", file, &mut dropped);
        let b = t.upsert(root, "ab", dir, &mut dropped).index;
        let b_dir = t.dir_of_entry(b).unwrap();
        t.upsert(b_dir, "other.txt", file, &mut dropped);

        t.begin_scan(root);
        // The scan sees `a` and `ab` in the root but cannot read `a`.
        t.upsert(root, "a", dir, &mut dropped);
        t.upsert(root, "ab", dir, &mut dropped);
        t.mark_subtrees_seen(&[sep("/r/a")]);
        let removed = t.end_scan(root, &mut dropped);
        // Only ab/other.txt (not seen, not protected) is removed.
        assert_eq!(removed, 1);
        assert!(t.find_path(&sep("/r/a/aa/deep.txt")).is_some());
        assert!(t.find_path(&sep("/r/ab/other.txt")).is_none());
        assert_eq!(t.dir_count(), 4);
    }
}
