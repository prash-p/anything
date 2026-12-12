//! What was opened: the files the user chose from the results, and how
//! often and how recently.
//!
//! A search for `bud` matches a hundred names equally well. The one that
//! was opened yesterday, and the day before, is very likely the one that is
//! wanted today, so it is listed first. This module keeps the record that
//! makes that possible and turns it into an addition to the score of a
//! result.
//!
//! Each file has one number, its *weight*: every use adds one, and the
//! weight halves every [`HALF_LIFE_SECS`]. A file opened daily therefore
//! weighs much, one opened once last season next to nothing, and nothing
//! has to be counted or dated beyond that one number and the time it was
//! last brought up to date.
//!
//! The record is kept by path, in a file of its own next to the settings
//! (`opened.json`): it is the user's, not something that can be made again
//! from the disk as the index can. To find the rows of the file table
//! without a lookup by path on every search, each file also remembers the
//! id of its row. An id is only a hint — an index that was built anew gives
//! out the same numbers to other files — so it is believed only when the
//! row it leads to has the path; otherwise the path is looked for in the
//! table ([`Usage::repair`]).

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::table::{split_path, FileTable};

/// A use counts half after this long: thirty days.
pub const HALF_LIFE_SECS: i64 = 30 * 86_400;
/// The most that having been opened adds to a score. For comparison (see
/// `matcher::match_quality`): a name that is the search scores 100, one
/// that begins with it 80, one with a word that begins with it 60.
pub const MAX_BOOST: f32 = 60.0;
/// What one recent use adds: about one step on that scale.
const BOOST_PER_DOUBLING: f32 = 20.0;
/// At most this many files are remembered.
const MAX_ENTRIES: usize = 2000;
/// When there are more, the lightest are dropped until this many are left.
const KEEP_ENTRIES: usize = 1500;
/// A file that weighs less than this is forgotten: a single use, about
/// half a year ago.
const MIN_WEIGHT: f32 = 0.015;
/// The format of the file.
const FORMAT: u32 = 1;

/// One file that was opened.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Used {
    path: String,
    /// The uses, each counted the less the longer ago it was, as of `at`.
    weight: f32,
    /// When it was last used (seconds since 1970).
    at: i64,
    /// The id of its row in the file table, as far as known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<u64>,
}

impl Used {
    fn weight_at(&self, now: i64) -> f32 {
        // A clock that was set back makes nothing heavier.
        let age = now.saturating_sub(self.at).max(0);
        self.weight * 0.5f32.powf(age as f32 / HALF_LIFE_SECS as f32)
    }
}

#[derive(Serialize, Deserialize)]
struct Stored {
    format: u32,
    opened: Vec<Used>,
}

/// Rows of the file table that were opened before, each with what that
/// adds to its score; ascending by row.
pub type UsedRows = Arc<[(u32, f32)]>;

/// What [`Usage::rows`] worked out last, and for what.
struct Resolved {
    generation: u64,
    version: u64,
    /// The hour: weights fade, but not within one.
    hour: i64,
    rows: UsedRows,
}

/// The record of what was opened.
#[derive(Default)]
pub struct Usage {
    entries: Vec<Used>,
    by_path: HashMap<String, usize>,
    /// Changes whenever the record does.
    version: u64,
    resolved: Option<Resolved>,
}

/// What a weight adds to a score.
pub fn boost(weight: f32) -> f32 {
    if weight <= 0.0 || weight.is_nan() {
        return 0.0;
    }
    (BOOST_PER_DOUBLING * (1.0 + weight).log2()).min(MAX_BOOST)
}

impl Usage {
    pub fn new() -> Usage {
        Usage::default()
    }

    /// Read the record. A file that is not there is an empty record; one
    /// that cannot be understood is put aside and is an empty record too.
    pub fn load(file: &Path) -> Usage {
        let text = match std::fs::read_to_string(file) {
            Ok(text) => text,
            Err(e) => {
                if e.kind() != io::ErrorKind::NotFound {
                    log::warn!("cannot read {}: {e}", file.display());
                }
                return Usage::new();
            }
        };
        match serde_json::from_str::<Stored>(&text) {
            Ok(stored) if stored.format == FORMAT => Usage::of(stored.opened),
            Ok(stored) => {
                // Written by a later version: left alone until something
                // is opened, and then replaced.
                log::warn!(
                    "{} has format {}, which this version does not know; starting anew",
                    file.display(),
                    stored.format
                );
                Usage::new()
            }
            Err(e) => {
                log::warn!(
                    "{} cannot be understood ({e}); starting anew",
                    file.display()
                );
                let _ = std::fs::rename(file, file.with_extension("json.bad"));
                Usage::new()
            }
        }
    }

    fn of(entries: Vec<Used>) -> Usage {
        let mut usage = Usage::new();
        for entry in entries {
            // Whatever the file says: one entry for a path, and numbers
            // that can be reckoned with.
            if entry.path.is_empty()
                || !entry.weight.is_finite()
                || entry.weight <= 0.0
                || usage.by_path.contains_key(&entry.path)
            {
                continue;
            }
            usage
                .by_path
                .insert(entry.path.clone(), usage.entries.len());
            usage.entries.push(entry);
        }
        usage
    }

    /// Write the record, in one piece: a reader sees the old file or the
    /// new one.
    pub fn save(&self, file: &Path) -> io::Result<()> {
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let stored = Stored {
            format: FORMAT,
            opened: self.entries.clone(),
        };
        let json = serde_json::to_string(&stored).map_err(io::Error::other)?;
        let tmp = file.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, file)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The file at `path` was used at `now` (seconds since 1970). `id` is
    /// the id of its row in the file table.
    pub fn record(&mut self, path: &str, id: Option<u64>, now: i64) {
        if path.is_empty() {
            return;
        }
        match self.by_path.get(path) {
            Some(&at) => {
                let entry = &mut self.entries[at];
                entry.weight = entry.weight_at(now) + 1.0;
                entry.at = entry.at.max(now);
                if id.is_some() {
                    entry.id = id;
                }
            }
            None => {
                self.by_path.insert(path.to_string(), self.entries.len());
                self.entries.push(Used {
                    path: path.to_string(),
                    weight: 1.0,
                    at: now,
                    id,
                });
            }
        }
        self.changed();
        if self.entries.len() > MAX_ENTRIES {
            self.prune(now, KEEP_ENTRIES);
        }
    }

    /// Forget everything.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.by_path.clear();
        self.changed();
    }

    /// Drop what has faded away, and the lightest of the rest until at
    /// most `keep` are left.
    pub fn prune(&mut self, now: i64, keep: usize) {
        let before = self.entries.len();
        self.entries
            .retain(|entry| entry.weight_at(now) >= MIN_WEIGHT);
        if self.entries.len() > keep {
            self.entries
                .sort_by(|a, b| b.weight_at(now).total_cmp(&a.weight_at(now)));
            self.entries.truncate(keep);
        }
        if self.entries.len() != before {
            self.by_path = self
                .entries
                .iter()
                .enumerate()
                .map(|(at, entry)| (entry.path.clone(), at))
                .collect();
            self.changed();
        }
    }

    fn changed(&mut self) {
        self.version = self.version.wrapping_add(1);
        self.resolved = None;
    }

    /// The table was replaced by another one: what was worked out for the
    /// old one holds no longer.
    pub fn table_replaced(&mut self) {
        self.resolved = None;
    }

    /// The row an entry's id leads to, if that row is the entry's file.
    fn row_of(entry: &Used, table: &FileTable) -> Option<u32> {
        let row = table.index_of_id(entry.id?)?;
        let (dir, name) = split_path(&entry.path)?;
        (table.name(row) == name && table.dir_path(row) == dir).then_some(row)
    }

    /// The rows of `table` that were opened before, with what that adds to
    /// their scores at `now`. Worked out once for each state of the table
    /// and of the record.
    pub fn rows(&mut self, table: &FileTable, now: i64) -> UsedRows {
        let (generation, hour) = (table.generation(), now.div_euclid(3600));
        if let Some(resolved) = &self.resolved {
            if resolved.generation == generation
                && resolved.version == self.version
                && resolved.hour == hour
            {
                return resolved.rows.clone();
            }
        }
        let mut rows: Vec<(u32, f32)> = self
            .entries
            .iter()
            .filter_map(|entry| {
                let boost = boost(entry.weight_at(now));
                (boost > 0.0)
                    .then(|| Usage::row_of(entry, table))
                    .flatten()
                    .map(|row| (row, boost))
            })
            .collect();
        rows.sort_unstable_by_key(|(row, _)| *row);
        // Two entries cannot lead to one row: a row has one path.
        let rows: UsedRows = rows.into();
        self.resolved = Some(Resolved {
            generation,
            version: self.version,
            hour,
            rows: rows.clone(),
        });
        rows
    }

    /// Is there an entry whose row is not known, or no longer right?
    pub fn has_strays(&self, table: &FileTable) -> bool {
        self.entries
            .iter()
            .any(|entry| Usage::row_of(entry, table).is_none())
    }

    /// Look in the table for the files whose rows are not known: after the
    /// index was built anew, the ids are others. One pass over the table,
    /// and only when there is something to look for. Returns how many were
    /// found.
    pub fn repair(&mut self, table: &FileTable) -> usize {
        // By name first: names are at hand for every row, paths have to be
        // put together.
        let mut wanted: HashMap<&str, Vec<usize>> = HashMap::new();
        for (at, entry) in self.entries.iter().enumerate() {
            if Usage::row_of(entry, table).is_some() {
                continue;
            }
            if let Some((_, name)) = split_path(&entry.path) {
                wanted.entry(name).or_default().push(at);
            }
        }
        if wanted.is_empty() {
            return 0;
        }
        let mut found: Vec<(usize, u64)> = Vec::new();
        for row in 0..table.len() as u32 {
            if !table.is_live(row) {
                continue;
            }
            let Some(candidates) = wanted.get(table.name(row)) else {
                continue;
            };
            for &at in candidates {
                let dir = split_path(&self.entries[at].path).map(|(dir, _)| dir);
                if dir == Some(table.dir_path(row)) {
                    found.push((at, table.id(row)));
                }
            }
        }
        drop(wanted);
        for &(at, id) in &found {
            self.entries[at].id = Some(id);
        }
        if !found.is_empty() {
            self.changed();
        }
        found.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::Meta;

    const DAY: i64 = 86_400;
    const NOW: i64 = 1_800_000_000;

    fn sep(s: &str) -> String {
        s.replace('/', std::path::MAIN_SEPARATOR_STR)
    }

    /// A table with the files `names` in `/r/docs`.
    fn table_of(names: &[&str]) -> FileTable {
        let mut table = FileTable::new();
        let root = table.ensure_root(&sep("/r"));
        let mut dropped = Vec::new();
        let folder = Meta {
            is_dir: true,
            size: 0,
            mtime: 0,
            kind: None,
            online: false,
        };
        let docs = table.upsert(root, "docs", folder, &mut dropped).index;
        let docs = table.dir_of_entry(docs).unwrap();
        for name in names {
            let file = Meta {
                is_dir: false,
                size: 1,
                mtime: 0,
                kind: None,
                online: false,
            };
            table.upsert(docs, name, file, &mut dropped);
        }
        table
    }

    fn row(table: &mut FileTable, name: &str) -> u32 {
        table.find_path(&sep(&format!("/r/docs/{name}"))).unwrap()
    }

    fn path(name: &str) -> String {
        sep(&format!("/r/docs/{name}"))
    }

    #[test]
    fn a_use_counts_half_after_the_half_life() {
        let mut usage = Usage::new();
        usage.record("/a", None, NOW);
        let entry = &usage.entries[0];
        assert_eq!(entry.weight_at(NOW), 1.0);
        assert!((entry.weight_at(NOW + HALF_LIFE_SECS) - 0.5).abs() < 1e-6);
        assert!((entry.weight_at(NOW + 2 * HALF_LIFE_SECS) - 0.25).abs() < 1e-6);
        // A clock that was set back.
        assert_eq!(entry.weight_at(NOW - 5 * DAY), 1.0);
    }

    #[test]
    fn uses_add_up_and_fade() {
        let mut usage = Usage::new();
        usage.record("/a", None, NOW);
        usage.record("/a", None, NOW + HALF_LIFE_SECS);
        assert_eq!(usage.len(), 1);
        let entry = &usage.entries[0];
        assert!((entry.weight_at(NOW + HALF_LIFE_SECS) - 1.5).abs() < 1e-6);
        assert_eq!(entry.at, NOW + HALF_LIFE_SECS);
        // A use dated before the last one adds to it and does not move the
        // date back.
        usage.record("/a", None, NOW);
        assert_eq!(usage.entries[0].at, NOW + HALF_LIFE_SECS);
        assert!((usage.entries[0].weight - 2.5).abs() < 1e-6);
    }

    #[test]
    fn the_boost_grows_with_use_and_has_a_ceiling() {
        assert_eq!(boost(0.0), 0.0);
        assert_eq!(boost(-1.0), 0.0);
        assert_eq!(boost(f32::NAN), 0.0);
        assert!((boost(1.0) - 20.0).abs() < 1e-4);
        assert!((boost(3.0) - 40.0).abs() < 1e-4);
        assert!(boost(0.5) < boost(1.0) && boost(1.0) < boost(2.0));
        assert_eq!(boost(7.0), MAX_BOOST);
        assert_eq!(boost(1e9), MAX_BOOST);
        assert_eq!(boost(f32::INFINITY), MAX_BOOST);
    }

    #[test]
    fn rows_are_found_by_their_ids() {
        let mut table = table_of(&["a.txt", "b.txt", "c.txt"]);
        let (a, c) = (row(&mut table, "a.txt"), row(&mut table, "c.txt"));
        let mut usage = Usage::new();
        usage.record(&path("c.txt"), Some(table.id(c)), NOW);
        usage.record(&path("a.txt"), Some(table.id(a)), NOW);
        usage.record(&path("a.txt"), Some(table.id(a)), NOW);
        let rows = usage.rows(&table, NOW);
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].0, rows[1].0), (a, c));
        assert!(rows[0].1 > rows[1].1);
        assert!((rows[1].1 - 20.0).abs() < 1e-4);
    }

    #[test]
    fn an_id_that_leads_to_another_file_is_not_believed() {
        let mut table = table_of(&["a.txt", "b.txt"]);
        let b = row(&mut table, "b.txt");
        let mut usage = Usage::new();
        // The id of b, as an index built anew might have given it.
        usage.record(&path("a.txt"), Some(table.id(b)), NOW);
        assert!(usage.rows(&table, NOW).is_empty());
        assert!(usage.has_strays(&table));
        assert_eq!(usage.repair(&table), 1);
        assert!(!usage.has_strays(&table));
        let a = row(&mut table, "a.txt");
        assert_eq!(usage.rows(&table, NOW)[0].0, a);
    }

    #[test]
    fn repair_finds_files_by_path_and_leaves_the_rest() {
        let mut table = table_of(&["a.txt", "b.txt"]);
        let mut usage = Usage::new();
        usage.record(&path("a.txt"), None, NOW);
        usage.record(&path("gone.txt"), None, NOW);
        // The same name in another folder is another file.
        usage.record(&sep("/r/other/b.txt"), None, NOW);
        usage.record("not a path", None, NOW);
        assert_eq!(usage.repair(&table), 1);
        let a = row(&mut table, "a.txt");
        let rows = usage.rows(&table, NOW);
        assert_eq!(rows.iter().map(|r| r.0).collect::<Vec<_>>(), [a]);
        // Nothing new to find: nothing changes.
        let version = usage.version;
        assert_eq!(usage.repair(&table), 0);
        assert_eq!(usage.version, version);
        assert!(usage.has_strays(&table));
    }

    #[test]
    fn a_file_that_was_deleted_adds_nothing() {
        let mut table = table_of(&["a.txt", "b.txt"]);
        let a = row(&mut table, "a.txt");
        let mut usage = Usage::new();
        usage.record(&path("a.txt"), Some(table.id(a)), NOW);
        assert_eq!(usage.rows(&table, NOW).len(), 1);
        let mut dropped = Vec::new();
        table.remove(a, &mut dropped);
        assert!(usage.rows(&table, NOW).is_empty());
    }

    #[test]
    fn rows_follow_the_table_and_the_record() {
        let mut table = table_of(&["a.txt", "b.txt"]);
        let (a, b) = (row(&mut table, "a.txt"), row(&mut table, "b.txt"));
        let mut usage = Usage::new();
        usage.record(&path("a.txt"), Some(table.id(a)), NOW);
        let first = usage.rows(&table, NOW);
        // Asked again, the same list is handed out.
        assert!(Arc::ptr_eq(&first, &usage.rows(&table, NOW + 60)));
        // Another hour: the weights have faded a little.
        assert!(!Arc::ptr_eq(&first, &usage.rows(&table, NOW + 3600)));
        let second = usage.rows(&table, NOW);
        usage.record(&path("b.txt"), Some(table.id(b)), NOW);
        let third = usage.rows(&table, NOW);
        assert!(!Arc::ptr_eq(&second, &third));
        assert_eq!(third.len(), 2);
        // The table changes: rows are looked up again.
        let mut dropped = Vec::new();
        table.remove(b, &mut dropped);
        assert_eq!(usage.rows(&table, NOW).len(), 1);
    }

    #[test]
    fn old_uses_fade_away_and_the_lightest_go_first() {
        let mut usage = Usage::new();
        usage.record("/old", None, NOW - 400 * DAY);
        usage.record("/recent", None, NOW - DAY);
        usage.record("/often", None, NOW - 2 * DAY);
        usage.record("/often", None, NOW - DAY);
        usage.prune(NOW, 10);
        assert_eq!(usage.len(), 2);
        assert!(!usage.by_path.contains_key("/old"));
        usage.prune(NOW, 1);
        assert_eq!(usage.len(), 1);
        assert_eq!(usage.by_path.get("/often"), Some(&0));
        // The record still works after entries moved.
        usage.record("/often", None, NOW);
        assert_eq!(usage.len(), 1);
    }

    #[test]
    fn the_record_does_not_grow_without_end() {
        let mut usage = Usage::new();
        for i in 0..MAX_ENTRIES + 1 {
            usage.record(&format!("/file{i}"), None, NOW + i as i64);
        }
        assert_eq!(usage.len(), KEEP_ENTRIES);
        // The ones used last are the ones kept.
        assert!(usage.by_path.contains_key(&format!("/file{MAX_ENTRIES}")));
        assert!(!usage.by_path.contains_key("/file0"));
        for (path, &at) in &usage.by_path {
            assert_eq!(&usage.entries[at].path, path);
        }
    }

    #[test]
    fn the_record_survives_being_saved() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("deep").join("opened.json");
        assert!(Usage::load(&file).is_empty());
        let mut usage = Usage::new();
        usage.record("/a b/ä.txt", Some(7), NOW);
        usage.record("/a b/ä.txt", Some(7), NOW + DAY);
        usage.record("/c", None, NOW);
        usage.save(&file).unwrap();
        let read = Usage::load(&file);
        assert_eq!(read.entries, usage.entries);
        assert_eq!(read.by_path, usage.by_path);
        assert!(!file.with_extension("json.tmp").exists());
        usage.clear();
        usage.save(&file).unwrap();
        assert!(Usage::load(&file).is_empty());
    }

    #[test]
    fn a_file_that_cannot_be_understood_is_put_aside() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("opened.json");
        std::fs::write(&file, "{ not json").unwrap();
        assert!(Usage::load(&file).is_empty());
        assert!(!file.exists());
        assert!(tmp.path().join("opened.json.bad").exists());

        // From a later version: not understood, and not thrown away.
        std::fs::write(&file, r#"{"format": 99, "opened": []}"#).unwrap();
        assert!(Usage::load(&file).is_empty());
        assert!(file.exists());

        // Entries that make no sense are passed over.
        std::fs::write(
            &file,
            r#"{"format": 1, "opened": [
                {"path": "/a", "weight": 2.0, "at": 5},
                {"path": "/a", "weight": 1.0, "at": 6},
                {"path": "", "weight": 1.0, "at": 6},
                {"path": "/b", "weight": -1.0, "at": 6},
                {"path": "/c", "weight": 1.0, "at": 6, "id": 3}
            ]}"#,
        )
        .unwrap();
        let usage = Usage::load(&file);
        assert_eq!(usage.len(), 2);
        assert_eq!(usage.entries[0].weight, 2.0);
        assert_eq!(usage.entries[1].id, Some(3));
    }
}
