use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
use std::path::Path;

use crossbeam_channel::unbounded;

use super::*;
use crate::filetypes::ContentKind;

// -- building records by hand ------------------------------------------------

const RECORD: usize = 1024;
/// What stands at the end of every sector of a record made here.
const CHECK: [u8; 2] = [0xEF, 0xBE];

const WIN32: u8 = 1;
const DOS: u8 = 2;
const DIRECTORY: u16 = RECORD_IN_USE | RECORD_IS_DIRECTORY;
const FILE: u16 = RECORD_IN_USE;

fn put16(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn put32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn put64(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

fn reference(record: u32, sequence: u16) -> u64 {
    record as u64 | (sequence as u64) << 48
}

/// A record of the file table under construction.
struct Record {
    bytes: Vec<u8>,
    at: usize,
}

impl Record {
    fn new(flags: u16, sequence: u16, base: u64) -> Record {
        let mut bytes = vec![0u8; RECORD];
        bytes[..4].copy_from_slice(b"FILE");
        put16(&mut bytes, 4, 0x30);
        put16(&mut bytes, 6, (RECORD / SECTOR + 1) as u16);
        put16(&mut bytes, 0x10, sequence);
        put16(&mut bytes, 0x12, 1);
        put16(&mut bytes, 0x14, 0x38);
        put16(&mut bytes, 0x16, flags);
        put32(&mut bytes, 0x1C, RECORD as u32);
        put64(&mut bytes, 0x20, base);
        Record { bytes, at: 0x38 }
    }

    /// An attribute whose value is in the record.
    fn resident(mut self, kind: u32, name_units: u8, value: &[u8]) -> Record {
        let value_at = (0x18 + name_units as usize * 2 + 7) & !7;
        let length = (value_at + value.len() + 7) & !7;
        let a = self.at;
        put32(&mut self.bytes, a, kind);
        put32(&mut self.bytes, a + 4, length as u32);
        self.bytes[a + 8] = 0;
        self.bytes[a + 9] = name_units;
        put16(&mut self.bytes, a + 0x0A, 0x18);
        put32(&mut self.bytes, a + 0x10, value.len() as u32);
        put16(&mut self.bytes, a + 0x14, value_at as u16);
        self.bytes[a + value_at..a + value_at + value.len()].copy_from_slice(value);
        self.at += length;
        self
    }

    /// An attribute whose value is in clusters of its own.
    fn outside(
        mut self,
        kind: u32,
        name_units: u8,
        first_vcn: u64,
        runs: &[u8],
        real: u64,
        initialized: u64,
    ) -> Record {
        let runs_at = (0x40 + name_units as usize * 2 + 7) & !7;
        let length = (runs_at + runs.len() + 1 + 7) & !7;
        let a = self.at;
        put32(&mut self.bytes, a, kind);
        put32(&mut self.bytes, a + 4, length as u32);
        self.bytes[a + 8] = 1;
        self.bytes[a + 9] = name_units;
        put16(&mut self.bytes, a + 0x0A, 0x40);
        put64(&mut self.bytes, a + 0x10, first_vcn);
        put16(&mut self.bytes, a + 0x20, runs_at as u16);
        put64(&mut self.bytes, a + 0x28, real);
        put64(&mut self.bytes, a + 0x30, real);
        put64(&mut self.bytes, a + 0x38, initialized);
        self.bytes[a + runs_at..a + runs_at + runs.len()].copy_from_slice(runs);
        self.at += length;
        self
    }

    fn described(self, modified: u64, attributes: u32) -> Record {
        let mut value = vec![0u8; 0x48];
        put64(&mut value, 0x08, modified);
        put32(&mut value, 0x20, attributes);
        self.resident(STANDARD_INFORMATION, 0, &value)
    }

    fn named(self, parent: u64, name: &str, namespace: u8) -> Record {
        let units: Vec<u16> = name.encode_utf16().collect();
        self.named_in_units(parent, &units, namespace)
    }

    fn named_in_units(self, parent: u64, units: &[u16], namespace: u8) -> Record {
        let mut value = vec![0u8; 0x42 + units.len() * 2];
        put64(&mut value, 0, parent);
        value[0x40] = units.len() as u8;
        value[0x41] = namespace;
        for (index, unit) in units.iter().enumerate() {
            put16(&mut value, 0x42 + index * 2, *unit);
        }
        self.resident(FILE_NAME, 0, &value)
    }

    fn holding(self, data: &[u8]) -> Record {
        self.resident(DATA, 0, data)
    }

    fn pointing(self, tag: u32) -> Record {
        let mut value = vec![0u8; 16];
        put32(&mut value, 0, tag);
        self.resident(REPARSE_POINT, 0, &value)
    }

    /// As the record lies on a volume: the end of every sector replaced by
    /// the check number, what was there kept at the front.
    fn finish(mut self) -> Vec<u8> {
        let at = self.at;
        put32(&mut self.bytes, at, END_OF_ATTRIBUTES);
        put32(&mut self.bytes, 0x18, (at + 8) as u32);
        self.bytes[0x30..0x32].copy_from_slice(&CHECK);
        for sector in 1..=RECORD / SECTOR {
            let end = sector * SECTOR - 2;
            let kept = 0x30 + sector * 2;
            self.bytes.copy_within(end..end + 2, kept);
            self.bytes[end..end + 2].copy_from_slice(&CHECK);
        }
        self.bytes
    }
}

/// A date of the table: so many seconds after the beginning of 2001.
fn date(seconds: u64) -> u64 {
    126_227_808_000_000_000 + seconds * 10_000_000
}

fn date_ns(seconds: u64) -> i64 {
    978_307_200_000_000_000 + seconds as i64 * 1_000_000_000
}

const ROOT_REFERENCE: u64 = ROOT as u64 | 5 << 48;

fn root_record() -> Vec<u8> {
    Record::new(DIRECTORY, 5, 0)
        .described(date(1), 0x06)
        .named(ROOT_REFERENCE, ".", 3)
        .finish()
}

/// The entries of a folder: name -> (record, folder?, size, special?).
fn entries(snapshot: &Snapshot, dir: u32) -> BTreeMap<String, (u32, bool, u64, bool)> {
    snapshot
        .children(dir)
        .map(|entry| {
            (
                entry.name.to_string(),
                (entry.record, entry.is_dir, entry.size, entry.special),
            )
        })
        .collect()
}

fn snapshot_of(records: Vec<(u32, Vec<u8>)>) -> Snapshot {
    let mut snapshot = Snapshot::of(64);
    for (number, mut record) in records {
        assert!(snapshot.take(number, &mut record), "record {number}");
    }
    snapshot.finish();
    snapshot
}

// -- the pieces ----------------------------------------------------------------

fn boot_sector(sector: u16, per_cluster: u8, table_cluster: u64, record_code: i8) -> Vec<u8> {
    let mut boot = vec![0u8; 512];
    boot[3..11].copy_from_slice(b"NTFS    ");
    put16(&mut boot, 0x0B, sector);
    boot[0x0D] = per_cluster;
    put64(&mut boot, 0x30, table_cluster);
    boot[0x40] = record_code as u8;
    boot
}

#[test]
fn the_first_sector_says_how_the_volume_is_laid_out() {
    // The usual: clusters of 4096 bytes, records of 1024.
    let geometry = Geometry::parse(&boot_sector(512, 8, 786_432, -10)).unwrap();
    assert_eq!(
        geometry,
        Geometry {
            cluster: 4096,
            record: 1024,
            table: 786_432 * 4096,
        }
    );
    // Disks with sectors of 4096 bytes; records counted in clusters.
    let geometry = Geometry::parse(&boot_sector(4096, 1, 4, 1)).unwrap();
    assert_eq!((geometry.cluster, geometry.record), (4096, 4096));
    // Clusters larger than 128 sectors are written as a power of two: 2 MiB.
    let geometry = Geometry::parse(&boot_sector(512, 0xF4, 2, -10)).unwrap();
    assert_eq!(geometry.cluster, 2 << 20);
    // Clusters smaller than a record.
    let geometry = Geometry::parse(&boot_sector(512, 1, 32, -10)).unwrap();
    assert_eq!((geometry.cluster, geometry.record), (512, 1024));
}

#[test]
fn what_is_no_ntfs_volume_is_refused() {
    let good = boot_sector(512, 8, 4, -10);
    assert!(Geometry::parse(&good).is_ok());
    let spoil = |change: &dyn Fn(&mut Vec<u8>)| {
        let mut boot = good.clone();
        change(&mut boot);
        Geometry::parse(&boot).is_err()
    };
    assert!(spoil(&|boot| boot[3..11].copy_from_slice(b"EXFAT   ")));
    assert!(spoil(&|boot| boot[3..11].copy_from_slice(b"MSDOS5.0")));
    assert!(spoil(&|boot| put16(boot, 0x0B, 0)));
    assert!(spoil(&|boot| put16(boot, 0x0B, 513)));
    assert!(spoil(&|boot| put16(boot, 0x0B, 8192)));
    assert!(spoil(&|boot| boot[0x0D] = 0));
    assert!(spoil(&|boot| boot[0x0D] = 3 * 43));
    assert!(spoil(&|boot| boot[0x0D] = 0x80 + 1));
    assert!(spoil(&|boot| boot[0x40] = 0));
    assert!(spoil(&|boot| boot[0x40] = (-40i8) as u8));
    assert!(spoil(&|boot| boot[0x40] = (-8i8) as u8));
    assert!(spoil(&|boot| boot[0x40] = 100));
    assert!(spoil(&|boot| put64(boot, 0x30, 0)));
    assert!(spoil(&|boot| put64(boot, 0x30, u64::MAX)));
    assert!(spoil(&|boot| boot.truncate(100)));
    assert!(Geometry::parse(&[]).is_err());
    assert!(Geometry::parse(&[0u8; 512]).is_err());
}

#[test]
fn the_ends_of_the_sectors_are_put_back() {
    // A name long enough to lie across the end of the first sector.
    let name = "a name that is long enough to cross the end of a sector ".repeat(4);
    let name = &name[..200];
    let mut record = Record::new(FILE, 1, 0)
        .described(date(7), 0x20)
        .named(ROOT_REFERENCE, name, WIN32)
        .finish();
    assert_eq!(record[510..512], CHECK);
    assert_eq!(record[1022..1024], CHECK);
    let mut snapshot = Snapshot::of(64);
    assert!(snapshot.take(ROOT, &mut root_record()));
    assert!(snapshot.take(30, &mut record.clone()));
    snapshot.finish();
    assert_eq!(
        entries(&snapshot, ROOT).keys().collect::<Vec<_>>(),
        vec![name]
    );

    // Written only in part: the second sector is still the old one.
    record[1022] ^= 0xFF;
    assert!(!fix_up(&mut record.clone()));
    let mut snapshot = Snapshot::of(64);
    assert!(!snapshot.take(30, &mut record.clone()));
    assert_eq!(snapshot.len(), 0);
    // A record beyond the end of the table is no record.
    record[1022] ^= 0xFF;
    assert!(snapshot.take(64, &mut record.clone()));
    assert_eq!(snapshot.len(), 0);
}

#[test]
fn records_that_make_no_sense_are_not_believed() {
    let good = Record::new(FILE, 1, 0)
        .described(date(7), 0x20)
        .named(ROOT_REFERENCE, "good.txt", WIN32)
        .finish();
    assert!(fix_up(&mut good.clone()));
    let spoiled = |change: &dyn Fn(&mut Vec<u8>)| {
        let mut record = good.clone();
        change(&mut record);
        !fix_up(&mut record)
    };
    // The numbers that say where the check is kept.
    assert!(spoiled(&|record| put16(record, 4, 0)));
    assert!(spoiled(&|record| put16(record, 4, 0xFFFF)));
    assert!(spoiled(&|record| put16(record, 4, 508)));
    assert!(spoiled(&|record| put16(record, 6, 0)));
    assert!(spoiled(&|record| put16(record, 6, 1)));
    assert!(spoiled(&|record| put16(record, 6, 4)));
    assert!(spoiled(&|record| put16(record, 6, 0xFFFF)));
    assert!(spoiled(&|record| record.truncate(600)));
    assert!(!fix_up(&mut []));

    // Whatever stands in a record, reading it must come to an end without
    // reaching beyond it, and without taking memory for what it claims.
    let mut snapshot = Snapshot::of(64);
    for at in 0..0x200 {
        for value in [0x00, 0x01, 0x7F, 0x80, 0xFF] {
            let mut record = good.clone();
            assert!(fix_up(&mut record));
            record[at] = value;
            // Protect it again, so that it is taken in.
            let mut record = protect(record);
            snapshot.take(40, &mut record);
            for attribute in attributes(&record) {
                let _ = (attribute.value(), attribute.runs(), attribute.real_size());
            }
        }
    }
    snapshot.finish();
    assert!(snapshot.nodes.len() <= 64);
    for entry in snapshot.children(ROOT) {
        assert!(entry.name.len() <= 255 * 3);
    }
}

/// Apply the protection of the sector ends to a record that is plain.
fn protect(mut record: Vec<u8>) -> Vec<u8> {
    let Some(offset) = u16_at(&record, 4).map(|offset| offset as usize) else {
        return record;
    };
    if offset + 6 > 510 {
        return record;
    }
    record[offset..offset + 2].copy_from_slice(&CHECK);
    for sector in 1..=RECORD / SECTOR {
        let end = sector * SECTOR - 2;
        let kept = offset + sector * 2;
        record.copy_within(end..end + 2, kept);
        record[end..end + 2].copy_from_slice(&CHECK);
    }
    record
}

#[test]
fn runs_of_clusters() {
    let run = |lcn: Option<u64>, clusters: u64| Run { lcn, clusters };
    // 0x18 clusters at 0x5634.
    assert_eq!(
        decode_runs(&[0x21, 0x18, 0x34, 0x56, 0x00]),
        Some(vec![run(Some(0x5634), 0x18)])
    );
    // The second lies before the first: its place is a negative number.
    assert_eq!(
        decode_runs(&[0x21, 0x10, 0x00, 0x10, 0x11, 0x08, 0xF0, 0x00]),
        Some(vec![
            run(Some(0x1000), 0x10),
            run(Some(0x1000 - 0x10), 0x08)
        ])
    );
    // A hole between two stretches; the second counts from the first.
    assert_eq!(
        decode_runs(&[0x11, 0x04, 0x20, 0x01, 0x30, 0x11, 0x02, 0x10, 0x00]),
        Some(vec![
            run(Some(0x20), 4),
            run(None, 0x30),
            run(Some(0x30), 2)
        ])
    );
    // Numbers as long as they get.
    assert_eq!(
        decode_runs(&[0x84, 0x00, 0x00, 0x01, 0x00, 1, 0, 0, 0, 0, 0, 0, 0x10, 0x00]),
        Some(vec![run(Some(0x1000_0000_0000_0001), 0x1_0000)])
    );
    assert_eq!(decode_runs(&[0x00]), Some(vec![]));
    // Cut off, without an end, of no length, before the volume begins.
    assert_eq!(decode_runs(&[]), None);
    assert_eq!(decode_runs(&[0x21, 0x18, 0x34]), None);
    assert_eq!(decode_runs(&[0x21, 0x18, 0x34, 0x56]), None);
    assert_eq!(decode_runs(&[0x20, 0x34, 0x56, 0x00]), None);
    assert_eq!(decode_runs(&[0x11, 0x00, 0x20, 0x00]), None);
    assert_eq!(decode_runs(&[0x11, 0x04, 0xF0, 0x00]), None);
    assert_eq!(
        decode_runs(&[0x91, 0x04, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00]),
        None
    );
}

#[test]
fn dates_of_the_table() {
    assert_eq!(filetime_to_unix_ns(116_444_736_000_000_000), 0);
    assert_eq!(filetime_to_unix_ns(116_444_736_000_000_001), 100);
    assert_eq!(filetime_to_unix_ns(date(0)), date_ns(0));
    // Earlier and later than can be said: the first and the last moment
    // that can, as for the dates the walk gets.
    assert_eq!(filetime_to_unix_ns(0), i64::MIN);
    assert_eq!(filetime_to_unix_ns(u64::MAX), i64::MAX);
}

// -- what a snapshot makes of records -----------------------------------------

fn a_small_volume() -> Snapshot {
    let folder = reference(21, 3);
    snapshot_of(vec![
        (ROOT, root_record()),
        // The volume's own files are in the root folder too.
        (
            11,
            Record::new(DIRECTORY, 11, 0)
                .described(date(1), 0x06)
                .named(ROOT_REFERENCE, "$Extend", 3)
                .finish(),
        ),
        // A file with a name for old programs beside its own.
        (
            20,
            Record::new(FILE, 1, 0)
                .described(date(100), 0x20)
                .named(ROOT_REFERENCE, "REPORT~1.TXT", DOS)
                .named(ROOT_REFERENCE, "report 2024.txt", WIN32)
                .holding(b"hello world")
                .finish(),
        ),
        (
            21,
            Record::new(DIRECTORY, 3, 0)
                .described(date(200), 0x10)
                .named(ROOT_REFERENCE, "Folder", 3)
                .finish(),
        ),
        // A large file; one of its names is in a further record, which
        // comes before its own.
        (
            19,
            Record::new(FILE, 1, reference(22, 8))
                .named(ROOT_REFERENCE, "a second name.bin", WIN32)
                .finish(),
        ),
        (
            22,
            Record::new(FILE, 8, 0)
                .described(date(300), 0x20)
                .named(folder, "large.bin", WIN32)
                .outside(DATA, 0, 0, &[0x21, 0x40, 0x00, 0x10], 123_456, 123_456)
                .resident(DATA, 4, b"a stream of its own, which is not the file")
                .finish(),
        ),
        // Deleted: the record still says what it was.
        (
            23,
            Record::new(0, 4, 0)
                .described(date(300), 0x20)
                .named(folder, "deleted.txt", WIN32)
                .finish(),
        ),
        // In the folder that had record 21 before the one that has it now.
        (
            24,
            Record::new(FILE, 1, 0)
                .described(date(300), 0x20)
                .named(reference(21, 2), "of the folder before.txt", WIN32)
                .finish(),
        ),
        // Kept compressed by Windows: an ordinary file all the same.
        (
            25,
            Record::new(FILE, 1, 0)
                .described(date(400), 0x20 | ATTRIBUTE_REPARSE_POINT)
                .named(folder, "compressed.dll", WIN32)
                .outside(DATA, 0, 0, &[0x01, 0x10], 60_000, 60_000)
                .pointing(REPARSE_TAG_WOF)
                .finish(),
        ),
        // A link, and a folder that is one.
        (
            26,
            Record::new(FILE, 1, 0)
                .described(date(400), 0x20 | ATTRIBUTE_REPARSE_POINT)
                .named(folder, "link.txt", WIN32)
                .pointing(0xA000_000C)
                .finish(),
        ),
        (
            27,
            Record::new(DIRECTORY, 1, 0)
                .described(date(400), 0x10 | ATTRIBUTE_REPARSE_POINT)
                .named(folder, "Junction", WIN32)
                .pointing(0xA000_0003)
                .finish(),
        ),
        // A name that is no text: half of a pair.
        (
            28,
            Record::new(FILE, 1, 0)
                .described(date(400), 0x20)
                .named_in_units(folder, &[0x0061, 0xD800, 0x0062], WIN32)
                .finish(),
        ),
        // A name beyond the basic plane, and an empty file.
        (
            29,
            Record::new(FILE, 1, 0)
                .described(date(500), 0x20)
                .named(folder, "party \u{1F389}.txt", WIN32)
                .holding(b"")
                .finish(),
        ),
        // Without dates: not yet a file.
        (
            30,
            Record::new(FILE, 1, 0)
                .named(folder, "half made.txt", WIN32)
                .finish(),
        ),
    ])
}

#[test]
fn a_snapshot_knows_what_is_in_a_folder() {
    let snapshot = a_small_volume();
    assert_eq!(
        entries(&snapshot, ROOT),
        BTreeMap::from([
            ("Folder".to_string(), (21, true, 0, false)),
            ("a second name.bin".to_string(), (22, false, 123_456, false)),
            ("report 2024.txt".to_string(), (20, false, 11, false)),
        ])
    );
    assert_eq!(
        entries(&snapshot, 21),
        BTreeMap::from([
            ("Junction".to_string(), (27, true, 0, true)),
            ("compressed.dll".to_string(), (25, false, 60_000, false)),
            ("large.bin".to_string(), (22, false, 123_456, false)),
            ("link.txt".to_string(), (26, false, 0, true)),
            ("party \u{1F389}.txt".to_string(), (29, false, 0, false)),
        ])
    );
    let report = snapshot.children(ROOT).find(|e| e.record == 20).unwrap();
    assert_eq!(report.mtime, date_ns(100));
    assert_eq!(report.attributes, 0x20);
    // Files are no folders, and what is no record has nothing in it.
    assert_eq!(snapshot.children(20).count(), 0);
    assert_eq!(snapshot.children(23).count(), 0);
    assert_eq!(snapshot.children(4000).count(), 0);
    assert_eq!(snapshot.children(u32::MAX).count(), 0);
    // The root, its own file, and what is in use of the rest.
    assert_eq!(snapshot.len(), 12);
    assert!(!snapshot.is_empty());
    assert!(Snapshot::default().is_empty());
}

#[test]
fn folders_are_found_by_their_names() {
    let snapshot = a_small_volume();
    assert_eq!(snapshot.find_dir([]), Some(ROOT));
    assert_eq!(snapshot.find_dir(["Folder"]), Some(21));
    // As Windows compares names.
    assert_eq!(snapshot.find_dir(["FOLDER"]), Some(21));
    assert_eq!(snapshot.find_dir(["folder"]), Some(21));
    assert_eq!(snapshot.find_dir(["Nowhere"]), None);
    assert_eq!(snapshot.find_dir(["Folder", "Nowhere"]), None);
    // A file is no folder, and what is behind a link is somewhere else.
    assert_eq!(snapshot.find_dir(["report 2024.txt"]), None);
    assert_eq!(snapshot.find_dir(["Folder", "Junction"]), None);
    assert_eq!(snapshot.find_dir(["$Extend"]), None);
}

// -- whole volumes, made by hand ----------------------------------------------

const CLUSTER: usize = 1024;

/// A volume whose file table is in three pieces, the second and third of
/// which are listed in further records of the table: what Windows does
/// when a table has grown in very many steps.
struct Pieces {
    image: Vec<u8>,
}

/// Where the pieces of the table lie, in clusters, and how many records
/// each holds.
const PIECES: [(usize, usize); 3] = [(4, 24), (40, 8), (60, 8)];
const LIST_CLUSTER: usize = 52;

impl Pieces {
    fn new(list_outside: bool) -> Pieces {
        let mut image = vec![0u8; 80 * CLUSTER];
        image[..512].copy_from_slice(&boot_sector(512, 2, PIECES[0].0 as u64, -10));
        let mut volume = Pieces { image };

        // The list of the pieces: which record says where each lies.
        let mut list = Vec::new();
        for (kind, vcn, holder) in [
            (STANDARD_INFORMATION, 0u64, 0u32),
            (DATA, 0, 0),
            (DATA, 24, 16),
            (DATA, 32, 17),
        ] {
            let mut entry = vec![0u8; 0x20];
            put32(&mut entry, 0, kind);
            put16(&mut entry, 4, 0x20);
            entry[7] = 0x1A;
            put64(&mut entry, 8, vcn);
            put64(&mut entry, 0x10, reference(holder, 1));
            list.extend_from_slice(&entry);
        }
        let size = 40 * RECORD as u64;
        let table = Record::new(FILE, 1, 0).described(date(1), 0x06);
        let table = if list_outside {
            let at = LIST_CLUSTER * CLUSTER;
            volume.image[at..at + list.len()].copy_from_slice(&list);
            table.outside(
                ATTRIBUTE_LIST,
                0,
                0,
                &[0x11, 0x01, LIST_CLUSTER as u8],
                list.len() as u64,
                list.len() as u64,
            )
        } else {
            table.resident(ATTRIBUTE_LIST, 0, &list)
        };
        let table = table.named(ROOT_REFERENCE, "$MFT", 3).outside(
            DATA,
            0,
            0,
            &[0x11, 24, PIECES[0].0 as u8],
            size,
            size,
        );
        volume.put(0, table.finish());
        // The further pieces count their clusters from the beginning of
        // the volume again.
        volume.put(
            16,
            Record::new(FILE, 1, reference(0, 1))
                .outside(DATA, 0, 24, &[0x11, 8, PIECES[1].0 as u8], 0, 0)
                .finish(),
        );
        volume.put(
            17,
            Record::new(FILE, 1, reference(0, 1))
                .outside(DATA, 0, 32, &[0x11, 8, PIECES[2].0 as u8], 0, 0)
                .finish(),
        );
        volume.put(ROOT, root_record());
        for (record, name) in [
            (20, "in the first piece.txt"),
            (25, "in the second piece.txt"),
            (31, "at the end of the second piece.txt"),
            (32, "in the third piece.txt"),
            (39, "the last record.txt"),
        ] {
            volume.put(
                record,
                Record::new(FILE, 1, 0)
                    .described(date(record as u64), 0x20)
                    .named(ROOT_REFERENCE, name, WIN32)
                    .holding(name.as_bytes())
                    .finish(),
            );
        }
        volume
    }

    fn place(record: u32) -> usize {
        let mut record = record as usize;
        for (cluster, records) in PIECES {
            if record < records {
                return cluster * CLUSTER + record * RECORD;
            }
            record -= records;
        }
        panic!("no such record");
    }

    fn put(&mut self, record: u32, bytes: Vec<u8>) {
        let at = Self::place(record);
        self.image[at..at + RECORD].copy_from_slice(&bytes);
    }

    fn read(&self) -> Result<Snapshot, NtfsError> {
        read_snapshot(&mut Cursor::new(&self.image), &AtomicBool::new(false))
    }
}

#[test]
fn a_table_in_pieces_that_further_records_list() {
    for list_outside in [false, true] {
        let snapshot = Pieces::new(list_outside).read().unwrap();
        let names: Vec<String> = entries(&snapshot, ROOT).into_keys().collect();
        assert_eq!(
            names,
            [
                "at the end of the second piece.txt",
                "in the first piece.txt",
                "in the second piece.txt",
                "in the third piece.txt",
                "the last record.txt",
            ],
            "list outside: {list_outside}"
        );
        let last = snapshot.children(ROOT).find(|e| e.record == 39).unwrap();
        assert_eq!(last.size, "the last record.txt".len() as u64);
        assert_eq!(last.mtime, date_ns(39));
    }
}

#[test]
fn a_table_that_does_not_add_up_is_refused() {
    let refused = |change: &dyn Fn(&mut Pieces)| {
        let mut volume = Pieces::new(false);
        change(&mut volume);
        match volume.read() {
            Err(NtfsError::Format(_) | NtfsError::Io(_)) => true,
            Err(other) => panic!("{other}"),
            Ok(_) => false,
        }
    };
    assert!(!refused(&|_| ()));
    // No table where the first sector says it is.
    assert!(refused(&|volume| {
        let at = Pieces::place(0);
        volume.image[at..at + 4].copy_from_slice(b"BAAD");
    }));
    assert!(refused(&|volume| {
        let at = Pieces::place(0);
        volume.image[at + 1022] ^= 0xFF;
    }));
    // The record that places the second piece is damaged, or free, or
    // places something else.
    assert!(refused(&|volume| {
        let at = Pieces::place(16);
        volume.image[at + 510] ^= 0xFF;
    }));
    assert!(refused(&|volume| volume.put(16, vec![0u8; RECORD])));
    assert!(refused(&|volume| volume.put(
        16,
        Record::new(FILE, 1, reference(0, 1))
            .outside(DATA, 0, 25, &[0x11, 8, 40], 0, 0)
            .finish()
    )));
    // A piece that would lie beyond the volume.
    assert!(refused(&|volume| volume.put(
        17,
        Record::new(FILE, 1, reference(0, 1))
            .outside(DATA, 0, 32, &[0x11, 8, 100], 0, 0)
            .finish()
    )));
    // A piece with a hole in it.
    assert!(refused(&|volume| volume.put(
        17,
        Record::new(FILE, 1, reference(0, 1))
            .outside(DATA, 0, 32, &[0x01, 8], 0, 0)
            .finish()
    )));
    // The volume ends before the table does.
    assert!(refused(&|volume| volume.image.truncate(62 * CLUSTER)));
    assert!(refused(&|volume| volume.image.truncate(300)));
    assert!(refused(&|volume| volume.image.clear()));
}

#[test]
fn a_damaged_record_of_a_file_refuses_the_snapshot() {
    // Of a file in use: nobody can say what is missing.
    let mut volume = Pieces::new(false);
    let at = Pieces::place(25);
    volume.image[at + 1022] ^= 0xFF;
    match volume.read() {
        Err(NtfsError::Format(what)) => assert!(what.contains("damaged"), "{what}"),
        other => panic!("{other:?}"),
    }
    // Of no file: it does not matter what a free record holds.
    let mut volume = Pieces::new(false);
    let mut free = Record::new(0, 9, 0)
        .described(date(1), 0x20)
        .named(ROOT_REFERENCE, "was here once.txt", WIN32)
        .finish();
    free[1022] ^= 0xFF;
    volume.put(26, free);
    let snapshot = volume.read().unwrap();
    assert_eq!(entries(&snapshot, ROOT).len(), 5);
}

#[test]
fn reading_can_be_called_off() {
    let volume = Pieces::new(false);
    let cancel = AtomicBool::new(true);
    assert!(matches!(
        read_snapshot(&mut Cursor::new(&volume.image), &cancel),
        Err(NtfsError::Cancelled)
    ));
}

#[test]
fn only_what_was_ever_written_of_the_table_is_read() {
    // The table has room for 40 records, 26 of which have been written;
    // behind them lies what was in those clusters before.
    let mut volume = Pieces::new(false);
    let at = Pieces::place(0);
    let mut table = volume.image[at..at + RECORD].to_vec();
    assert!(fix_up(&mut table));
    let data = attributes(&table)
        .find(|attribute| attribute.kind == DATA)
        .map(|attribute| attribute.raw.as_ptr() as usize - table.as_ptr() as usize)
        .unwrap();
    put64(&mut table, data + 0x38, 26 * RECORD as u64);
    volume.put(0, protect(table));
    let names: Vec<String> = entries(&volume.read().unwrap(), ROOT).into_keys().collect();
    assert_eq!(names, ["in the first piece.txt", "in the second piece.txt"]);
}

// -- from one process to another ----------------------------------------------

fn written(snapshot: &Snapshot) -> Vec<u8> {
    let mut bytes = Vec::new();
    snapshot.write_to(&mut bytes).unwrap();
    bytes
}

#[test]
fn a_snapshot_arrives_as_it_was_sent() {
    for snapshot in [Snapshot::default(), a_small_volume()] {
        let bytes = written(&snapshot);
        let arrived = Snapshot::read_from(&mut bytes.as_slice()).unwrap();
        assert_eq!(arrived, snapshot);
    }
    // Nothing of what files hold is sent: only names and what describes
    // them.
    let bytes = written(&a_small_volume());
    let find = |needle: &[u8]| bytes.windows(needle.len()).any(|window| window == needle);
    assert!(find(b"report 2024.txt"));
    assert!(!find(b"hello world"));
}

#[test]
fn what_arrives_garbled_is_refused() {
    let snapshot = a_small_volume();
    let bytes = written(&snapshot);
    // Cut off anywhere.
    for length in 0..bytes.len() {
        assert!(
            Snapshot::read_from(&mut &bytes[..length]).is_err(),
            "cut off after {length} bytes"
        );
    }
    // Any byte changed: refused, or a snapshot that can be used without
    // harm.
    let (tx, rx) = unbounded();
    for at in 0..bytes.len() {
        for change in [0x01u8, 0x80, 0xFF] {
            let mut garbled = bytes.clone();
            garbled[at] ^= change;
            if let Ok(arrived) = Snapshot::read_from(&mut garbled.as_slice()) {
                let _ = arrived.len();
                for record in 0..40 {
                    for entry in arrived.children(record) {
                        assert!(entry.name.len() < 1000);
                    }
                }
                list(
                    &arrived,
                    ROOT,
                    "root",
                    &Excluder::new(&[], &[]),
                    &options(true),
                    &tx,
                    &AtomicBool::new(false),
                    &|_| (),
                    &|_, _| None,
                );
                for _ in rx.try_iter() {}
            }
        }
    }
    // Claims of sizes that never arrive take no memory to speak of.
    let mut claim = WIRE_MAGIC.to_vec();
    claim.extend_from_slice(&(u32::MAX as u64).to_le_bytes());
    assert!(Snapshot::read_from(&mut claim.as_slice()).is_err());
    let mut claim = WIRE_MAGIC.to_vec();
    claim.extend_from_slice(&u64::MAX.to_le_bytes());
    assert!(Snapshot::read_from(&mut claim.as_slice()).is_err());
    let mut claim = WIRE_MAGIC.to_vec();
    claim.extend_from_slice(&0u64.to_le_bytes());
    claim.extend_from_slice(&(u32::MAX as u64).to_le_bytes());
    claim.extend_from_slice(&(u32::MAX as u64).to_le_bytes());
    assert!(Snapshot::read_from(&mut claim.as_slice()).is_err());
}

// -- listing --------------------------------------------------------------------

fn options(index_hidden: bool) -> WalkOptions {
    WalkOptions {
        cloud: crate::cloud::system(),
        index_hidden,
        index_contents: true,
        index_unknown_as_text: true,
        read_pictures: false,
        max_file_size: 64 << 20,
    }
}

/// What `list` sends for a snapshot.
struct Listed {
    /// Path -> what was said about it.
    entries: BTreeMap<String, Meta>,
    /// The folders, in the order their listings arrived.
    folders: Vec<String>,
    /// What the file system would have had to be asked about.
    asked: BTreeSet<String>,
    unread: Vec<String>,
    sent: Option<u64>,
}

fn listed(
    snapshot: &Snapshot,
    start: u32,
    root: &str,
    excluded: &[&str],
    options: &WalkOptions,
) -> Listed {
    let (tx, rx) = unbounded();
    let patterns: Vec<String> = excluded.iter().map(|pattern| pattern.to_string()).collect();
    let excluder = Excluder::new(&patterns, &[]);
    let asked = std::cell::RefCell::new(BTreeSet::new());
    let before = std::cell::RefCell::new(Vec::new());
    let sent = list(
        snapshot,
        start,
        root,
        &excluder,
        options,
        &tx,
        &AtomicBool::new(false),
        &|dir| before.borrow_mut().push(dir.to_string()),
        &|dir, name| {
            asked.borrow_mut().insert(join_path(dir, name));
            None
        },
    );
    drop(tx);
    let mut result = Listed {
        entries: BTreeMap::new(),
        folders: Vec::new(),
        asked: asked.into_inner(),
        unread: Vec::new(),
        sent,
    };
    for listing in rx {
        if listing.error.is_some() {
            result.unread.push(listing.dir);
            continue;
        }
        for (name, meta) in listing.entries {
            let path = join_path(&listing.dir, &name);
            assert!(result.entries.insert(path, meta).is_none(), "listed twice");
        }
        result.folders.push(listing.dir);
    }
    // Every folder was announced before it was read, and in that order.
    assert_eq!(before.into_inner(), result.folders);
    result
}

#[test]
fn a_snapshot_is_listed_as_the_walk_would_list_the_folders() {
    let snapshot = a_small_volume();
    let listed = listed(&snapshot, ROOT, "root", &[], &options(true));
    let path = |parts: &[&str]| {
        parts
            .iter()
            .fold("root".to_string(), |a, b| join_path(&a, b))
    };
    let file = |size, seconds, kind| Meta {
        is_dir: false,
        size,
        mtime: date_ns(seconds),
        kind,
        online: false,
    };
    let expected = BTreeMap::from([
        (
            path(&["Folder"]),
            Meta {
                is_dir: true,
                size: 0,
                mtime: date_ns(200),
                kind: None,
                online: false,
            },
        ),
        (
            path(&["report 2024.txt"]),
            file(11, 100, Some(ContentKind::Text)),
        ),
        (path(&["a second name.bin"]), file(123_456, 300, None)),
        (path(&["Folder", "large.bin"]), file(123_456, 300, None)),
        (path(&["Folder", "compressed.dll"]), file(60_000, 400, None)),
        // Empty: nothing to read.
        (path(&["Folder", "party \u{1F389}.txt"]), file(0, 500, None)),
    ]);
    assert_eq!(listed.entries, expected);
    assert_eq!(listed.sent, Some(6));
    assert_eq!(listed.folders, [path(&[]), path(&["Folder"])]);
    assert_eq!(
        listed.asked,
        BTreeSet::from([path(&["Folder", "Junction"]), path(&["Folder", "link.txt"])])
    );
    assert!(listed.unread.is_empty());

    // Only what is below one folder.
    let below = super::tests::listed(&snapshot, 21, "there", &[], &options(true));
    assert_eq!(below.entries.len(), 3);
    assert!(below.entries.contains_key(&join_path("there", "large.bin")));

    // What is excluded is neither listed nor asked about.
    let without = super::tests::listed(
        &snapshot,
        ROOT,
        "root",
        &["Folder", "*.bin"],
        &options(true),
    );
    assert_eq!(
        without.entries.keys().collect::<Vec<_>>(),
        [&path(&["report 2024.txt"])]
    );
    assert!(without.asked.is_empty());
}

#[test]
fn what_the_file_system_says_of_a_link_is_taken() {
    // A folder behind what the table calls a link (as the folders of files
    // kept in the cloud are) is listed from the table all the same.
    let snapshot = snapshot_of(vec![
        (ROOT, root_record()),
        (
            20,
            Record::new(DIRECTORY, 1, 0)
                .described(date(1), 0x10 | ATTRIBUTE_REPARSE_POINT)
                .named(ROOT_REFERENCE, "Cloud", WIN32)
                .pointing(0x9000_601A)
                .finish(),
        ),
        (
            21,
            Record::new(FILE, 1, 0)
                .described(date(2), 0x20 | ATTRIBUTE_REPARSE_POINT)
                .named(reference(20, 1), "here.txt", WIN32)
                .holding(b"at hand")
                .pointing(0x9000_601A)
                .finish(),
        ),
        (
            22,
            Record::new(FILE, 1, 0)
                .described(date(3), 0x20)
                .named(reference(20, 1), "plain.txt", WIN32)
                .holding(b"plain")
                .finish(),
        ),
    ]);
    let (tx, rx) = unbounded();
    let folder = Meta {
        is_dir: true,
        size: 0,
        mtime: 5,
        kind: None,
        online: false,
    };
    let file = Meta {
        is_dir: false,
        size: 7,
        mtime: 6,
        kind: None,
        online: false,
    };
    let sent = list(
        &snapshot,
        ROOT,
        "root",
        &Excluder::new(&[], &[]),
        &options(true),
        &tx,
        &AtomicBool::new(false),
        &|_| (),
        &|_, name| match name {
            "Cloud" => Some(folder),
            "here.txt" => Some(file),
            _ => None,
        },
    );
    drop(tx);
    assert_eq!(sent, Some(3));
    let listings: Vec<Listing> = rx.iter().collect();
    assert_eq!(listings.len(), 2);
    assert_eq!(listings[0].entries, [("Cloud".to_string(), folder)]);
    assert_eq!(listings[1].dir, join_path("root", "Cloud"));
    let inside: BTreeMap<_, _> = listings[1].entries.iter().cloned().collect();
    assert_eq!(inside["here.txt"], file);
    assert_eq!(inside["plain.txt"].size, 5);
}

#[test]
fn what_is_hidden_is_left_out_unless_wanted() {
    let snapshot = snapshot_of(vec![
        (ROOT, root_record()),
        (
            20,
            Record::new(FILE, 1, 0)
                .described(date(1), 0x20 | ATTRIBUTE_HIDDEN)
                .named(ROOT_REFERENCE, "hidden.txt", WIN32)
                .finish(),
        ),
        (
            21,
            Record::new(DIRECTORY, 1, 0)
                .described(date(1), 0x10 | ATTRIBUTE_SYSTEM)
                .named(ROOT_REFERENCE, "System Volume Information", WIN32)
                .finish(),
        ),
        (
            22,
            Record::new(FILE, 1, 0)
                .described(date(1), 0x20)
                .named(reference(21, 1), "inside.txt", WIN32)
                .finish(),
        ),
        (
            23,
            Record::new(FILE, 1, 0)
                .described(date(1), 0x20)
                .named(ROOT_REFERENCE, ".dotfile", WIN32)
                .finish(),
        ),
        (
            24,
            Record::new(FILE, 1, 0)
                .described(date(1), 0x20)
                .named(ROOT_REFERENCE, "plain.txt", WIN32)
                .finish(),
        ),
        // Its contents are not on this computer: listed as such, for
        // the lane that fetches what is kept online.
        (
            25,
            Record::new(FILE, 1, 0)
                .described(date(1), 0x20 | ATTRIBUTE_RECALL_ON_DATA_ACCESS)
                .named(ROOT_REFERENCE, "elsewhere.txt", WIN32)
                .outside(DATA, 0, 0, &[0x01, 0x10], 5000, 5000)
                .finish(),
        ),
    ]);
    let shown = listed(&snapshot, ROOT, "root", &[], &options(false));
    let names: Vec<&str> = shown
        .entries
        .keys()
        .map(|path| path.rsplit(['/', '\\']).next().unwrap())
        .collect();
    assert_eq!(names, ["elsewhere.txt", "plain.txt"]);
    let elsewhere = &shown.entries[&join_path("root", "elsewhere.txt")];
    assert!(elsewhere.online);
    assert_eq!(elsewhere.kind, Some(crate::filetypes::ContentKind::Text));
    assert!(!shown.entries[&join_path("root", "plain.txt")].online);
    assert_eq!(
        shown.entries[&join_path("root", "elsewhere.txt")].size,
        5000
    );

    let all = listed(&snapshot, ROOT, "root", &[], &options(true));
    assert_eq!(all.entries.len(), 6);
}

#[test]
fn a_table_that_goes_in_circles_comes_to_an_end() {
    // Two folders, each in the other, and one of them in the root.
    let snapshot = snapshot_of(vec![
        (ROOT, root_record()),
        (
            20,
            Record::new(DIRECTORY, 1, 0)
                .described(date(1), 0x10)
                .named(ROOT_REFERENCE, "one", WIN32)
                .named(reference(21, 1), "one again", WIN32)
                .finish(),
        ),
        (
            21,
            Record::new(DIRECTORY, 1, 0)
                .described(date(1), 0x10)
                .named(reference(20, 1), "two", WIN32)
                .finish(),
        ),
    ]);
    let listed = listed(&snapshot, ROOT, "root", &[], &options(true));
    assert_eq!(listed.folders.len(), 3);
}

#[test]
fn a_start_that_is_no_folder_is_reported_as_unread() {
    let snapshot = a_small_volume();
    for start in [20, 23, 4000, u32::MAX] {
        let listed = listed(&snapshot, start, "root", &[], &options(true));
        assert_eq!(listed.unread, ["root"], "record {start}");
        assert!(listed.entries.is_empty());
        assert_eq!(listed.sent, Some(0));
    }
}

#[test]
fn listing_stops_when_called_off_or_unheard() {
    let snapshot = a_small_volume();
    let excluder = Excluder::new(&[], &[]);
    let (tx, rx) = unbounded();
    let cancel = AtomicBool::new(true);
    let sent = list(
        &snapshot,
        ROOT,
        "root",
        &excluder,
        &options(true),
        &tx,
        &cancel,
        &|_| (),
        &|_, _| None,
    );
    assert_eq!(sent, None);
    assert!(rx.try_recv().is_err());
    drop(rx);
    let sent = list(
        &snapshot,
        ROOT,
        "root",
        &excluder,
        &options(true),
        &tx,
        &AtomicBool::new(false),
        &|_| (),
        &|_, _| None,
    );
    assert_eq!(sent, None);
}

// -- volumes made by another implementation of NTFS ----------------------------

struct Expected {
    path: String,
    kind: char,
    size: u64,
    mtime: i64,
    attributes: u32,
}

/// A volume of `tests/fixtures/ntfs` (see `scripts/make_ntfs_fixtures.py`)
/// and what the driver that made it says is on it.
fn fixture(name: &str) -> (Vec<u8>, Vec<Expected>) {
    use std::io::Read;
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/ntfs")
        .join(format!("{name}.zip"));
    let mut archive = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    let mut image = Vec::new();
    archive
        .by_name("volume.img")
        .unwrap()
        .read_to_end(&mut image)
        .unwrap();
    let mut table = String::new();
    archive
        .by_name("expected.tsv")
        .unwrap()
        .read_to_string(&mut table)
        .unwrap();
    let expected = table
        .lines()
        .map(|line| {
            let fields: Vec<&str> = line.split('\t').collect();
            Expected {
                path: fields[0].to_string(),
                kind: fields[1].chars().next().unwrap(),
                size: fields[2].parse().unwrap(),
                mtime: fields[3].parse().unwrap(),
                attributes: fields[4].parse().unwrap(),
            }
        })
        .collect();
    (image, expected)
}

/// A path of the fixtures as `list` writes it below `root`.
fn below(root: &str, path: &str) -> String {
    path.split('/')
        .fold(root.to_string(), |a, b| join_path(&a, b))
}

/// Everything on the volume, hidden or not, must be listed exactly as the
/// driver reports it; and with what is hidden left out, exactly the rest.
fn compare(name: &str) -> (Snapshot, Vec<Expected>) {
    let (image, expected) = fixture(name);
    let snapshot = read_snapshot(&mut Cursor::new(&image), &AtomicBool::new(false)).unwrap();

    let all = listed(&snapshot, ROOT, "vol", &[], &options(true));
    let mut wanted = BTreeMap::new();
    let mut links = BTreeSet::new();
    for entry in &expected {
        let path = below("vol", &entry.path);
        if entry.kind == 'l' {
            links.insert(path);
        } else {
            wanted.insert(path, (entry.kind == 'd', entry.size, entry.mtime));
        }
    }
    let got: BTreeMap<String, (bool, u64, i64)> = all
        .entries
        .iter()
        .map(|(path, meta)| (path.clone(), (meta.is_dir, meta.size, meta.mtime)))
        .collect();
    assert_eq!(got.len(), wanted.len());
    assert_eq!(got, wanted);
    assert_eq!(all.asked, links);
    assert!(all.unread.is_empty());
    assert_eq!(all.sent, Some(wanted.len() as u64));

    // Hidden: marked so itself, or in a folder that is.
    let hidden = |entry: &Expected| entry.attributes & (ATTRIBUTE_HIDDEN | ATTRIBUTE_SYSTEM) != 0;
    let hidden_folders: Vec<String> = expected
        .iter()
        .filter(|entry| entry.kind == 'd' && hidden(entry))
        .map(|entry| format!("{}/", entry.path))
        .collect();
    let visible: BTreeSet<String> = expected
        .iter()
        .filter(|entry| entry.kind != 'l' && !hidden(entry))
        .filter(|entry| {
            !hidden_folders
                .iter()
                .any(|folder| entry.path.starts_with(folder))
        })
        .map(|entry| below("vol", &entry.path))
        .collect();
    let shown = listed(&snapshot, ROOT, "vol", &[], &options(false));
    assert_eq!(
        shown.entries.keys().cloned().collect::<BTreeSet<_>>(),
        visible
    );

    // And what the table says of the attributes.
    for entry in &expected {
        let (folder, name) = match entry.path.rsplit_once('/') {
            Some((folder, name)) => (folder.split('/').collect::<Vec<_>>(), name),
            None => (Vec::new(), entry.path.as_str()),
        };
        let dir = snapshot
            .find_dir(folder)
            .unwrap_or_else(|| panic!("{}", entry.path));
        let found = snapshot
            .children(dir)
            .find(|child| child.name == name)
            .unwrap_or_else(|| panic!("{}", entry.path));
        // (The driver adds a mark for folders that the table does not keep.)
        let kept = 0x10 ^ u32::MAX;
        assert_eq!(
            found.attributes & kept,
            entry.attributes & kept,
            "{}",
            entry.path
        );
        assert_eq!(found.special, entry.kind == 'l', "{}", entry.path);
        assert_eq!(found.is_dir, snapshot.is_dir(found.record));
    }
    (snapshot, expected)
}

#[test]
fn a_volume_with_a_little_of_everything() {
    let (snapshot, expected) = compare("ordinary");
    assert!(expected.len() > 350);
    // What the volume was made to hold (see the script).
    let all = listed(&snapshot, ROOT, "vol", &[], &options(true));
    let entry = |path: &str| all.entries[&below("vol", path)];
    // One file under two names in two folders, and under forty more.
    assert_eq!(
        entry("Documents/Letters/to the bank.txt"),
        entry("Projects/bank letter (link).txt")
    );
    let names = all
        .entries
        .keys()
        .filter(|path| path.contains("another name for the same file"))
        .count();
    assert_eq!(names, 40);
    // Not the name for old programs.
    assert!(all.entries.keys().all(|path| !path.contains("ARATHE~1")));
    assert!(all
        .entries
        .contains_key(&below("vol", "Documents/a rather long file name.txt")));
    // Sizes: empty, in the record, in clusters, with a hole, with further
    // streams, kept compressed by Windows.
    assert_eq!(entry("Documents/empty.txt").size, 0);
    assert_eq!(entry("Documents/thesis.docx").size, 300_000);
    assert_eq!(entry("Documents/sparse.bin").size, 1 << 20);
    assert_eq!(entry("Documents/with streams.txt").size, 1320);
    assert_eq!(entry("Projects/kept compressed.dll").size, 70_000);
    // What is read, and how.
    assert_eq!(
        entry("Documents/Letters/2023/tax return.pdf").kind,
        Some(ContentKind::Pdf)
    );
    assert_eq!(entry("Documents/empty.txt").kind, None);
    // Names.
    for name in [
        "Pictures/Caf\u{e9} in Z\u{fc}rich.jpg",
        "Pictures/\u{65e5}\u{672c}\u{8a9e}\u{306e}\u{30d5}\u{30a1}\u{30a4}\u{30eb}.png",
        "Pictures/party \u{1F389} 2024.gif",
        "Pictures/new name.txt",
    ] {
        assert!(all.entries.contains_key(&below("vol", name)), "{name}");
    }
    assert!(all
        .entries
        .contains_key(&below("vol", &format!("Projects/{}", "n".repeat(255)))));
    // What is gone is gone.
    assert!(all.entries.keys().all(|path| !path.contains("gone")));
    assert!(all
        .entries
        .keys()
        .all(|path| !path.contains("Deleted folder")));
    assert!(all.entries.keys().all(|path| !path.contains("old name")));
    // Folders by name, however written.
    let src = snapshot.find_dir(["PROJECTS", "Anything", "src"]).unwrap();
    assert_eq!(entries(&snapshot, src).len(), 1);
    assert_eq!(
        snapshot.find_dir(["Projects", "junction to the documents"]),
        None
    );

    // From the helper to the program: nothing is lost on the way.
    let arrived = Snapshot::read_from(&mut written(&snapshot).as_slice()).unwrap();
    assert_eq!(arrived, snapshot);
}

#[test]
fn a_volume_whose_table_is_in_pieces() {
    let (image, _) = fixture("crowded");
    // Made so that the table is in pieces, with clusters smaller than a
    // record: make sure it still is, should the fixture ever be made anew.
    let geometry = Geometry::parse(&image[..512]).unwrap();
    assert_eq!((geometry.cluster, geometry.record), (512, 1024));
    let table = locate_table(&mut Cursor::new(&image), &geometry).unwrap();
    assert!(table.map.pieces.len() >= 8, "{}", table.map.pieces.len());

    let (snapshot, expected) = compare("crowded");
    assert!(expected.len() > 1500);
    let folder = snapshot.find_dir(["folder 03"]).unwrap();
    assert_eq!(entries(&snapshot, folder).len(), 150);
}

#[test]
fn a_volume_read_through_a_file() {
    // Not all at once from memory but as a volume is read: seek and read.
    let (image, expected) = fixture("ordinary");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("volume.img");
    std::fs::write(&path, &image).unwrap();
    let mut file = std::fs::File::open(&path).unwrap();
    let snapshot = read_snapshot(&mut file, &AtomicBool::new(false)).unwrap();
    let all = listed(&snapshot, ROOT, "vol", &[], &options(true));
    let links = expected.iter().filter(|entry| entry.kind == 'l').count();
    assert_eq!(all.entries.len(), expected.len() - links);
}
