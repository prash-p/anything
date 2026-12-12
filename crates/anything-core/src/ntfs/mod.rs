//! Reading the file table of an NTFS volume.
//!
//! NTFS keeps one record for every file and folder of a volume in a single
//! file, the master file table. Reading that table from beginning to end
//! lists a whole drive in seconds, where walking through every folder takes
//! minutes. This module reads it: [`read_snapshot`] turns the table of a
//! volume into a [`Snapshot`], and [`list`] turns the part of a snapshot
//! below one folder into the same [`Listing`]s the ordinary walk produces,
//! under the same rules.
//!
//! Everything here works on any `Read + Seek` — a volume, or the image of
//! one in a file — and on any platform. What is particular to Windows
//! (opening a volume, which only an administrator may do, and the helper
//! that does it on behalf of a program that is none) is in `windows`; how
//! the scanner makes use of all this is in `scans`.
//!
//! What is read comes straight from a disk and is trusted in nothing: a
//! record that does not add up is skipped, never believed.

use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use crossbeam_channel::Sender;

use crate::config::Excluder;
use crate::table::{join_path, Meta};
use crate::walk::{admit, name_is_listed, Listing, Seen, WalkOptions};

mod scans;
#[cfg(windows)]
pub mod windows;

pub(crate) use scans::TableScans;
pub use scans::{FileTableUse, Place, Volumes};

/// If the process was started as the helper that reads a file table with
/// the rights of an administrator (Windows), be that and exit; otherwise
/// return at once. The first thing to call in `main`.
pub fn run_if_helper() {
    #[cfg(windows)]
    windows::run_if_helper();
}

/// The record of the root folder of a volume.
pub const ROOT: u32 = 5;
/// Records below this one hold the volume's own bookkeeping (`$MFT`,
/// `$Bitmap`, …), which Windows shows to nobody.
const FIRST_ORDINARY: u32 = 16;

/// The stride of the update sequence, whatever the sector size of the disk.
const SECTOR: usize = 512;

const STANDARD_INFORMATION: u32 = 0x10;
const ATTRIBUTE_LIST: u32 = 0x20;
const FILE_NAME: u32 = 0x30;
const DATA: u32 = 0x80;
const REPARSE_POINT: u32 = 0xC0;
const END_OF_ATTRIBUTES: u32 = 0xFFFF_FFFF;

const RECORD_IN_USE: u16 = 0x1;
const RECORD_IS_DIRECTORY: u16 = 0x2;
/// A name kept only for programs from the days of eight letters and three.
const DOS_NAMESPACE: u8 = 2;
/// The number of a record is the lower 48 bits of a reference to it.
const RECORD_NUMBER: u64 = 0xFFFF_FFFF_FFFF;

/// File attributes, as Windows reports them and as the table stores them.
pub const ATTRIBUTE_HIDDEN: u32 = 0x2;
pub const ATTRIBUTE_SYSTEM: u32 = 0x4;
pub const ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
pub const ATTRIBUTE_OFFLINE: u32 = 0x1000;
pub const ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
pub const ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;

/// The reparse point of a file that Windows keeps compressed (as most of
/// Windows itself is on small disks). Such a file is an ordinary file to
/// everybody, and its size in the table is its real one.
const REPARSE_TAG_WOF: u32 = 0x8000_0017;

/// Between 1601, where Windows starts counting, and 1970, in units of 100 ns.
const FILETIME_UNIX_EPOCH: i128 = 116_444_736_000_000_000;

/// The table is read this much at a time.
const CHUNK_BYTES: u64 = 4 << 20;
/// A record caught while it was being written is read again this often.
const SECOND_LOOKS: usize = 4;
/// Lists of where the table itself lies are never anywhere near this long.
const MAX_ATTRIBUTE_LIST_BYTES: u64 = 4 << 20;

const WIRE_MAGIC: &[u8; 16] = b"anything-mft 1\n\0";
const WIRE_END: &[u8; 4] = b"end\n";
const WIRE_NODE_BYTES: usize = 23;
const WIRE_LINK_BYTES: usize = 12;

#[derive(Debug)]
pub enum NtfsError {
    Io(io::Error),
    /// Not an NTFS volume, or one that is damaged where it matters.
    Format(String),
    /// The table cannot be had: no such volume, no helper, declined.
    Unavailable(String),
    /// Only an administrator may read a volume, and this program is not
    /// run by one.
    Denied,
    Cancelled,
}

impl std::fmt::Display for NtfsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NtfsError::Io(e) => write!(f, "{e}"),
            NtfsError::Format(what) | NtfsError::Unavailable(what) => f.write_str(what),
            NtfsError::Denied => {
                f.write_str("only an administrator may read the file table of a drive")
            }
            NtfsError::Cancelled => f.write_str("cancelled"),
        }
    }
}

impl std::error::Error for NtfsError {}

impl From<io::Error> for NtfsError {
    fn from(e: io::Error) -> Self {
        NtfsError::Io(e)
    }
}

fn format_error<T>(what: &str) -> Result<T, NtfsError> {
    Err(NtfsError::Format(what.to_string()))
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    let b = bytes.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let b = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    let b = bytes.get(at..at.checked_add(8)?)?;
    Some(u64::from_le_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

/// A time of the table as nanoseconds since the Unix epoch: the number the
/// ordinary walk gets from the file system for the same file.
pub fn filetime_to_unix_ns(filetime: u64) -> i64 {
    let ns = (filetime as i128 - FILETIME_UNIX_EPOCH) * 100;
    ns.clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

/// The sizes a volume is laid out in, from its first sector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    /// Bytes in a cluster, the unit everything is placed in.
    pub cluster: u64,
    /// Bytes in one record of the file table.
    pub record: usize,
    /// Where the file table begins, in bytes from the start of the volume.
    pub table: u64,
}

impl Geometry {
    pub fn parse(boot: &[u8]) -> Result<Geometry, NtfsError> {
        if boot.len() < SECTOR || &boot[3..11] != b"NTFS    " {
            return format_error("not an NTFS volume");
        }
        let sector = u16_at(boot, 0x0B).unwrap_or(0) as u64;
        if !(256..=4096).contains(&sector) || !sector.is_power_of_two() {
            return format_error("the volume has an impossible sector size");
        }
        // Up to 128 the number of sectors, above that a power of two
        // written as a negative number.
        let per_cluster = match boot[0x0D] {
            0 => return format_error("the volume has an impossible cluster size"),
            n @ 1..=128 => n as u64,
            n => match 256 - n as u32 {
                shift @ 1..=31 => 1u64 << shift,
                _ => return format_error("the volume has an impossible cluster size"),
            },
        };
        let cluster = sector * per_cluster;
        if !cluster.is_power_of_two() || cluster > 64 << 20 {
            return format_error("the volume has an impossible cluster size");
        }
        // Clusters when positive, a power of two of bytes when negative.
        let record = match boot[0x40] as i8 {
            n @ 1..=127 => (n as u64).checked_mul(cluster),
            n @ -31..=-1 => Some(1u64 << -(n as i32)),
            _ => None,
        };
        let record = match record {
            Some(size) if (512..=65536).contains(&size) && size.is_power_of_two() => size as usize,
            _ => return format_error("the volume has an impossible record size"),
        };
        let table = u64_at(boot, 0x30)
            .and_then(|lcn| lcn.checked_mul(cluster))
            .filter(|&at| at > 0);
        let Some(table) = table else {
            return format_error("the volume does not say where its file table is");
        };
        Ok(Geometry {
            cluster,
            record,
            table,
        })
    }
}

/// Put back the two bytes at the end of every sector of a record, which on
/// disk are replaced by a number that shows whether the record was written
/// completely. `false` for a record that was not, or that makes no sense.
fn fix_up(record: &mut [u8]) -> bool {
    let (Some(offset), Some(count)) = (u16_at(record, 4), u16_at(record, 6)) else {
        return false;
    };
    let (offset, count) = (offset as usize, count as usize);
    if count < 2 || (count - 1) * SECTOR > record.len() {
        return false;
    }
    let Some(end) = offset.checked_add(count * 2) else {
        return false;
    };
    // The numbers themselves lie before the end of the first sector.
    if offset < 0x28 || end > SECTOR - 2 {
        return false;
    }
    let check = [record[offset], record[offset + 1]];
    for sector in 1..count {
        let at = sector * SECTOR - 2;
        if record[at..at + 2] != check {
            return false;
        }
        let original = offset + sector * 2;
        record.copy_within(original..original + 2, at);
    }
    true
}

/// One attribute of a record: its type and all of its bytes.
#[derive(Clone, Copy)]
struct Attribute<'a> {
    kind: u32,
    raw: &'a [u8],
}

impl<'a> Attribute<'a> {
    fn is_named(&self) -> bool {
        self.raw.get(9).is_some_and(|&length| length != 0)
    }

    fn is_resident(&self) -> bool {
        self.raw.get(8) == Some(&0)
    }

    /// The value, when it is kept in the record itself.
    fn value(&self) -> Option<&'a [u8]> {
        if !self.is_resident() {
            return None;
        }
        let length = u32_at(self.raw, 0x10)? as usize;
        let offset = u16_at(self.raw, 0x14)? as usize;
        self.raw.get(offset..offset.checked_add(length)?)
    }

    /// For a value kept elsewhere: the first of its clusters that this
    /// attribute places.
    fn first_vcn(&self) -> Option<u64> {
        (!self.is_resident())
            .then(|| u64_at(self.raw, 0x10))
            .flatten()
    }

    fn real_size(&self) -> Option<u64> {
        (!self.is_resident())
            .then(|| u64_at(self.raw, 0x30))
            .flatten()
    }

    fn initialized_size(&self) -> Option<u64> {
        (!self.is_resident())
            .then(|| u64_at(self.raw, 0x38))
            .flatten()
    }

    fn runs(&self) -> Option<Vec<Run>> {
        if self.is_resident() {
            return None;
        }
        let offset = u16_at(self.raw, 0x20)? as usize;
        decode_runs(self.raw.get(offset..)?)
    }
}

/// The attributes of a record that has been fixed up.
fn attributes(record: &[u8]) -> impl Iterator<Item = Attribute<'_>> {
    let used = u32_at(record, 0x18).map_or(0, |used| (used as usize).min(record.len()));
    let mut at = u16_at(record, 0x14).map_or(usize::MAX, |at| at as usize);
    std::iter::from_fn(move || {
        let kind = u32_at(record, at)?;
        if kind == END_OF_ATTRIBUTES {
            return None;
        }
        let length = u32_at(record, at + 4)? as usize;
        let end = at.checked_add(length)?;
        if length < 0x18 || end > used {
            return None;
        }
        let raw = &record[at..end];
        at = end;
        Some(Attribute { kind, raw })
    })
}

/// A stretch of clusters that lie next to each other on the volume.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Run {
    /// The first cluster; `None` for a stretch that is nowhere (a hole).
    lcn: Option<u64>,
    clusters: u64,
}

/// Read the list of runs of an attribute: for each a byte that says how
/// long the two numbers after it are, the length of the run, and where it
/// begins relative to the run before.
fn decode_runs(mut bytes: &[u8]) -> Option<Vec<Run>> {
    let mut runs = Vec::new();
    let mut previous: i64 = 0;
    loop {
        let (&header, rest) = bytes.split_first()?;
        if header == 0 {
            return Some(runs);
        }
        let (length_bytes, offset_bytes) = ((header & 0x0F) as usize, (header >> 4) as usize);
        if length_bytes == 0 || length_bytes > 8 || offset_bytes > 8 {
            return None;
        }
        let length = rest.get(..length_bytes)?;
        let offset = rest.get(length_bytes..length_bytes + offset_bytes)?;
        bytes = &rest[length_bytes + offset_bytes..];
        let mut clusters = [0u8; 8];
        clusters[..length_bytes].copy_from_slice(length);
        let clusters = u64::from_le_bytes(clusters);
        if clusters == 0 || clusters > RECORD_NUMBER {
            return None;
        }
        let lcn = if offset_bytes == 0 {
            None
        } else {
            // A signed number: its last byte says which way.
            let fill = if offset[offset_bytes - 1] & 0x80 != 0 {
                0xFF
            } else {
                0
            };
            let mut delta = [fill; 8];
            delta[..offset_bytes].copy_from_slice(offset);
            previous = previous.checked_add(i64::from_le_bytes(delta))?;
            Some(u64::try_from(previous).ok()?)
        };
        runs.push(Run { lcn, clusters });
    }
}

/// Where the file table lies on the volume: it is a file like any other,
/// and may be in pieces.
struct TableMap {
    cluster: u64,
    /// For each piece: where it begins in the table, and on the volume, and
    /// how long it is, all in bytes.
    pieces: Vec<(u64, u64, u64)>,
    bytes: u64,
}

impl TableMap {
    fn new(cluster: u64) -> TableMap {
        TableMap {
            cluster,
            pieces: Vec::new(),
            bytes: 0,
        }
    }

    fn clusters(&self) -> u64 {
        self.bytes / self.cluster
    }

    fn extend(&mut self, runs: &[Run]) -> Result<(), NtfsError> {
        for run in runs {
            let Some(lcn) = run.lcn else {
                return format_error("the file table has a hole");
            };
            let place = lcn.checked_mul(self.cluster);
            let length = run.clusters.checked_mul(self.cluster);
            let (Some(place), Some(length)) = (place, length) else {
                return format_error("the file table lies beyond the volume");
            };
            let Some(end) = self.bytes.checked_add(length) else {
                return format_error("the file table lies beyond the volume");
            };
            self.pieces.push((self.bytes, place, length));
            self.bytes = end;
        }
        Ok(())
    }

    /// Read `buffer.len()` bytes of the table from `offset`. Both are whole
    /// clusters, so that a volume, which is read in whole sectors, can
    /// serve them.
    fn read<V: Read + Seek>(
        &self,
        volume: &mut V,
        mut offset: u64,
        mut buffer: &mut [u8],
    ) -> Result<(), NtfsError> {
        let mut piece = self
            .pieces
            .partition_point(|&(start, _, length)| start + length <= offset);
        while !buffer.is_empty() {
            let Some(&(start, place, length)) = self.pieces.get(piece) else {
                return format_error("the file table ends before its end");
            };
            let within = offset - start;
            let take = ((length - within).min(buffer.len() as u64)) as usize;
            let (now, later) = buffer.split_at_mut(take);
            volume.seek(SeekFrom::Start(place + within))?;
            volume.read_exact(now)?;
            buffer = later;
            offset += take as u64;
            piece += 1;
        }
        Ok(())
    }

    /// Read record `number` of the table.
    fn read_record<V: Read + Seek>(
        &self,
        volume: &mut V,
        number: u64,
        size: usize,
    ) -> Result<Vec<u8>, NtfsError> {
        let Some(start) = number.checked_mul(size as u64) else {
            return format_error("a record lies beyond the file table");
        };
        let from = start / self.cluster * self.cluster;
        let to = (start + size as u64).div_ceil(self.cluster) * self.cluster;
        if to > self.bytes {
            return format_error("a record lies beyond the file table");
        }
        let mut span = Buffer::new((to - from) as usize);
        self.read(volume, from, span.bytes())?;
        let within = (start - from) as usize;
        Ok(span.bytes()[within..within + size].to_vec())
    }
}

/// Memory that begins where a page does: what reading a disk past the
/// cache of the system asks for.
struct Buffer {
    memory: Vec<u8>,
    start: usize,
    length: usize,
}

impl Buffer {
    const ALIGN: usize = 4096;

    fn new(length: usize) -> Buffer {
        let memory = vec![0u8; length + Self::ALIGN];
        let start = memory.as_ptr().align_offset(Self::ALIGN);
        // A pointer can always be aligned by going on a little; should that
        // ever not be so, the buffer begins where it begins.
        let start = if start < Self::ALIGN { start } else { 0 };
        Buffer {
            memory,
            start,
            length,
        }
    }

    fn bytes(&mut self) -> &mut [u8] {
        &mut self.memory[self.start..self.start + self.length]
    }
}

/// The record is the first, or the only one, of a file or folder in use.
const NODE_BASE: u8 = 1;
const NODE_DIRECTORY: u8 = 2;
/// Its dates and attributes are known.
const NODE_DESCRIBED: u8 = 4;
/// Its reparse point is the one of a file that Windows keeps compressed.
const NODE_COMPRESSED: u8 = 8;
const NODE_STATES: u8 = 15;

/// What the table says about one file or folder.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct Node {
    /// When it was last written, as the table counts time.
    modified: u64,
    size: u64,
    attributes: u32,
    /// How often the record has been given to a new file. Whoever refers
    /// to the record says which of them is meant.
    sequence: u16,
    state: u8,
}

/// One name of a file or folder in one folder. A file has one for every
/// hard link to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Link {
    parent: u32,
    record: u32,
    /// Where the name begins in the names of the snapshot, and how many
    /// bytes it has.
    name: u32,
    length: u16,
    /// Which of the folders that record `parent` has held is meant.
    parent_sequence: u16,
}

/// One entry of a folder, as the table knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry<'a> {
    pub name: &'a str,
    pub record: u32,
    pub is_dir: bool,
    pub size: u64,
    /// Nanoseconds since the Unix epoch.
    pub mtime: i64,
    pub attributes: u32,
    /// Whether the file system itself has to be asked about it: a link, a
    /// placeholder for a file kept elsewhere, or something else that is
    /// not what it seems.
    pub special: bool,
}

/// The files and folders of a volume at one moment.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct Snapshot {
    nodes: Vec<Node>,
    /// Ordered by the folder they are in.
    links: Vec<Link>,
    /// The names of the links, one after the other.
    names: String,
}

impl Snapshot {
    /// For a table of so many records.
    fn of(records: u32) -> Snapshot {
        Snapshot {
            nodes: vec![Node::default(); records as usize],
            ..Snapshot::default()
        }
    }

    /// Take in record `number` of the table, as it lies on the volume.
    /// `false` for a record that was not written completely.
    fn take(&mut self, number: u32, record: &mut [u8]) -> bool {
        if number as usize >= self.nodes.len() {
            return true;
        }
        if record.len() < 0x30 || &record[..4] != b"FILE" {
            return true;
        }
        // Whether a record is in use is said in its first sector; what a
        // record of no file holds otherwise does not matter.
        let flags = u16_at(record, 0x16).unwrap_or(0);
        if flags & RECORD_IN_USE == 0 {
            return true;
        }
        if !fix_up(record) {
            return false;
        }
        let record: &[u8] = record;
        // A file with more attributes than one record holds continues in
        // others, which name the record they belong to.
        let base = u64_at(record, 0x20).unwrap_or(0) & RECORD_NUMBER;
        let owner = if base == 0 {
            number as usize
        } else {
            match usize::try_from(base) {
                // Which must be a record of the table itself.
                Ok(owner) if owner < self.nodes.len() => owner,
                _ => return true,
            }
        };
        if base == 0 {
            let node = &mut self.nodes[owner];
            node.sequence = u16_at(record, 0x10).unwrap_or(0);
            node.state |= NODE_BASE;
            if flags & RECORD_IS_DIRECTORY != 0 {
                node.state |= NODE_DIRECTORY;
            }
        }
        for attribute in attributes(record) {
            match attribute.kind {
                STANDARD_INFORMATION => {
                    let Some(value) = attribute.value() else {
                        continue;
                    };
                    let (Some(modified), Some(attributes)) =
                        (u64_at(value, 0x08), u32_at(value, 0x20))
                    else {
                        continue;
                    };
                    let node = &mut self.nodes[owner];
                    node.modified = modified;
                    node.attributes = attributes;
                    node.state |= NODE_DESCRIBED;
                }
                FILE_NAME => {
                    let Some(value) = attribute.value() else {
                        continue;
                    };
                    self.take_name(owner as u32, value);
                }
                DATA if !attribute.is_named() => {
                    // The size is with the piece that places the beginning.
                    let size = match attribute.value() {
                        Some(value) => Some(value.len() as u64),
                        None if attribute.first_vcn() == Some(0) => attribute.real_size(),
                        None => None,
                    };
                    if let Some(size) = size {
                        self.nodes[owner].size = size;
                    }
                }
                REPARSE_POINT => {
                    let tag = attribute.value().and_then(|value| u32_at(value, 0));
                    if tag == Some(REPARSE_TAG_WOF) {
                        self.nodes[owner].state |= NODE_COMPRESSED;
                    }
                }
                _ => {}
            }
        }
        true
    }

    fn take_name(&mut self, record: u32, value: &[u8]) {
        let (Some(parent), Some(&length), Some(&namespace)) =
            (u64_at(value, 0), value.get(0x40), value.get(0x41))
        else {
            return;
        };
        if namespace == DOS_NAMESPACE {
            return;
        }
        let parent_sequence = (parent >> 48) as u16;
        let Ok(parent) = u32::try_from(parent & RECORD_NUMBER) else {
            return;
        };
        let Some(name) = value.get(0x42..0x42 + length as usize * 2) else {
            return;
        };
        let units = name
            .chunks_exact(2)
            .map(|unit| u16::from_le_bytes([unit[0], unit[1]]));
        let start = self.names.len();
        for decoded in char::decode_utf16(units) {
            match decoded {
                Ok(c) => self.names.push(c),
                Err(_) => {
                    // A name that is not Unicode cannot be searched for,
                    // nor even typed.
                    self.names.truncate(start);
                    return;
                }
            }
        }
        let (Ok(name), Ok(length)) = (
            u32::try_from(start),
            u16::try_from(self.names.len() - start),
        ) else {
            self.names.truncate(start);
            return;
        };
        if length == 0 {
            return;
        }
        self.links.push(Link {
            parent,
            record,
            name,
            length,
            parent_sequence,
        });
    }

    fn finish(&mut self) {
        self.links.sort_by_key(|link| link.parent);
        // The names in the order of the links: those of one folder side by
        // side, and one after the other for whoever is sent them.
        let mut names = String::with_capacity(self.names.len());
        for link in &mut self.links {
            let start = link.name as usize;
            link.name = names.len() as u32;
            names.push_str(&self.names[start..start + link.length as usize]);
        }
        self.names = names;
        // Tables have room to spare at their end.
        let used = self.nodes.iter().rposition(|node| node.state != 0);
        self.nodes.truncate(used.map_or(0, |last| last + 1));
        self.nodes.shrink_to_fit();
        self.links.shrink_to_fit();
    }

    fn name(&self, link: &Link) -> &str {
        let start = link.name as usize;
        self.names
            .get(start..start + link.length as usize)
            .unwrap_or("")
    }

    /// Is record `record` a folder in use?
    fn is_dir(&self, record: u32) -> bool {
        self.nodes
            .get(record as usize)
            .is_some_and(|node| node.state & NODE_BASE != 0 && node.state & NODE_DIRECTORY != 0)
    }

    /// How many files and folders the snapshot holds (a file with several
    /// names counts once).
    pub fn len(&self) -> usize {
        self.nodes
            .iter()
            .filter(|node| node.state & NODE_BASE != 0)
            .count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// What is in the folder with record `dir`, in no particular order.
    /// The volume's own bookkeeping is left out.
    pub fn children(&self, dir: u32) -> impl Iterator<Item = Entry<'_>> {
        // A record is used again when its file is gone. A name that was
        // read before that happened, in a folder that was read after,
        // belongs to the folder that is no more.
        let sequence = match self.nodes.get(dir as usize) {
            Some(node) if self.is_dir(dir) => Some(node.sequence),
            _ => None,
        };
        let first = self.links.partition_point(|link| link.parent < dir);
        self.links[first..]
            .iter()
            .take_while(move |link| link.parent == dir)
            .filter_map(move |link| {
                if Some(link.parent_sequence) != sequence {
                    return None;
                }
                if link.record < FIRST_ORDINARY {
                    // Which includes the root folder, that lists itself.
                    return None;
                }
                let node = self.nodes.get(link.record as usize)?;
                if node.state & NODE_BASE == 0 || node.state & NODE_DESCRIBED == 0 {
                    return None;
                }
                let is_dir = node.state & NODE_DIRECTORY != 0;
                let reparse = node.attributes & ATTRIBUTE_REPARSE_POINT != 0;
                let compressed = !is_dir && node.state & NODE_COMPRESSED != 0;
                Some(Entry {
                    name: self.name(link),
                    record: link.record,
                    is_dir,
                    size: if is_dir { 0 } else { node.size },
                    mtime: filetime_to_unix_ns(node.modified),
                    attributes: node.attributes,
                    special: reparse && !compressed,
                })
            })
    }

    /// The record of the folder reached from the root of the volume by the
    /// names in `path`, compared as Windows compares names. `None` when
    /// there is no such folder, or when it is reached through a link.
    pub fn find_dir<'p>(&self, path: impl IntoIterator<Item = &'p str>) -> Option<u32> {
        let mut dir = ROOT;
        for name in path {
            // Written exactly so, or else the only one that differs in
            // nothing but upper and lower case.
            let exact = self.children(dir).find(|entry| entry.name == name);
            let entry = match exact {
                Some(entry) => entry,
                None => {
                    let wanted = name.to_lowercase();
                    let mut alike = self
                        .children(dir)
                        .filter(|entry| entry.name.to_lowercase() == wanted);
                    let entry = alike.next()?;
                    if alike.next().is_some() {
                        return None;
                    }
                    entry
                }
            };
            if !entry.is_dir || entry.special {
                return None;
            }
            dir = entry.record;
        }
        Some(dir)
    }

    /// Write the snapshot down for another process: names, dates, sizes
    /// and attributes, and nothing else of what the table holds.
    pub fn write_to(&self, out: &mut impl Write) -> io::Result<()> {
        out.write_all(WIRE_MAGIC)?;
        out.write_all(&(self.nodes.len() as u64).to_le_bytes())?;
        for node in &self.nodes {
            let mut bytes = [0u8; WIRE_NODE_BYTES];
            bytes[0..8].copy_from_slice(&node.modified.to_le_bytes());
            bytes[8..16].copy_from_slice(&node.size.to_le_bytes());
            bytes[16..20].copy_from_slice(&node.attributes.to_le_bytes());
            bytes[20..22].copy_from_slice(&node.sequence.to_le_bytes());
            bytes[22] = node.state;
            out.write_all(&bytes)?;
        }
        out.write_all(&(self.links.len() as u64).to_le_bytes())?;
        out.write_all(&(self.names.len() as u64).to_le_bytes())?;
        for link in &self.links {
            let mut bytes = [0u8; WIRE_LINK_BYTES];
            bytes[0..4].copy_from_slice(&link.parent.to_le_bytes());
            bytes[4..8].copy_from_slice(&link.record.to_le_bytes());
            bytes[8..10].copy_from_slice(&link.length.to_le_bytes());
            bytes[10..12].copy_from_slice(&link.parent_sequence.to_le_bytes());
            out.write_all(&bytes)?;
        }
        out.write_all(self.names.as_bytes())?;
        out.write_all(WIRE_END)
    }

    /// Read what [`Self::write_to`] wrote. What arrives is checked as if it
    /// came from a stranger, and no more memory is taken than has arrived.
    /// Many small reads: `input` should be buffered.
    pub fn read_from(input: &mut impl Read) -> Result<Snapshot, NtfsError> {
        fn number(input: &mut impl Read) -> Result<u64, NtfsError> {
            let mut bytes = [0u8; 8];
            input.read_exact(&mut bytes)?;
            Ok(u64::from_le_bytes(bytes))
        }
        let garbled = || NtfsError::Format("the list of the volume arrived garbled".into());

        let mut magic = [0u8; 16];
        input.read_exact(&mut magic)?;
        if &magic != WIRE_MAGIC {
            return Err(garbled());
        }
        let records = number(input)?;
        if records > u32::MAX as u64 {
            return Err(garbled());
        }
        let mut snapshot = Snapshot::default();
        for _ in 0..records {
            let mut bytes = [0u8; WIRE_NODE_BYTES];
            input.read_exact(&mut bytes)?;
            let node = Node {
                modified: u64_at(&bytes, 0).ok_or_else(garbled)?,
                size: u64_at(&bytes, 8).ok_or_else(garbled)?,
                attributes: u32_at(&bytes, 16).ok_or_else(garbled)?,
                sequence: u16_at(&bytes, 20).ok_or_else(garbled)?,
                state: bytes[22],
            };
            if node.state & !NODE_STATES != 0 {
                return Err(garbled());
            }
            snapshot.nodes.push(node);
        }
        let links = number(input)?;
        let name_bytes = number(input)?;
        if links > u32::MAX as u64 || name_bytes > u32::MAX as u64 {
            return Err(garbled());
        }
        let mut at: u64 = 0;
        let mut parent_before = 0u32;
        for _ in 0..links {
            let mut bytes = [0u8; WIRE_LINK_BYTES];
            input.read_exact(&mut bytes)?;
            let link = Link {
                parent: u32_at(&bytes, 0).ok_or_else(garbled)?,
                record: u32_at(&bytes, 4).ok_or_else(garbled)?,
                name: u32::try_from(at).map_err(|_| garbled())?,
                length: u16_at(&bytes, 8).ok_or_else(garbled)?,
                parent_sequence: u16_at(&bytes, 10).ok_or_else(garbled)?,
            };
            at += link.length as u64;
            if link.length == 0 || at > name_bytes || link.parent < parent_before {
                return Err(garbled());
            }
            parent_before = link.parent;
            snapshot.links.push(link);
        }
        if at != name_bytes {
            return Err(garbled());
        }
        let mut names = Vec::new();
        input.take(name_bytes).read_to_end(&mut names)?;
        if names.len() as u64 != name_bytes {
            return Err(NtfsError::Io(io::ErrorKind::UnexpectedEof.into()));
        }
        snapshot.names = String::from_utf8(names).map_err(|_| garbled())?;
        // Every name must begin and end between characters.
        let whole = snapshot.links.iter().all(|link| {
            let start = link.name as usize;
            snapshot.names.is_char_boundary(start)
                && snapshot
                    .names
                    .is_char_boundary(start + link.length as usize)
        });
        if !whole {
            return Err(garbled());
        }
        let mut end = [0u8; 4];
        input.read_exact(&mut end)?;
        if &end != WIRE_END {
            return Err(garbled());
        }
        Ok(snapshot)
    }
}

/// What the first record of the table says about the table itself.
struct TableOfTables {
    map: TableMap,
    /// How much of the table has ever been written: beyond that the
    /// clusters hold whatever was there before.
    bytes: u64,
}

fn locate_table<V: Read + Seek>(
    volume: &mut V,
    geometry: &Geometry,
) -> Result<TableOfTables, NtfsError> {
    // The first record is where the boot sector says the table begins.
    let mut first = TableMap::new(geometry.cluster);
    let span = (geometry.record as u64).div_ceil(geometry.cluster);
    first.extend(&[Run {
        lcn: Some(geometry.table / geometry.cluster),
        clusters: span,
    }])?;
    let mut record = first.read_record(volume, 0, geometry.record)?;
    if &record[..4] != b"FILE" || !fix_up(&mut record) {
        return format_error("the file table does not begin with its own record");
    }

    let mut map = TableMap::new(geometry.cluster);
    let mut sizes = None;
    let mut list: Option<Vec<u8>> = None;
    for attribute in attributes(&record) {
        match attribute.kind {
            DATA if !attribute.is_named() && attribute.first_vcn() == Some(0) => {
                let Some(runs) = attribute.runs() else {
                    return format_error("the file table does not say where it lies");
                };
                map.extend(&runs)?;
                sizes = attribute.real_size().zip(attribute.initialized_size());
            }
            ATTRIBUTE_LIST => {
                list = Some(match attribute.value() {
                    Some(value) => value.to_vec(),
                    None => read_value(volume, geometry, &attribute)?,
                });
            }
            _ => {}
        }
    }
    let Some((real, initialized)) = sizes else {
        return format_error("the file table does not say where it lies");
    };

    // A table in very many pieces lists the rest of them in further
    // records, which lie in the part that is known already.
    if let Some(list) = list {
        let mut further = table_pieces(&list);
        further.sort_unstable();
        for (vcn, holder) in further {
            if vcn < map.clusters() {
                continue;
            }
            if vcn != map.clusters() {
                return format_error("the file table has a gap");
            }
            let mut record = map.read_record(volume, holder, geometry.record)?;
            if &record[..4] != b"FILE" || !fix_up(&mut record) {
                return format_error("the file table has a damaged record of itself");
            }
            let runs = attributes(&record)
                .find(|attribute| {
                    attribute.kind == DATA
                        && !attribute.is_named()
                        && attribute.first_vcn() == Some(vcn)
                })
                .and_then(|attribute| attribute.runs());
            let Some(runs) = runs else {
                return format_error("the file table has a gap");
            };
            map.extend(&runs)?;
        }
    }

    let bytes = real.min(initialized);
    if bytes.div_ceil(geometry.cluster) > map.clusters() {
        return format_error("the file table is longer than its map");
    }
    Ok(TableOfTables { map, bytes })
}

/// From the attribute list of the table's own record: for every further
/// piece of the table, the first of its clusters and the record that
/// places it.
fn table_pieces(list: &[u8]) -> Vec<(u64, u64)> {
    let mut pieces = Vec::new();
    let mut at = 0usize;
    while let (Some(kind), Some(length)) = (u32_at(list, at), u16_at(list, at + 4)) {
        let length = length as usize;
        if length < 0x1A || at + length > list.len() {
            break;
        }
        let named = list[at + 6] != 0;
        if kind == DATA && !named {
            if let (Some(vcn), Some(holder)) = (u64_at(list, at + 8), u64_at(list, at + 0x10)) {
                pieces.push((vcn, holder & RECORD_NUMBER));
            }
        }
        at += length;
    }
    pieces
}

/// The value of an attribute that is kept in clusters of its own.
fn read_value<V: Read + Seek>(
    volume: &mut V,
    geometry: &Geometry,
    attribute: &Attribute<'_>,
) -> Result<Vec<u8>, NtfsError> {
    let (Some(runs), Some(size)) = (attribute.runs(), attribute.real_size()) else {
        return format_error("an attribute of the file table makes no sense");
    };
    if size > MAX_ATTRIBUTE_LIST_BYTES {
        return format_error("an attribute of the file table is impossibly long");
    }
    let mut map = TableMap::new(geometry.cluster);
    map.extend(&runs)?;
    let whole = size.div_ceil(geometry.cluster) * geometry.cluster;
    if whole > map.bytes {
        return format_error("an attribute of the file table makes no sense");
    }
    let mut buffer = Buffer::new(whole as usize);
    map.read(volume, 0, buffer.bytes())?;
    Ok(buffer.bytes()[..size as usize].to_vec())
}

/// Read the file table of a volume.
///
/// A volume in use is written to while it is read, so a record may be
/// caught half written. Such a record is read again; when it is damaged
/// for good, so that nobody can say what is missing, there is no snapshot.
pub fn read_snapshot<V: Read + Seek>(
    volume: &mut V,
    cancel: &AtomicBool,
) -> Result<Snapshot, NtfsError> {
    let mut boot = Buffer::new(Buffer::ALIGN);
    volume.seek(SeekFrom::Start(0))?;
    volume.read_exact(boot.bytes())?;
    let geometry = Geometry::parse(boot.bytes())?;
    let table = locate_table(volume, &geometry)?;

    let record = geometry.record as u64;
    let records = table.bytes / record;
    if records > u32::MAX as u64 {
        return format_error("the volume has more files than can be counted");
    }
    // Whole clusters and whole records at a time.
    let unit = geometry.cluster.max(record);
    let chunk = (CHUNK_BYTES / unit).max(1) * unit;
    let mut buffer = Buffer::new(chunk as usize);
    let mut snapshot = Snapshot::of(records as u32);
    let mut torn: Vec<u32> = Vec::new();
    let mut offset = 0u64;
    while offset < table.bytes {
        if cancel.load(Ordering::Relaxed) {
            return Err(NtfsError::Cancelled);
        }
        let wanted = (table.bytes - offset).min(chunk);
        let whole = (wanted.div_ceil(geometry.cluster) * geometry.cluster) as usize;
        let bytes = &mut buffer.bytes()[..whole];
        table.map.read(volume, offset, bytes)?;
        let first = offset / record;
        for (index, bytes) in bytes
            .chunks_exact_mut(geometry.record)
            .take((wanted / record) as usize)
            .enumerate()
        {
            let number = (first + index as u64) as u32;
            if !snapshot.take(number, bytes) {
                torn.push(number);
            }
        }
        offset += chunk;
    }
    for number in torn {
        let mut whole = false;
        for look in 0..SECOND_LOOKS {
            if cancel.load(Ordering::Relaxed) {
                return Err(NtfsError::Cancelled);
            }
            // What is being written is whole a moment later.
            std::thread::sleep(std::time::Duration::from_millis(5 << look));
            let mut bytes = table
                .map
                .read_record(volume, number as u64, geometry.record)?;
            if snapshot.take(number, &mut bytes) {
                whole = true;
                break;
            }
        }
        if !whole {
            return format_error("the file table has a damaged record");
        }
    }
    snapshot.finish();
    Ok(snapshot)
}

/// Send what the snapshot holds below the folder with record `start`, which
/// is the folder `root`, as the listings the ordinary walk would send: one
/// for every folder, a folder before the folders in it, under the same
/// rules for what is listed and what is read.
///
/// `special` is asked about entries that the table alone cannot judge
/// (links, placeholders for files kept elsewhere): it is given the folder
/// and the name, and answers as the walk would have.
///
/// When `start` is no folder of the snapshot, `root` is reported as a
/// folder that could not be read, so that nobody takes what is in it for
/// deleted.
///
/// Returns the number of entries sent, or `None` when the walk was called
/// off or nobody listens any more.
#[allow(clippy::too_many_arguments)]
pub fn list(
    snapshot: &Snapshot,
    start: u32,
    root: &str,
    excluder: &Excluder,
    options: &WalkOptions,
    out: &Sender<Listing>,
    cancel: &AtomicBool,
    before_read: &dyn Fn(&str),
    special: &dyn Fn(&str, &str) -> Option<Meta>,
) -> Option<u64> {
    if !snapshot.is_dir(start) {
        let unread = Listing {
            dir: root.to_string(),
            entries: Vec::new(),
            error: Some(io::ErrorKind::InvalidData),
        };
        out.send(unread).ok()?;
        return Some(0);
    }
    let mut sent = 0u64;
    // No folder twice, whatever a damaged table may claim.
    let mut visited = vec![false; snapshot.nodes.len()];
    let mut stack = vec![(start, root.to_string())];
    while let Some((record, dir)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        match visited.get_mut(record as usize) {
            Some(seen) if !*seen => *seen = true,
            _ => continue,
        }
        before_read(&dir);
        let mut entries = Vec::new();
        for entry in snapshot.children(record) {
            if !name_is_listed(&dir, entry.name, excluder, options) {
                continue;
            }
            let meta = if entry.special {
                special(&dir, entry.name)
            } else {
                let seen = Seen {
                    is_dir: entry.is_dir,
                    size: entry.size,
                    mtime: entry.mtime,
                    hidden: entry.attributes & (ATTRIBUTE_HIDDEN | ATTRIBUTE_SYSTEM) != 0,
                    reparse: false,
                    online: !entry.is_dir
                        && entry.attributes
                            & (ATTRIBUTE_OFFLINE
                                | ATTRIBUTE_RECALL_ON_OPEN
                                | ATTRIBUTE_RECALL_ON_DATA_ACCESS)
                            != 0,
                };
                admit(entry.name, seen, options)
            };
            let Some(meta) = meta else {
                continue;
            };
            if meta.is_dir {
                stack.push((entry.record, join_path(&dir, entry.name)));
            }
            entries.push((entry.name.to_string(), meta));
        }
        sent += entries.len() as u64;
        let listing = Listing {
            dir,
            entries,
            error: None,
        };
        if out.send(listing).is_err() {
            return None;
        }
    }
    Some(sent)
}

#[cfg(test)]
mod tests;
