//! Files that cloud storage keeps online.
//!
//! OneDrive, Google Drive, Dropbox, iCloud Drive and their kind show a
//! folder in which not every file is on the computer: a file that is *kept
//! online* has its name, size and date here and its contents elsewhere,
//! and reading it fetches them. Its name is found like any other. Its
//! contents can only be found if they were read once, and they cannot be
//! read without coming here; what can be avoided is that they stay.
//!
//! So such a file is read through a copy ([`fetch`]): its bytes are read
//! from beginning to end, once, into a file of the index's own; the
//! original is given back to the cloud right away, if reading has brought
//! it to the computer at all; the text is taken from the copy, and the
//! copy is deleted. One file at a time is on the computer for the seconds
//! this takes, and none stays that was not here before. What the index
//! holds of a file stays true while the file is the same, wherever its
//! contents are kept (see [`crate::table::Meta::online`]).
//!
//! What "kept online" means is the system's business:
//!
//! - **Windows.** Placeholders of the cloud files filter, which OneDrive,
//!   Dropbox, iCloud and most others use: the file carries an attribute
//!   that says reading it recalls its contents. Reading is first tried in
//!   a way that asks for the contents without having them stored
//!   (`FILE_FLAG_OPEN_NO_RECALL`); few providers allow that, so where the
//!   contents were stored all the same, the file is turned back into a
//!   placeholder afterwards: directly (`CfDehydratePlaceholder`, under a
//!   lock that gives way to any other program that opens the file), or,
//!   where that is not to be had, by marking the file as not needed here
//!   (what `attrib +U` and "Free up space" in the Explorer do), which
//!   the provider acts on a moment later. These functions are given a
//!   long path with `\\?\` in front, as `std::fs` gives it, or they do
//!   not find the file.
//!
//!   Google Drive for desktop does not go through that filter. What it
//!   streams is on a drive of its own (`G:`), and nothing about a file
//!   there says where its contents are: they are fetched when the file is
//!   read, into a cache that Google Drive looks after. So every file on
//!   such a drive counts as kept online, as on a mount of Linux; the
//!   drive is told by its volume (see [`crate::cloudfolders`]), and
//!   reading through it leaves nothing behind that would be this
//!   program's to give back.
//! - **macOS.** Dataless files (`SF_DATALESS`): iCloud Drive and every
//!   provider under `~/Library/CloudStorage`. Reading materialises the
//!   file; it is evicted afterwards (`evictUbiquitousItemAtURL`, what
//!   "Remove Download" in the Finder does).
//! - **Linux** has no placeholders. A cloud drive is a mounted file system
//!   there (`rclone mount` and others), told by its type in the list of
//!   mounts; reading through it leaves nothing behind that would be this
//!   program's to give back.
//!
//! A file that somebody wants on the computer — pinned ("Always keep on
//! this device"), or open in another program — is not given back, and a
//! provider that refuses to take a file back is not asked for another
//! one: see [`Kept`].

use std::fmt;
use std::fs::{File, Metadata};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime};

/// The name of the note that says which file is being fetched: if the
/// program ends before it has given the file back, the next start does.
const NOTE: &str = "fetching";
/// The copies are named `<id>.<extension>`, and this begins the name of
/// one that is being written.
const COPY_PREFIX: &str = "copy-";
/// How long a provider is given to take a file back before it counts as
/// having refused. Some do it themselves, a moment after they were asked.
const RELEASE_PATIENCE: Duration = Duration::from_secs(20);
/// By how much the date of a file may differ after it was read for it to
/// count as the same file.
const MTIME_SLACK_NS: i64 = 1_000_000;
/// A path this long (in UTF-16, with its NUL) is found by the functions of
/// Windows only with `\\?\` in front, unless the computer is set to allow
/// long paths, which few are: `MAX_PATH` is 260, and some functions stop
/// at 248. The same bound as that of `std::fs`, which puts the prefix in
/// front of such paths itself.
#[cfg(windows)]
const LONG_PATH: usize = 248;

/// The `\\?\` form of an absolute Windows path, in UTF-16 without the NUL,
/// as `std::fs` makes it: `C:\a` is `\\?\C:\a`, `\\server\share\a` is
/// `\\?\UNC\server\share\a`, `\\.\C:\a` is `\\?\C:\a`. A path that has the
/// prefix already, or is none of these, is left as it is. The prefix also
/// stops Windows from tidying the path (`/` for `\`, `.` and `..`, dots and
/// spaces at the end of a name), so it goes in front of one that has been
/// tidied: what [`std::path::absolute`] gives.
#[cfg(any(windows, test))]
fn verbatim(absolute: &[u16]) -> Vec<u16> {
    const SEP: u16 = b'\\' as u16;
    const QUERY: u16 = b'?' as u16;
    const DOT: u16 = b'.' as u16;
    const COLON: u16 = b':' as u16;
    let (prefix, rest) = match absolute {
        [SEP, SEP, QUERY, SEP, ..] | [SEP, QUERY, QUERY, SEP, ..] => ("", absolute),
        [_, COLON, SEP, ..] => (r"\\?\", absolute),
        [SEP, SEP, DOT, SEP, rest @ ..] => (r"\\?\", rest),
        [SEP, SEP, rest @ ..] => (r"\\?\UNC\", rest),
        _ => ("", absolute),
    };
    prefix.encode_utf16().chain(rest.iter().copied()).collect()
}

/// What a system does about files that are kept online. The engine uses
/// the system's own ([`system`]); tests bring a stand-in.
pub trait CloudFiles: Send + Sync + fmt::Debug {
    /// Are the contents of this file kept elsewhere just now, so that
    /// reading it fetches them? `metadata` is the file's own (not that of
    /// a link's target).
    fn is_online(&self, path: &Path, metadata: &Metadata) -> bool;

    /// Open a file that is kept online, to be read once from beginning to
    /// end.
    fn open(&self, path: &Path) -> io::Result<File> {
        File::open(path)
    }

    /// Where the system knows a way of reading that asks for the contents
    /// without having them stored on the computer: open the file that way.
    /// It is tried first, and whatever goes wrong with it, the file is
    /// read once more through [`CloudFiles::open`].
    fn open_gently(&self, _path: &Path) -> Option<io::Result<File>> {
        None
    }

    /// How much room there is on the volume that holds `path`, if that
    /// can be told.
    fn free_space(&self, path: &Path) -> Option<u64> {
        free_space(path)
    }

    /// Called once on a thread that is going to read files which are
    /// kept online.
    fn prepare_thread(&self) {}

    /// The contents of this file came to the computer because it was read
    /// just now: give the space back. The file stays where it is, kept
    /// online as it was before.
    fn release(&self, path: &Path) -> io::Result<Released>;

    /// Does reading this file, which is kept online, bring its contents
    /// to the folder it is in, so that there has to be room for them, and
    /// so that they stay until they are given back?
    fn fetches_in_place(&self, _path: &Path) -> bool {
        true
    }

    /// Look again at what is kept online where (before a folder is gone
    /// through).
    fn refresh(&self) {}

    /// Is listing this folder a question to a server, as it is on a cloud
    /// drive that is mounted? Such folders are gone through after all the
    /// others: one answer can take as long as a whole disk of the ordinary
    /// kind.
    fn is_far(&self, _dir: &Path) -> bool {
        false
    }
}

/// What became of the request to give a file's space back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Released {
    /// Its contents are online only again, or will be in a moment: the
    /// provider was asked, and [`fetch`] waits to see it done.
    Yes,
    /// It stays on the computer because somebody wants it there.
    Wanted(&'static str),
}

/// Why a file that was fetched is still on the computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kept {
    /// Somebody wants it here: it is pinned, or in use. Nothing is wrong.
    Wanted(&'static str),
    /// The provider would not take it back. Fetching more from the same
    /// place would fill the disk one file at a time.
    Refused(String),
}

/// A file's contents, fetched: a copy of them that is deleted when this
/// goes.
#[derive(Debug)]
pub struct Fetched {
    copy: PathBuf,
    /// How much was read.
    pub bytes: u64,
    /// `Some`: the original is on the computer now, and why.
    pub kept: Option<Kept>,
}

impl Fetched {
    /// Where the copy is.
    pub fn path(&self) -> &Path {
        &self.copy
    }
}

impl Drop for Fetched {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_file(&self.copy) {
            if e.kind() != io::ErrorKind::NotFound {
                log::warn!("cannot delete {}: {e}", self.copy.display());
            }
        }
    }
}

/// Why a file was not fetched.
#[derive(Debug)]
pub enum FetchError {
    /// It is not the file that was to be fetched any more: changed, gone,
    /// or no file at all.
    Changed,
    /// Its contents are on the computer: there is nothing to fetch, and
    /// it can be read like any other file.
    Here,
    /// Fetching was called off.
    CalledOff,
    /// The contents could not be had: no connection, the provider is not
    /// running, the disk is full.
    Io(io::Error),
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FetchError::Changed => write!(f, "the file has changed"),
            FetchError::Here => write!(f, "the file is on this computer"),
            FetchError::CalledOff => write!(f, "called off"),
            FetchError::Io(e) => write!(f, "{e}"),
        }
    }
}

/// What is to be fetched: a file as it was listed.
#[derive(Clone, Copy, Debug)]
pub struct Wanted<'a> {
    pub path: &'a Path,
    /// Names the copy.
    pub id: u64,
    pub size: u64,
    /// Nanoseconds since the Unix epoch.
    pub mtime: i64,
}

/// Fetch the contents of a file that is kept online into a copy in `dir`,
/// and give the original back to the cloud if reading brought it here.
///
/// `cancel` is looked at between pieces; a file that was partly fetched
/// when it is set is given back as well.
pub fn fetch(
    files: &dyn CloudFiles,
    wanted: Wanted,
    dir: &Path,
    cancel: &AtomicBool,
) -> Result<Fetched, FetchError> {
    let path = wanted.path;
    if !same_file(files, &wanted)?.is_online {
        return Err(FetchError::Here);
    }
    std::fs::create_dir_all(dir).map_err(FetchError::Io)?;
    let copy = dir.join(copy_name(wanted.id, path));
    // Before the first byte is asked for: from here on the file may be on
    // the computer because of us.
    let note = dir.join(NOTE);
    std::fs::write(&note, path.to_string_lossy().as_bytes()).map_err(FetchError::Io)?;
    let read = read_into(files, &wanted, &copy, cancel);
    // Whatever became of the copy, the original goes back. (Its date may
    // have moved by less than it is kept to elsewhere: providers on a
    // Mac do that to a file the first time they bring it back.)
    let kept = match same_file_about(files, &wanted, MTIME_SLACK_NS) {
        Ok(now) if now.is_online => None,
        Ok(_) => give_back(files, path),
        // Not ours to touch any more.
        Err(_) => None,
    };
    let _ = std::fs::remove_file(&note);
    match read {
        Ok(bytes) => Ok(Fetched { copy, bytes, kept }),
        Err(e) => {
            let _ = std::fs::remove_file(&copy);
            if let Some(Kept::Refused(why)) = kept {
                log::warn!("{}: not given back to the cloud: {why}", path.display());
            }
            Err(e)
        }
    }
}

struct Seen {
    is_online: bool,
}

/// Is the file at the path still the one that is wanted, and where are
/// its contents?
fn same_file(files: &dyn CloudFiles, wanted: &Wanted) -> Result<Seen, FetchError> {
    same_file_about(files, wanted, 0)
}

fn same_file_about(
    files: &dyn CloudFiles,
    wanted: &Wanted,
    slack_ns: i64,
) -> Result<Seen, FetchError> {
    let metadata = std::fs::symlink_metadata(wanted.path).map_err(|_| FetchError::Changed)?;
    let mtime = metadata.modified().map(time_ns).unwrap_or(0);
    if !metadata.is_file()
        || metadata.len() != wanted.size
        || mtime.abs_diff(wanted.mtime) > slack_ns.unsigned_abs()
    {
        return Err(FetchError::Changed);
    }
    Ok(Seen {
        is_online: files.is_online(wanted.path, &metadata),
    })
}

fn time_ns(time: SystemTime) -> i64 {
    crate::walk::system_time_ns(time)
}

/// `copy-<id>.<extension>`: readers look at the extension of a file now
/// and then, and nothing else of the name is the copy's business.
fn copy_name(id: u64, path: &Path) -> String {
    let extension: String = path
        .extension()
        .and_then(|extension| extension.to_str())
        .filter(|extension| {
            extension.len() <= 16 && extension.chars().all(|c| c.is_ascii_alphanumeric())
        })
        .map(|extension| format!(".{extension}"))
        .unwrap_or_default();
    format!("{COPY_PREFIX}{id}{extension}")
}

fn read_into(
    files: &dyn CloudFiles,
    wanted: &Wanted,
    copy: &Path,
    cancel: &AtomicBool,
) -> Result<u64, FetchError> {
    if let Some(Ok(source)) = files.open_gently(wanted.path) {
        match copy_from(source, wanted, copy, cancel) {
            // A file of nothing but zeros is what a placeholder holds on
            // the disk: not to be taken for the contents.
            Ok((bytes, false)) => return Ok(bytes),
            Ok((_, true)) => {}
            Err(FetchError::CalledOff) => return Err(FetchError::CalledOff),
            Err(e) => log::debug!(
                "{}: not read without storing it ({e}); reading it the ordinary way",
                wanted.path.display()
            ),
        }
    }
    let source = files.open(wanted.path).map_err(FetchError::Io)?;
    copy_from(source, wanted, copy, cancel).map(|(bytes, _)| bytes)
}

/// Copy all of `source`. Returns how much there was, and whether all of
/// it was zeros.
fn copy_from(
    mut source: File,
    wanted: &Wanted,
    copy: &Path,
    cancel: &AtomicBool,
) -> Result<(u64, bool), FetchError> {
    let mut options = File::options();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // The user's document, for the user alone.
        options.mode(0o600);
    }
    let mut out = options.open(copy).map_err(FetchError::Io)?;
    let mut buffer = vec![0u8; 256 << 10];
    let mut total = 0u64;
    let mut zeros = true;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(FetchError::CalledOff);
        }
        let n = match source.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(FetchError::Io(e)),
        };
        total += n as u64;
        if total > wanted.size {
            // Longer than it was listed: somebody is writing to it.
            return Err(FetchError::Changed);
        }
        zeros = zeros && buffer[..n].iter().all(|byte| *byte == 0);
        out.write_all(&buffer[..n]).map_err(FetchError::Io)?;
    }
    if total != wanted.size {
        return Err(FetchError::Changed);
    }
    out.flush().map_err(FetchError::Io)?;
    Ok((total, zeros))
}

/// Ask for the space of a file back, and see that it was given.
fn give_back(files: &dyn CloudFiles, path: &Path) -> Option<Kept> {
    match files.release(path) {
        Ok(Released::Wanted(why)) => Some(Kept::Wanted(why)),
        Ok(Released::Yes) => {
            let asked = Instant::now();
            loop {
                match std::fs::symlink_metadata(path) {
                    Ok(metadata) if !files.is_online(path, &metadata) => {}
                    // Online again, or gone: nothing of it is here.
                    _ => return None,
                }
                if asked.elapsed() >= RELEASE_PATIENCE {
                    return Some(Kept::Refused(
                        "the file is still on this computer after its space was given back"
                            .to_string(),
                    ));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        Err(e) => Some(Kept::Refused(e.to_string())),
    }
}

/// [`recover`], once for a folder in the life of this process: whoever
/// asks while it is being done waits, and whoever asks later has nothing
/// to wait for. (The copies of a fetch that is under way are not left
/// behind by anybody.)
pub fn recover_once(files: &dyn CloudFiles, dir: &Path) {
    static DONE: parking_lot::Mutex<Vec<PathBuf>> = parking_lot::Mutex::new(Vec::new());
    let mut done = DONE.lock();
    if !done.iter().any(|known| known == dir) {
        recover(files, dir);
        done.push(dir.to_path_buf());
    }
}

/// Tidy up after a run that ended in the middle: a file that was being
/// fetched is given back, if it is on the computer and nobody has pinned
/// it since, and copies that were left behind are deleted.
pub fn recover(files: &dyn CloudFiles, dir: &Path) {
    let note = dir.join(NOTE);
    if let Ok(bytes) = std::fs::read(&note) {
        let path = PathBuf::from(String::from_utf8_lossy(&bytes).into_owned());
        if let Ok(metadata) = std::fs::symlink_metadata(&path) {
            if metadata.is_file() && !files.is_online(&path, &metadata) {
                match give_back(files, &path) {
                    None => log::info!(
                        "{}: given back to the cloud (it was being read when Anything ended)",
                        path.display()
                    ),
                    Some(kept) => {
                        log::info!("{}: stays on this computer: {kept:?}", path.display())
                    }
                }
            }
        }
        let _ = std::fs::remove_file(&note);
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(COPY_PREFIX))
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// How much room there is on the volume that holds `path`.
pub fn free_space(path: &Path) -> Option<u64> {
    sys::free_space(path)
}

/// What this system does about files that are kept online.
pub fn system() -> Arc<dyn CloudFiles> {
    static SYSTEM: OnceLock<Arc<System>> = OnceLock::new();
    SYSTEM.get_or_init(|| Arc::new(System::default())).clone()
}

/// Would reading the file at `path` bring its contents to the computer,
/// to stay? Asked right before a file is read like any other: it may have
/// been moved out since it was listed.
pub fn stays_when_read(path: &Path) -> bool {
    let files = system();
    files.fetches_in_place(path)
        && std::fs::symlink_metadata(path).is_ok_and(|metadata| files.is_online(path, &metadata))
}

/// The system's own way.
#[derive(Debug, Default)]
pub struct System {
    #[cfg(target_os = "linux")]
    mounts: sys::Mounts,
    #[cfg(windows)]
    drives: sys::Drives,
}

impl CloudFiles for System {
    fn is_online(&self, path: &Path, metadata: &Metadata) -> bool {
        #[cfg(target_os = "linux")]
        {
            let _ = path;
            self.mounts.holds(metadata)
        }
        #[cfg(windows)]
        {
            sys::is_online(metadata) || (metadata.is_file() && self.drives.reach(path))
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            let _ = path;
            sys::is_online(metadata)
        }
    }

    fn open(&self, path: &Path) -> io::Result<File> {
        sys::open(path)
    }

    fn open_gently(&self, path: &Path) -> Option<io::Result<File>> {
        sys::open_gently(path)
    }

    fn release(&self, path: &Path) -> io::Result<Released> {
        sys::release(path)
    }

    fn prepare_thread(&self) {
        sys::prepare_thread();
    }

    fn fetches_in_place(&self, path: &Path) -> bool {
        #[cfg(windows)]
        {
            // What is read through a drive of its own is where the
            // drive's program keeps it.
            !self.drives.reach(path)
        }
        #[cfg(not(windows))]
        {
            let _ = path;
            sys::FETCHES_IN_PLACE
        }
    }

    fn refresh(&self) {
        #[cfg(target_os = "linux")]
        self.mounts.refresh();
        #[cfg(windows)]
        self.drives.refresh();
    }

    fn is_far(&self, dir: &Path) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.mounts.reach(dir)
        }
        #[cfg(windows)]
        {
            // Placeholders are listed from the disk; a drive of its own
            // is listed by the program that shows it.
            self.drives.reach(dir)
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            // Placeholders are listed from the disk.
            let _ = dir;
            false
        }
    }
}

#[cfg(windows)]
mod sys {
    use std::fs::{File, Metadata, OpenOptions};
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::path::Path;
    use std::sync::OnceLock;

    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetLogicalDrives, SetFileAttributesW,
    };
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
    };

    use super::Released;

    /// The list of drives is made again when it is this old and somebody
    /// asks.
    const FRESH: Duration = Duration::from_secs(10);
    /// And when it is this old and somebody asks about a drive letter
    /// that was not there when it was made.
    const FRESH_FOR_A_NEW_DRIVE: Duration = Duration::from_secs(1);

    /// The drives on which cloud storage shows what it streams (Google
    /// Drive for desktop): where they are. Every file on one of them is
    /// kept online, as far as anybody can tell.
    #[derive(Debug, Default)]
    pub struct Drives {
        known: parking_lot::RwLock<Option<Known>>,
    }

    #[derive(Debug)]
    struct Known {
        made: Instant,
        /// The drive letters there were, a bit for each.
        letters: u32,
        roots: Vec<String>,
    }

    impl Drives {
        /// Is the file or folder on one of them, going by where it is?
        pub fn reach(&self, path: &Path) -> bool {
            let Some(path) = path.to_str() else {
                return false;
            };
            let question = |known: &Known| {
                known
                    .roots
                    .iter()
                    .any(|root| crate::cloudfolders::is_within_drive(path, root))
            };
            if let Some(known) = &*self.known.read() {
                // A drive that came since the list was made is looked at
                // before anything on it is taken for a file of a disk:
                // Google Drive may well start after this program does.
                let new_drive = crate::cloudfolders::drive_bit(path)
                    .is_some_and(|bit| known.letters & bit == 0);
                if !new_drive || known.made.elapsed() < FRESH_FOR_A_NEW_DRIVE {
                    return question(known);
                }
            }
            self.look();
            self.known.read().as_ref().is_some_and(question)
        }

        pub fn refresh(&self) {
            let fresh = self
                .known
                .read()
                .as_ref()
                .is_some_and(|known| known.made.elapsed() < FRESH);
            if !fresh {
                self.look();
            }
        }

        fn look(&self) {
            // SAFETY: no arguments.
            let letters = unsafe { GetLogicalDrives() };
            let roots: Vec<String> = crate::cloudfolders::stream_drives()
                .into_iter()
                .filter_map(|drive| drive.path.to_str().map(str::to_string))
                .collect();
            let mut known = self.known.write();
            let before = known.as_ref().map_or(&[][..], |known| &known.roots);
            if before != roots {
                log::info!("drives of cloud storage: {roots:?}");
            }
            *known = Some(Known {
                made: Instant::now(),
                letters,
                roots,
            });
        }
    }

    const ATTRIBUTE_OFFLINE: u32 = 0x1000;
    const ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
    const ATTRIBUTE_PINNED: u32 = 0x0008_0000;
    const ATTRIBUTE_UNPINNED: u32 = 0x0010_0000;
    const ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
    /// The attributes that `SetFileAttributesW` takes of those a file
    /// reports.
    const SETTABLE: u32 = 0x1 | 0x2 | 0x4 | 0x20 | 0x80 | 0x100 | 0x1000 | 0x2000;
    const FLAG_OPEN_NO_RECALL: u32 = 0x0010_0000;
    const FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;
    const SHARE_ALL: u32 = 0x7;
    /// `CF_OPEN_FILE_FLAG_EXCLUSIVE | CF_OPEN_FILE_FLAG_WRITE_ACCESS`.
    const OPEN_EXCLUSIVE_FOR_WRITING: u32 = 0x1 | 0x2;

    // What the cloud files filter answers, as the Win32 errors its
    // HRESULTs are made of.
    const NOT_A_CLOUD_FILE: u32 = 376;
    const NOT_IN_SYNC: u32 = 377;
    const NOT_UNDER_SYNC_ROOT: u32 = 390;
    const IN_USE: u32 = 391;
    const PINNED: u32 = 392;
    const SHARING_VIOLATION: u32 = 32;
    const LOCK_VIOLATION: u32 = 33;
    const USER_MAPPED_FILE: u32 = 1224;
    const OPLOCK_NOT_GRANTED: u32 = 300;
    const NOT_A_SYNC_ROOT: u32 = 405;
    /// `CF_SYNC_ROOT_INFO_STANDARD`: what a folder was registered with.
    const INFO_STANDARD: i32 = 1;
    /// `CF_HYDRATION_POLICY_MODIFIER_AUTO_DEHYDRATION_ALLOWED`.
    const AUTO_DEHYDRATION_ALLOWED: u16 = 0x4;

    /// The Win32 error in an HRESULT, if it is made of one.
    fn win32_of(hresult: i32) -> Option<u32> {
        let bits = hresult as u32;
        (bits & 0xFFFF_0000 == 0x8007_0000).then_some(bits & 0xFFFF)
    }

    /// Placeholders (OneDrive "online-only" and every other provider that
    /// uses the cloud files filter), and files that other software marks
    /// as kept elsewhere.
    pub fn is_online(metadata: &Metadata) -> bool {
        attributes_online(metadata.file_attributes())
    }

    pub fn attributes_online(attributes: u32) -> bool {
        attributes
            & (ATTRIBUTE_OFFLINE | ATTRIBUTE_RECALL_ON_OPEN | ATTRIBUTE_RECALL_ON_DATA_ACCESS)
            != 0
    }

    pub fn open(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            .share_mode(SHARE_ALL)
            .custom_flags(FLAG_SEQUENTIAL_SCAN)
            .open(path)
    }

    /// "The file data is requested, but it should continue to be located
    /// in remote storage": a provider that allows it hands the contents
    /// through without storing them. Most store them as for any other
    /// reader, and some versions of Windows refuse this way of opening.
    pub fn open_gently(path: &Path) -> Option<io::Result<File>> {
        Some(
            OpenOptions::new()
                .read(true)
                .share_mode(SHARE_ALL)
                .custom_flags(FLAG_OPEN_NO_RECALL | FLAG_SEQUENTIAL_SCAN)
                .open(path),
        )
    }

    pub fn prepare_thread() {}

    /// The functions of `cldapi.dll` that turn a file back into a
    /// placeholder, and the one that says whether they may. Looked up
    /// when they are first needed: a Windows without cloud files has no
    /// such library, and the program has to start there too.
    struct CloudApi {
        sync_root_info: unsafe extern "system" fn(
            path: *const u16,
            class: i32,
            buffer: *mut core::ffi::c_void,
            length: u32,
            returned: *mut u32,
        ) -> i32,
        open_with_oplock:
            unsafe extern "system" fn(path: *const u16, flags: u32, handle: *mut HANDLE) -> i32,
        dehydrate: unsafe extern "system" fn(
            file: HANDLE,
            offset: i64,
            length: i64,
            flags: u32,
            overlapped: *mut core::ffi::c_void,
        ) -> i32,
        close: unsafe extern "system" fn(handle: HANDLE),
    }

    fn cloud_api() -> Option<&'static CloudApi> {
        static FOUND: OnceLock<Option<CloudApi>> = OnceLock::new();
        FOUND
            .get_or_init(|| {
                let name: Vec<u16> = "cldapi.dll\0".encode_utf16().collect();
                // SAFETY: a NUL-terminated name, looked for in the
                // system's folder only. The library stays loaded.
                let library = unsafe {
                    LoadLibraryExW(
                        name.as_ptr(),
                        std::ptr::null_mut(),
                        LOAD_LIBRARY_SEARCH_SYSTEM32,
                    )
                };
                if library.is_null() {
                    return None;
                }
                let find = |name: &core::ffi::CStr| {
                    // SAFETY: the library is loaded, the name is
                    // NUL-terminated.
                    unsafe { GetProcAddress(library, name.as_ptr().cast()) }
                };
                let info = find(c"CfGetSyncRootInfoByPath")?;
                let open = find(c"CfOpenFileWithOplock")?;
                let dehydrate = find(c"CfDehydratePlaceholder")?;
                let close = find(c"CfCloseHandle")?;
                // SAFETY: these are the signatures the functions are
                // documented with (cfapi.h).
                unsafe {
                    Some(CloudApi {
                        sync_root_info: std::mem::transmute::<
                            unsafe extern "system" fn() -> isize,
                            unsafe extern "system" fn(
                                *const u16,
                                i32,
                                *mut core::ffi::c_void,
                                u32,
                                *mut u32,
                            ) -> i32,
                        >(info),
                        open_with_oplock: std::mem::transmute::<
                            unsafe extern "system" fn() -> isize,
                            unsafe extern "system" fn(*const u16, u32, *mut HANDLE) -> i32,
                        >(open),
                        dehydrate: std::mem::transmute::<
                            unsafe extern "system" fn() -> isize,
                            unsafe extern "system" fn(
                                HANDLE,
                                i64,
                                i64,
                                u32,
                                *mut core::ffi::c_void,
                            ) -> i32,
                        >(dehydrate),
                        close: std::mem::transmute::<
                            unsafe extern "system" fn() -> isize,
                            unsafe extern "system" fn(HANDLE),
                        >(close),
                    })
                }
            })
            .as_ref()
    }

    /// A path for the functions of Windows, ending in a NUL. A long one
    /// gets `\\?\` in front, as `std::fs` gives it: without it, Windows
    /// answers that "the system cannot find the path specified" about a
    /// file that `std::fs` has just read. (A folder of OneDrive for work
    /// or school, `OneDrive - <organisation>`, makes many such paths.)
    fn wide(path: &Path) -> Vec<u16> {
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        if wide.len() >= super::LONG_PATH {
            if let Ok(absolute) = std::path::absolute(path) {
                let absolute: Vec<u16> = absolute.as_os_str().encode_wide().collect();
                wide = super::verbatim(&absolute);
                wide.push(0);
            }
        }
        wide
    }

    /// What became of an attempt to turn the file into a placeholder
    /// right now.
    enum Direct {
        Done,
        Wanted(&'static str),
        /// Not to be had this way, and why.
        Not(io::Error),
    }

    fn judge(hresult: i32) -> Direct {
        if hresult >= 0 {
            return Direct::Done;
        }
        match win32_of(hresult) {
            Some(PINNED) => Direct::Wanted("it is to be kept on this device"),
            Some(
                IN_USE | SHARING_VIOLATION | LOCK_VIOLATION | USER_MAPPED_FILE | OPLOCK_NOT_GRANTED,
            ) => Direct::Wanted("another program is using it"),
            Some(NOT_IN_SYNC) => Direct::Wanted("it has changes that are not in the cloud yet"),
            Some(NOT_A_CLOUD_FILE | NOT_UNDER_SYNC_ROOT | NOT_A_SYNC_ROOT) => {
                Direct::Wanted("its provider keeps its own store")
            }
            Some(code) => Direct::Not(io::Error::from_raw_os_error(code as i32)),
            None => Direct::Not(io::Error::other(format!(
                "error 0x{:08X} of the cloud files filter",
                hresult as u32
            ))),
        }
    }

    /// May programs other than the provider turn the files of the folder
    /// that holds this one into placeholders? Every provider says so
    /// when it registers its folder, and Windows tells whoever asks.
    ///
    /// Where they may not, `CfDehydratePlaceholder` must not be called:
    /// it does not refuse, it waits for the provider, with a lock on the
    /// file that keeps the provider from doing what is waited for.
    fn others_may_dehydrate(api: &CloudApi, path: &[u16]) -> Result<bool, i32> {
        // `CF_SYNC_ROOT_STANDARD_INFO`: the id of the folder (8 bytes),
        // then how its files are fetched, in two halves of 16 bits, the
        // second of which is the one that is asked about. The names and
        // the identity that follow take up to some five thousand bytes.
        let mut info = [0u64; 1024];
        let mut returned = 0u32;
        // SAFETY: a NUL-terminated path, and a buffer of the length that
        // is told.
        let result = unsafe {
            (api.sync_root_info)(
                path.as_ptr(),
                INFO_STANDARD,
                info.as_mut_ptr().cast(),
                std::mem::size_of_val(&info) as u32,
                &mut returned,
            )
        };
        if result < 0 {
            return Err(result);
        }
        Ok(modifier_allows(info[1]))
    }

    /// The second eight bytes of what is known of a folder: do they say
    /// that others may turn its files into placeholders?
    fn modifier_allows(policy: u64) -> bool {
        let modifier = (policy >> 16) as u16;
        modifier & AUTO_DEHYDRATION_ALLOWED != 0
    }

    /// `CfDehydratePlaceholder`, under an exclusive lock that is given up
    /// the moment another program opens the file: nobody is kept from
    /// their file, and nothing is taken from under a reader.
    fn dehydrate(api: &CloudApi, path: &[u16]) -> Direct {
        let mut handle: HANDLE = std::ptr::null_mut();
        // SAFETY: a NUL-terminated path and a place for the handle.
        let opened = unsafe {
            (api.open_with_oplock)(path.as_ptr(), OPEN_EXCLUSIVE_FOR_WRITING, &mut handle)
        };
        if opened < 0 {
            return judge(opened);
        }
        // SAFETY: the handle was just given; offset 0 and length -1 are
        // the whole file; without an overlapped structure the call
        // returns when it is done. The handle is closed once.
        let result = unsafe {
            let result = (api.dehydrate)(handle, 0, -1, 0, std::ptr::null_mut());
            (api.close)(handle);
            result
        };
        judge(result)
    }

    pub fn release(path: &Path) -> io::Result<Released> {
        let attributes = std::fs::symlink_metadata(path)?.file_attributes();
        if attributes & ATTRIBUTE_PINNED != 0 {
            return Ok(Released::Wanted("it is to be kept on this device"));
        }
        // Not a placeholder of the cloud files filter: whoever keeps this
        // file elsewhere keeps what was read of it in a store of their
        // own, and looks after that store themselves.
        const OWN_STORE: &str = "its provider keeps its own store";
        let Some(api) = cloud_api() else {
            return Ok(Released::Wanted(OWN_STORE));
        };
        let shown = path.display();
        let path = wide(path);
        match others_may_dehydrate(api, &path) {
            Ok(true) => match dehydrate(api, &path) {
                Direct::Done => {
                    log::debug!("{shown}: turned back into a placeholder");
                    return Ok(Released::Yes);
                }
                Direct::Wanted(why) => return Ok(Released::Wanted(why)),
                Direct::Not(why) => log::debug!(
                    "{shown}: not turned into a placeholder directly ({why}); marking it as \
                     not needed here"
                ),
            },
            Ok(false) => log::debug!(
                "{shown}: its provider frees the space itself; marking it as not needed here"
            ),
            Err(hresult) => match win32_of(hresult) {
                Some(NOT_A_CLOUD_FILE | NOT_UNDER_SYNC_ROOT | NOT_A_SYNC_ROOT) => {
                    return Ok(Released::Wanted(OWN_STORE))
                }
                _ => log::debug!(
                    "{shown}: what its provider allows is not known (error 0x{:08X}); marking \
                     it as not needed here",
                    hresult as u32
                ),
            },
        }
        // The way that is open to every program: say that the file is
        // not needed here, and the provider frees the space by itself.
        // SAFETY: a NUL-terminated path.
        let set = unsafe {
            SetFileAttributesW(path.as_ptr(), (attributes & SETTABLE) | ATTRIBUTE_UNPINNED)
        };
        if set == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Released::Yes)
    }

    pub fn free_space(path: &Path) -> Option<u64> {
        let path = wide(path);
        let mut free = 0u64;
        // SAFETY: a NUL-terminated path and a place for the answer.
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                path.as_ptr(),
                &mut free,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        (ok != 0).then_some(free)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn placeholders_are_told_by_their_attributes() {
            // OneDrive: never fetched, fetched, kept on purpose, freed.
            assert!(attributes_online(0x0040_1620));
            assert!(!attributes_online(0x0000_0420));
            assert!(!attributes_online(0x0008_0420));
            assert!(attributes_online(0x0050_1620));
            assert!(!attributes_online(0x20));
        }

        #[test]
        fn refusals_are_told_apart() {
            assert!(matches!(judge(0), Direct::Done));
            assert!(matches!(judge(0x8007_0188_u32 as i32), Direct::Wanted(_)));
            assert!(matches!(judge(0x8007_0179_u32 as i32), Direct::Wanted(_)));
            assert!(matches!(judge(0x8007_0178_u32 as i32), Direct::Wanted(_)));
            assert!(matches!(judge(0x8007_0005_u32 as i32), Direct::Not(_)));
            assert!(matches!(judge(0x8000_4005_u32 as i32), Direct::Not(_)));
        }

        #[test]
        fn what_a_provider_allows_is_read_from_its_registration() {
            // "Full" (2) with nothing more, with validation and streaming
            // (1 | 2), and with leave to others (4), as the bytes lie.
            assert!(!modifier_allows(u64::from_le_bytes([
                2, 0, 0, 0, 1, 0, 0, 0
            ])));
            assert!(!modifier_allows(u64::from_le_bytes([
                2, 0, 3, 0, 1, 0, 0, 0
            ])));
            assert!(modifier_allows(u64::from_le_bytes([
                2, 0, 4, 0, 1, 0, 0, 0
            ])));
            assert!(modifier_allows(u64::from_le_bytes([
                1, 0, 7, 0, 2, 0, 1, 0
            ])));
        }

        #[test]
        fn an_ordinary_file_is_not_the_clouds_to_take() {
            let tmp = tempfile::tempdir().unwrap();
            let file = tmp.path().join("a.txt");
            std::fs::write(&file, "stays").unwrap();
            // Opened the gentle way, it reads like any other.
            let mut text = String::new();
            use std::io::Read;
            open_gently(&file)
                .unwrap()
                .unwrap()
                .read_to_string(&mut text)
                .unwrap();
            assert_eq!(text, "stays");
            // Whatever this Windows answers when it is asked to take the
            // file, the file is as it was.
            if let Some(api) = cloud_api() {
                let asked = others_may_dehydrate(api, &wide(&file));
                println!(
                    "an ordinary file, asked about: {}",
                    match asked {
                        Ok(allowed) => format!("others may free its space: {allowed}"),
                        Err(code) => format!("error 0x{:08X}", code as u32),
                    }
                );
            }
            let answer = release(&file);
            println!("an ordinary file, given back: {answer:?}");
            assert!(
                matches!(answer, Ok(Released::Wanted(_))),
                "an ordinary file was taken for one of the cloud's: {answer:?}"
            );
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "stays");
            // And it is not marked as anything.
            use std::os::windows::fs::MetadataExt;
            let attributes = std::fs::metadata(&file).unwrap().file_attributes();
            assert_eq!(attributes & (ATTRIBUTE_PINNED | ATTRIBUTE_UNPINNED), 0);
        }

        /// Deeper than `MAX_PATH`, as so much of a folder of OneDrive for
        /// work is. This test has no manifest that asks for long paths, so
        /// Windows finds such a path only with `\\?\` in front, whatever
        /// the computer is set to.
        #[test]
        fn a_long_path_is_found_where_std_finds_it() {
            let tmp = tempfile::tempdir().unwrap();
            let mut dir = tmp.path().to_path_buf();
            while dir.as_os_str().len() < 300 {
                dir.push("OneDrive - A Firm With A Long Name");
            }
            std::fs::create_dir_all(&dir).unwrap();
            let file = dir.join("a.txt");
            std::fs::write(&file, "stays").unwrap();

            let given = String::from_utf16(&wide(&file)).unwrap();
            assert!(given.starts_with(r"\\?\"), "{given}");
            assert!(given.ends_with("\\a.txt\0"), "{given}");
            // A short one is given as it is.
            let short = tmp.path().join("b.txt");
            assert_eq!(
                String::from_utf16(&wide(&short)).unwrap(),
                format!("{}\0", short.display())
            );

            // Asked to give it back, Windows answers about the file, as for
            // any ordinary file: until 0.9.1 the answer was "The system
            // cannot find the path specified. (os error 3)", which stopped
            // all fetching from the folder.
            let answer = release(&file);
            assert!(
                matches!(answer, Ok(Released::Wanted(_))),
                "an ordinary file with a long path: {answer:?}"
            );
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "stays");
            use std::os::windows::fs::MetadataExt;
            let attributes = std::fs::metadata(&file).unwrap().file_attributes();
            assert_eq!(attributes & (ATTRIBUTE_PINNED | ATTRIBUTE_UNPINNED), 0);
            assert!(free_space(&dir).is_some_and(|free| free > 0));
        }
    }
}

#[cfg(target_os = "macos")]
mod sys {
    use std::fs::{File, Metadata};
    use std::io;
    use std::os::macos::fs::MetadataExt;
    use std::path::Path;

    use objc2_foundation::{NSFileManager, NSString, NSURL};

    use super::Released;

    pub const FETCHES_IN_PLACE: bool = true;

    /// `SF_DATALESS`: the contents are kept elsewhere (iCloud Drive and
    /// every provider under `~/Library/CloudStorage`).
    const DATALESS: u32 = 0x4000_0000;

    pub fn flags_online(flags: u32) -> bool {
        flags & DATALESS != 0
    }

    pub fn is_online(metadata: &Metadata) -> bool {
        flags_online(metadata.st_flags())
    }

    /// There is one way of reading a dataless file, and it materialises
    /// the file.
    pub fn open(path: &Path) -> io::Result<File> {
        File::open(path)
    }

    pub fn open_gently(_: &Path) -> Option<io::Result<File>> {
        None
    }

    extern "C" {
        fn setiopolicy_np(
            iotype: core::ffi::c_int,
            scope: core::ffi::c_int,
            policy: core::ffi::c_int,
        ) -> core::ffi::c_int;
    }

    /// Whether reading a dataless file fetches it or fails ("Resource
    /// deadlock avoided") is a policy of the process, and one that is
    /// started by `launchd`, as Anything is when it starts at login, has
    /// it set to failing. The thread that fetches says that it means it.
    pub fn prepare_thread() {
        const IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES: core::ffi::c_int = 3;
        const IOPOL_SCOPE_THREAD: core::ffi::c_int = 1;
        const IOPOL_MATERIALIZE_DATALESS_FILES_ON: core::ffi::c_int = 2;
        // SAFETY: three numbers, about this thread only.
        let result = unsafe {
            setiopolicy_np(
                IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES,
                IOPOL_SCOPE_THREAD,
                IOPOL_MATERIALIZE_DATALESS_FILES_ON,
            )
        };
        if result != 0 {
            log::debug!(
                "cannot ask for files to be fetched on this thread: {}",
                io::Error::last_os_error()
            );
        }
    }

    /// What "Remove Download" in the Finder does. It is refused for a
    /// file that is not in the cloud yet, and for one that is no cloud's.
    pub fn release(path: &Path) -> io::Result<Released> {
        let Some(path) = path.to_str() else {
            return Err(io::Error::other("the path is not Unicode"));
        };
        // (Safe functions in the version of the bindings this is built
        // with, unsafe ones in the versions before.)
        #[allow(unused_unsafe)]
        let result = unsafe {
            let url = NSURL::fileURLWithPath(&NSString::from_str(path));
            NSFileManager::defaultManager().evictUbiquitousItemAtURL_error(&url)
        };
        match result {
            Ok(()) => Ok(Released::Yes),
            Err(error) => Err(io::Error::other(error.localizedDescription().to_string())),
        }
    }

    pub fn free_space(path: &Path) -> Option<u64> {
        super::unix::free_space(path)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn dataless_files_are_told_by_their_flag() {
            assert!(flags_online(0x4000_0020));
            assert!(!flags_online(0x8000));
        }

        #[test]
        fn an_ordinary_file_is_not_the_clouds_to_take() {
            let tmp = tempfile::tempdir().unwrap();
            let file = tmp.path().join("a.txt");
            std::fs::write(&file, "stays").unwrap();
            prepare_thread();
            let answer = release(&file);
            assert!(answer.is_err(), "{answer:?}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "stays");
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod sys {
    use std::fs::File;
    #[cfg(not(target_os = "linux"))]
    use std::fs::Metadata;
    use std::io;
    use std::path::Path;

    use super::Released;

    /// What is read through a mount is where the mount keeps it, if it
    /// keeps it at all.
    pub const FETCHES_IN_PLACE: bool = false;

    pub fn open(path: &Path) -> io::Result<File> {
        File::open(path)
    }

    pub fn open_gently(_: &Path) -> Option<io::Result<File>> {
        None
    }

    pub fn prepare_thread() {}

    pub fn release(_: &Path) -> io::Result<Released> {
        Ok(Released::Wanted("it is where its mount keeps it"))
    }

    pub fn free_space(path: &Path) -> Option<u64> {
        super::unix::free_space(path)
    }

    #[cfg(not(target_os = "linux"))]
    pub fn is_online(_: &Metadata) -> bool {
        false
    }

    #[cfg(target_os = "linux")]
    pub use linux::Mounts;

    #[cfg(target_os = "linux")]
    mod linux {
        use std::fs::Metadata;
        use std::os::unix::fs::MetadataExt;
        use std::path::{Path, PathBuf};
        use std::time::{Duration, Instant};

        use parking_lot::RwLock;

        /// The list of mounts is read again when it is this old and
        /// somebody asks.
        const FRESH: Duration = Duration::from_secs(10);

        /// The cloud drives that are mounted: their devices, and where
        /// they are.
        #[derive(Debug, Default)]
        pub struct Mounts {
            known: RwLock<Option<(Instant, Drives)>>,
        }

        #[derive(Debug, Default, PartialEq, Eq)]
        pub struct Drives {
            devices: Vec<u64>,
            points: Vec<PathBuf>,
        }

        impl Mounts {
            /// Is the file on one of them?
            pub fn holds(&self, metadata: &Metadata) -> bool {
                if !metadata.is_file() {
                    return false;
                }
                self.asked(|drives| drives.devices.contains(&metadata.dev()))
            }

            /// Is the folder on one of them, going by where it is?
            pub fn reach(&self, dir: &Path) -> bool {
                self.asked(|drives| drives.points.iter().any(|point| dir.starts_with(point)))
            }

            fn asked(&self, question: impl Fn(&Drives) -> bool) -> bool {
                if let Some((_, drives)) = &*self.known.read() {
                    return question(drives);
                }
                self.refresh();
                self.known
                    .read()
                    .as_ref()
                    .is_some_and(|(_, drives)| question(drives))
            }

            pub fn refresh(&self) {
                if let Some((read, _)) = &*self.known.read() {
                    if read.elapsed() < FRESH {
                        return;
                    }
                }
                let drives = std::fs::read_to_string("/proc/self/mountinfo")
                    .map(|text| cloud_drives(&text))
                    .unwrap_or_default();
                *self.known.write() = Some((Instant::now(), drives));
            }
        }

        /// The cloud drives in a list of mounts (`/proc/self/mountinfo`):
        /// "36 35 0:52 / /mnt/drive rw,nosuid - fuse.rclone remote:
        /// rw,user_id=1000".
        pub fn cloud_drives(mountinfo: &str) -> Drives {
            let mut drives = Drives::default();
            for (device, _, point) in mountinfo
                .lines()
                .filter_map(crate::cloudfolders::cloud_mount)
            {
                let number = device.split_once(':').and_then(|(major, minor)| {
                    Some(libc::makedev(major.parse().ok()?, minor.parse().ok()?))
                });
                if let Some(number) = number {
                    drives.devices.push(number);
                    drives.points.push(point);
                }
            }
            drives.devices.sort_unstable();
            drives.devices.dedup();
            drives.points.sort_unstable();
            drives.points.dedup();
            drives
        }

        #[cfg(test)]
        mod tests {
            use super::*;

            #[test]
            fn cloud_drives_are_told_by_their_type() {
                let mounts = "\
22 28 0:21 / /sys rw,nosuid,nodev,noexec,relatime shared:7 - sysfs sysfs rw
28 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw,errors=remount-ro
512 28 0:52 / /home/me/My\\040Drive rw,nosuid,nodev,relatime shared:290 - fuse.rclone gdrive: rw,user_id=1000,group_id=1000
513 28 0:53 / /home/me/OneDrive rw,nosuid,nodev shared:291 - fuse.onedriver onedriver rw,user_id=1000
514 28 0:54 / /home/me/server rw,nosuid,nodev shared:292 - fuse.sshfs me@server: rw,user_id=1000
515 28 0:55 / /mnt/nas rw,relatime shared:293 - nfs4 nas:/export rw,vers=4.2
516 28 0:52 /sub /home/me/again rw shared:290 - fuse.rclone gdrive: rw
a line that is not one
517 28 x:y / /odd rw - fuse.rclone odd rw
";
                let drives = cloud_drives(mounts);
                assert_eq!(drives.devices, [libc::makedev(0, 52), libc::makedev(0, 53)]);
                assert_eq!(
                    drives.points,
                    ["/home/me/My Drive", "/home/me/OneDrive", "/home/me/again"].map(PathBuf::from)
                );
                assert_eq!(cloud_drives(""), Drives::default());
            }

            #[test]
            fn a_folder_is_far_when_it_is_on_a_cloud_drive() {
                let mounts = Mounts::default();
                *mounts.known.write() = Some((
                    Instant::now(),
                    cloud_drives(
                        "512 28 0:52 / /home/me/Drive rw - fuse.rclone gdrive: rw\n\
                         28 1 259:2 / / rw - ext4 /dev/nvme0n1p2 rw\n",
                    ),
                ));
                assert!(mounts.reach(Path::new("/home/me/Drive")));
                assert!(mounts.reach(Path::new("/home/me/Drive/Reports/2024")));
                assert!(!mounts.reach(Path::new("/home/me")));
                assert!(!mounts.reach(Path::new("/home/me/Drive2")));
                assert!(!mounts.reach(Path::new("/home/me/Documents")));
            }

            #[test]
            fn nothing_here_is_kept_online() {
                let tmp = tempfile::tempdir().unwrap();
                let file = tmp.path().join("a.txt");
                std::fs::write(&file, "a").unwrap();
                let mounts = Mounts::default();
                assert!(!mounts.holds(&std::fs::metadata(&file).unwrap()));
                assert!(!mounts.holds(&std::fs::metadata(tmp.path()).unwrap()));
                assert!(!mounts.reach(tmp.path()));
            }
        }
    }
}

#[cfg(unix)]
mod unix {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    pub fn free_space(path: &Path) -> Option<u64> {
        let path = CString::new(path.as_os_str().as_bytes()).ok()?;
        // SAFETY: a NUL-terminated path and a zeroed structure for the
        // answer, which is only read when the call says it filled it.
        unsafe {
            let mut stat: libc::statvfs = std::mem::zeroed();
            if libc::statvfs(path.as_ptr(), &mut stat) != 0 {
                return None;
            }
            #[allow(clippy::unnecessary_cast)]
            Some((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex;
    use std::collections::HashSet;

    /// A cloud in which files are kept online because it says so. Their
    /// contents are in the files all along; what is told apart is whether
    /// they count as being on the computer.
    #[derive(Debug, Default)]
    struct Pretend {
        online: Mutex<HashSet<PathBuf>>,
        /// What `release` answers; `None` takes the file back.
        answer: Mutex<Option<io::Result<Released>>>,
        /// Reading does not bring the file to the computer.
        streams: bool,
        /// What the gentle way of opening does, if there is one.
        gently: Option<Gently>,
        /// How often the file was opened the ordinary way.
        opened: Mutex<usize>,
        released: Mutex<Vec<PathBuf>>,
    }

    #[derive(Debug, Clone, Copy)]
    enum Gently {
        /// Hands the contents through.
        Works,
        Refused,
        /// Gives what is on the disk of a placeholder.
        Zeros,
    }

    impl Pretend {
        fn keep_online(&self, path: &Path) {
            self.online.lock().insert(path.to_path_buf());
        }

        fn has_here(&self, path: &Path) -> bool {
            !self.online.lock().contains(path)
        }
    }

    impl CloudFiles for Pretend {
        fn is_online(&self, path: &Path, _: &Metadata) -> bool {
            self.online.lock().contains(path)
        }

        fn open(&self, path: &Path) -> io::Result<File> {
            *self.opened.lock() += 1;
            if !self.streams {
                self.online.lock().remove(path);
            }
            File::open(path)
        }

        fn open_gently(&self, path: &Path) -> Option<io::Result<File>> {
            Some(match self.gently? {
                Gently::Works => File::open(path),
                Gently::Refused => Err(io::Error::other("not this way")),
                Gently::Zeros => {
                    let zeros = path.with_extension("zeros");
                    let size = std::fs::metadata(path).unwrap().len();
                    std::fs::write(&zeros, vec![0u8; size as usize]).unwrap();
                    File::open(zeros)
                }
            })
        }

        fn release(&self, path: &Path) -> io::Result<Released> {
            self.released.lock().push(path.to_path_buf());
            match self.answer.lock().take() {
                None => {
                    self.online.lock().insert(path.to_path_buf());
                    Ok(Released::Yes)
                }
                Some(answer) => answer,
            }
        }
    }

    struct Env {
        _tmp: tempfile::TempDir,
        cloud: Pretend,
        file: PathBuf,
        copies: PathBuf,
    }

    fn env(streams: bool) -> Env {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("drive").join("letter.txt");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "kept online").unwrap();
        let cloud = Pretend {
            streams,
            ..Default::default()
        };
        cloud.keep_online(&file);
        Env {
            copies: tmp.path().join("fetched"),
            _tmp: tmp,
            cloud,
            file,
        }
    }

    fn wanted(path: &Path) -> Wanted<'_> {
        let metadata = std::fs::metadata(path).unwrap();
        Wanted {
            path,
            id: 7,
            size: metadata.len(),
            mtime: time_ns(metadata.modified().unwrap()),
        }
    }

    fn fetch_it(env: &Env) -> Result<Fetched, FetchError> {
        fetch(
            &env.cloud,
            wanted(&env.file),
            &env.copies,
            &AtomicBool::new(false),
        )
    }

    fn left_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    #[test]
    fn a_file_is_read_through_a_copy_and_given_back() {
        let env = env(false);
        let fetched = fetch_it(&env).unwrap();
        assert_eq!(fetched.bytes, 11);
        assert_eq!(fetched.kept, None);
        assert_eq!(fetched.path().file_name().unwrap(), "copy-7.txt");
        assert_eq!(
            std::fs::read_to_string(fetched.path()).unwrap(),
            "kept online"
        );
        // Its contents are online only again, and the note is gone.
        assert!(!env.cloud.has_here(&env.file));
        assert_eq!(*env.cloud.released.lock(), std::slice::from_ref(&env.file));
        assert_eq!(left_in(&env.copies), ["copy-7.txt"]);
        drop(fetched);
        assert!(left_in(&env.copies).is_empty());
    }

    #[test]
    fn what_reading_does_not_bring_here_is_not_given_back() {
        let env = env(true);
        let fetched = fetch_it(&env).unwrap();
        assert_eq!(fetched.kept, None);
        assert!(env.cloud.released.lock().is_empty());
    }

    #[test]
    fn the_gentle_way_is_tried_first_and_not_trusted() {
        // It works: the file never comes to the computer.
        let mut env = env(false);
        env.cloud.gently = Some(Gently::Works);
        let fetched = fetch_it(&env).unwrap();
        assert_eq!(
            std::fs::read_to_string(fetched.path()).unwrap(),
            "kept online"
        );
        assert_eq!(*env.cloud.opened.lock(), 0);
        assert!(env.cloud.released.lock().is_empty());
        drop(fetched);

        // It is refused, or hands out what a placeholder has on the
        // disk: the file is read the ordinary way, and given back.
        for gently in [Gently::Refused, Gently::Zeros] {
            let mut env = self::env(false);
            env.cloud.gently = Some(gently);
            let fetched = fetch_it(&env).unwrap();
            assert_eq!(
                std::fs::read_to_string(fetched.path()).unwrap(),
                "kept online",
                "{gently:?}"
            );
            assert_eq!(*env.cloud.opened.lock(), 1);
            assert_eq!(env.cloud.released.lock().len(), 1);
            assert_eq!(fetched.kept, None);
        }
    }

    #[test]
    fn a_file_that_is_wanted_here_stays() {
        let env = env(false);
        *env.cloud.answer.lock() = Some(Ok(Released::Wanted("pinned")));
        let fetched = fetch_it(&env).unwrap();
        assert_eq!(fetched.kept, Some(Kept::Wanted("pinned")));
        assert!(env.cloud.has_here(&env.file));
    }

    #[test]
    fn a_refusal_is_told() {
        let env = env(false);
        *env.cloud.answer.lock() = Some(Err(io::Error::other("no")));
        let fetched = fetch_it(&env).unwrap();
        assert_eq!(fetched.kept, Some(Kept::Refused("no".into())));
        // What was read is of use all the same.
        assert_eq!(fetched.bytes, 11);
    }

    #[test]
    fn only_the_file_that_was_listed_is_fetched() {
        let env = env(false);
        let mut other = wanted(&env.file);
        other.size += 1;
        let copies = env.copies.clone();
        let cancel = AtomicBool::new(false);
        assert!(matches!(
            fetch(&env.cloud, other, &copies, &cancel),
            Err(FetchError::Changed)
        ));
        let mut other = wanted(&env.file);
        other.mtime += 1;
        assert!(matches!(
            fetch(&env.cloud, other, &copies, &cancel),
            Err(FetchError::Changed)
        ));
        let gone = env.file.with_file_name("gone.txt");
        let missing = Wanted {
            path: &gone,
            ..wanted(&env.file)
        };
        assert!(matches!(
            fetch(&env.cloud, missing, &copies, &cancel),
            Err(FetchError::Changed)
        ));
        // Nothing was asked of the cloud, and nothing is left behind.
        assert!(!env.cloud.has_here(&env.file));
        assert!(left_in(&env.copies).is_empty());

        // A file that is on the computer needs no fetching.
        env.cloud.online.lock().clear();
        assert!(matches!(fetch_it(&env), Err(FetchError::Here)));
        assert!(env.cloud.released.lock().is_empty());
    }

    #[test]
    fn a_fetch_that_is_called_off_gives_the_file_back() {
        let env = env(false);
        let fetched = fetch(
            &env.cloud,
            wanted(&env.file),
            &env.copies,
            &AtomicBool::new(true),
        );
        assert!(matches!(fetched, Err(FetchError::CalledOff)));
        assert!(!env.cloud.has_here(&env.file));
        assert!(left_in(&env.copies).is_empty());
    }

    #[test]
    fn a_run_that_ended_in_the_middle_is_tidied_up() {
        let env = env(false);
        std::fs::create_dir_all(&env.copies).unwrap();
        // As a fetch leaves things when the program is killed during it.
        env.cloud.online.lock().clear();
        std::fs::write(env.copies.join(NOTE), env.file.to_str().unwrap()).unwrap();
        std::fs::write(env.copies.join("copy-7.txt"), "kept on").unwrap();
        std::fs::write(env.copies.join("other"), "not ours").unwrap();
        recover(&env.cloud, &env.copies);
        assert!(!env.cloud.has_here(&env.file));
        assert_eq!(left_in(&env.copies), ["other"]);

        // A note about a file that is online, or gone, asks for nothing.
        std::fs::write(env.copies.join(NOTE), env.file.to_str().unwrap()).unwrap();
        recover(&env.cloud, &env.copies);
        std::fs::write(env.copies.join(NOTE), "/no/such/file").unwrap();
        recover(&env.cloud, &env.copies);
        assert_eq!(env.cloud.released.lock().len(), 1);
        assert_eq!(left_in(&env.copies), ["other"]);
        // And no folder is no trouble.
        recover(&env.cloud, &env.copies.join("none"));
    }

    #[test]
    fn long_windows_paths_get_the_prefix_that_std_gives_them() {
        let verbatim = |path: &str| {
            let units: Vec<u16> = path.encode_utf16().collect();
            String::from_utf16(&verbatim(&units)).unwrap()
        };
        assert_eq!(
            verbatim(r"C:\Users\me\OneDrive - Firm\a.txt"),
            r"\\?\C:\Users\me\OneDrive - Firm\a.txt"
        );
        assert_eq!(
            verbatim(r"\\server\share\a.txt"),
            r"\\?\UNC\server\share\a.txt"
        );
        assert_eq!(verbatim(r"\\.\C:\a.txt"), r"\\?\C:\a.txt");
        // Already in that form, or in no form that has one: as it is.
        assert_eq!(verbatim(r"\\?\C:\a.txt"), r"\\?\C:\a.txt");
        assert_eq!(
            verbatim(r"\\?\UNC\server\share\a.txt"),
            r"\\?\UNC\server\share\a.txt"
        );
        assert_eq!(verbatim(r"\??\C:\a.txt"), r"\??\C:\a.txt");
        assert_eq!(verbatim(r"a\b.txt"), r"a\b.txt");
        assert_eq!(verbatim(""), "");
    }

    #[test]
    fn copies_are_named_by_id_and_extension() {
        assert_eq!(copy_name(3, Path::new("/a/Report 2024.PDF")), "copy-3.PDF");
        assert_eq!(copy_name(3, Path::new("/a/README")), "copy-3");
        assert_eq!(copy_name(3, Path::new("/a/odd.na me")), "copy-3");
        assert_eq!(
            copy_name(3, Path::new("/a/x.averyveryverylongextension")),
            "copy-3"
        );
    }

    #[test]
    fn the_system_keeps_nothing_of_an_ordinary_folder_online() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("a.txt");
        std::fs::write(&file, "a").unwrap();
        let files = system();
        files.refresh();
        assert!(!files.is_online(&file, &std::fs::metadata(&file).unwrap()));
        assert!(!stays_when_read(&file));
        assert!(!stays_when_read(&tmp.path().join("gone.txt")));
        assert!(free_space(tmp.path()).is_some_and(|free| free > 0));
        assert!(matches!(
            fetch(
                files.as_ref(),
                wanted(&file),
                &tmp.path().join("fetched"),
                &AtomicBool::new(false)
            ),
            Err(FetchError::Here)
        ));
    }
}
