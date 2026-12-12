//! Reading directories: the parallel tree walker and the per-entry policy
//! (what is listed, what is content-indexed).

use std::fs::Metadata;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crossbeam_channel::Sender;
use parking_lot::{Condvar, Mutex};

use crate::cloud::CloudFiles;
use crate::config::{Config, Excluder};
use crate::filetypes::{
    category_for_ext, content_kind_for_name, extension_of, is_ocr_image_name, Category, ContentKind,
};
use crate::table::{join_path, Meta};

/// Files with an unrecognised extension are only tried as text below this
/// size.
const UNKNOWN_TEXT_MAX_BYTES: u64 = 8 << 20;

/// Pictures smaller than this are icons and decorations: nothing to read.
const PICTURE_MIN_BYTES: u64 = 2048;

/// Per-entry indexing policy derived from the configuration.
#[derive(Clone, Debug)]
pub struct WalkOptions {
    pub index_hidden: bool,
    pub index_contents: bool,
    pub index_unknown_as_text: bool,
    /// Pictures are read by text recognition.
    pub read_pictures: bool,
    pub max_file_size: u64,
    /// Says which files are kept online (see [`crate::cloud`]).
    pub cloud: Arc<dyn CloudFiles>,
}

impl WalkOptions {
    /// The policy of a configuration, on this system.
    pub fn from_config(config: &Config) -> WalkOptions {
        WalkOptions::with_cloud(config, crate::cloud::system())
    }

    pub fn with_cloud(config: &Config, cloud: Arc<dyn CloudFiles>) -> WalkOptions {
        WalkOptions {
            cloud,
            index_hidden: config.index_hidden,
            index_contents: config.index_contents,
            index_unknown_as_text: config.index_unknown_as_text,
            read_pictures: config.reads_pictures(),
            max_file_size: config.max_file_size_mb.saturating_mul(1 << 20),
        }
    }
}

/// The contents of one directory.
#[derive(Debug)]
pub struct Listing {
    pub dir: String,
    pub entries: Vec<(String, Meta)>,
    /// Set when the directory could not be read.
    pub error: Option<io::ErrorKind>,
}

/// Nanoseconds since the Unix epoch (negative before 1970).
pub fn system_time_ns(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_nanos()).unwrap_or(i64::MAX),
        Err(e) => i64::try_from(e.duration().as_nanos()).map_or(i64::MIN, |n| -n),
    }
}

fn mtime_of(metadata: &Metadata) -> i64 {
    metadata.modified().map(system_time_ns).unwrap_or(0)
}

#[cfg(windows)]
mod attrs {
    use std::fs::Metadata;
    use std::os::windows::fs::MetadataExt;

    const HIDDEN: u32 = 0x2;
    const SYSTEM: u32 = 0x4;
    const REPARSE_POINT: u32 = 0x400;

    pub fn hidden(m: &Metadata) -> bool {
        m.file_attributes() & (HIDDEN | SYSTEM) != 0
    }

    /// Junctions and other reparse points: following them risks loops.
    pub fn reparse(m: &Metadata) -> bool {
        m.file_attributes() & REPARSE_POINT != 0
    }
}

#[cfg(target_os = "macos")]
mod attrs {
    use std::fs::Metadata;
    use std::os::macos::fs::MetadataExt;

    /// `UF_HIDDEN`: what the Finder does not show, such as `~/Library`.
    const HIDDEN: u32 = 0x8000;

    pub fn flags_hidden(flags: u32) -> bool {
        flags & HIDDEN != 0
    }

    pub fn hidden(m: &Metadata) -> bool {
        flags_hidden(m.st_flags())
    }

    pub fn reparse(_: &Metadata) -> bool {
        false
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod attrs {
    use std::fs::Metadata;

    pub fn hidden(_: &Metadata) -> bool {
        false
    }

    pub fn reparse(_: &Metadata) -> bool {
        false
    }
}

/// Dot-files are hidden by convention on every platform.
pub fn is_hidden_name(name: &str) -> bool {
    name.starts_with('.')
}

/// How (and whether) the content of a file is indexed.
pub fn content_kind(name: &str, size: u64, options: &WalkOptions) -> Option<ContentKind> {
    if !options.index_contents || size == 0 {
        return None;
    }
    match content_kind_for_name(name) {
        // Only the beginning of plain text is read, so its size is no concern.
        Some(kind) if !kind.needs_isolation() || size <= options.max_file_size => Some(kind),
        Some(_) => None,
        None if is_ocr_image_name(name) => (options.read_pictures
            && (PICTURE_MIN_BYTES..=options.max_file_size).contains(&size))
        .then_some(ContentKind::Image),
        None => {
            if !options.index_unknown_as_text || size > UNKNOWN_TEXT_MAX_BYTES {
                return None;
            }
            // Extensions with a known non-text category (images, archives,
            // executables, …) are not worth probing.
            let known_binary = extension_of(name)
                .is_some_and(|ext| category_for_ext(&ext.to_ascii_lowercase()) != Category::Other);
            (!known_binary).then_some(ContentKind::Text)
        }
    }
}

/// What the scanner needs to know of an entry, wherever it was learnt:
/// from the folder it is listed in, or from the file table of its volume.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Seen {
    pub is_dir: bool,
    pub size: u64,
    /// Nanoseconds since the Unix epoch.
    pub mtime: i64,
    /// Marked hidden or as a system file (Windows), or hidden from the
    /// Finder (macOS).
    pub hidden: bool,
    /// A junction or another reparse point (Windows).
    pub reparse: bool,
    /// The contents are not on this computer: cloud storage keeps them
    /// online.
    pub online: bool,
}

/// May something with this name, in this folder, be listed at all?
pub(crate) fn name_is_listed(
    dir: &str,
    name: &str,
    excluder: &Excluder,
    options: &WalkOptions,
) -> bool {
    (options.index_hidden || !is_hidden_name(name)) && !excluder.is_excluded(dir, name)
}

/// The policy for a file or folder whose name is listed.
pub(crate) fn admit(name: &str, seen: Seen, options: &WalkOptions) -> Option<Meta> {
    if !options.index_hidden && seen.hidden {
        return None;
    }
    if seen.is_dir {
        // Junctions and the like are not followed: they create duplicates
        // and loops.
        (!seen.reparse).then_some(Meta {
            is_dir: true,
            size: 0,
            mtime: seen.mtime,
            kind: None,
            online: false,
        })
    } else {
        // What a file is read as does not depend on where its contents
        // are kept; how it gets read does (see `crate::cloud`).
        Some(Meta {
            is_dir: false,
            size: seen.size,
            mtime: seen.mtime,
            kind: content_kind(name, seen.size, options),
            online: seen.online,
        })
    }
}

/// The policy for one entry, given what the file system says about it
/// (without following a link).
fn classify(
    path: &Path,
    name: &str,
    file_type: std::fs::FileType,
    metadata: impl FnOnce() -> io::Result<Metadata>,
    options: &WalkOptions,
) -> Option<Meta> {
    if file_type.is_symlink() {
        // Symbolic links to files are listed (with the target's size and
        // date) but their content is indexed only at the real location.
        // Links to directories are not followed: they create duplicates and
        // loops.
        let target = std::fs::metadata(path).ok()?;
        if !target.is_file() {
            return None;
        }
        return Some(Meta {
            is_dir: false,
            size: target.len(),
            mtime: mtime_of(&target),
            kind: None,
            online: false,
        });
    }
    if !file_type.is_dir() && !file_type.is_file() {
        // Sockets, pipes, devices.
        return None;
    }
    let metadata = metadata().ok()?;
    let seen = Seen {
        is_dir: file_type.is_dir(),
        size: metadata.len(),
        mtime: mtime_of(&metadata),
        hidden: attrs::hidden(&metadata),
        reparse: attrs::reparse(&metadata),
        online: file_type.is_file() && options.cloud.is_online(path, &metadata),
    };
    admit(name, seen, options)
}

/// The policy for the entry `name` of the folder `dir`, asking the file
/// system about it. For entries that a listing from elsewhere cannot judge.
pub(crate) fn classify_path(dir: &str, name: &str, options: &WalkOptions) -> Option<Meta> {
    let path = join_path(dir, name);
    let metadata = std::fs::symlink_metadata(&path).ok()?;
    classify(
        Path::new(&path),
        name,
        metadata.file_type(),
        || Ok(metadata.clone()),
        options,
    )
}

/// List one directory, applying the exclusion rules and indexing policy.
pub fn read_listing(dir: &str, excluder: &Excluder, options: &WalkOptions) -> Listing {
    let reader = match std::fs::read_dir(dir) {
        Ok(reader) => reader,
        Err(e) => {
            return Listing {
                dir: dir.to_string(),
                entries: Vec::new(),
                error: Some(e.kind()),
            }
        }
    };
    let mut entries = Vec::new();
    for entry in reader.flatten() {
        let name = entry.file_name();
        // Names that are not valid Unicode cannot be searched for (or even
        // typed); they are skipped.
        let Some(name) = name.to_str() else { continue };
        if !name_is_listed(dir, name, excluder, options) {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let meta = classify(&entry.path(), name, file_type, || entry.metadata(), options);
        if let Some(meta) = meta {
            entries.push((name.to_string(), meta));
        }
    }
    Listing {
        dir: dir.to_string(),
        entries,
        error: None,
    }
}

struct WorkQueue {
    state: Mutex<WorkState>,
    wake: Condvar,
}

struct WorkState {
    stack: Vec<String>,
    /// Folders whose listing is a question to a server
    /// ([`crate::cloud::CloudFiles::is_far`]): gone through when there is
    /// nothing else to do.
    far: Vec<String>,
    active: usize,
    /// How many of those at work are listing a folder that is far.
    active_far: usize,
}

impl WorkState {
    /// The next folder to list, and whether it is far. Those that are
    /// near come first, all of them: one answer from a cloud drive can
    /// take as long as a thousand folders of the disk, and a walk that
    /// went into the drive as it came by would keep everything behind it
    /// waiting. While folders that are near are still being listed, and
    /// so may bring more, half the threads stay out of the far ones.
    fn next(&mut self, threads: usize) -> Option<(String, bool)> {
        if let Some(dir) = self.stack.pop() {
            return Some((dir, false));
        }
        let near_at_work = self.active > self.active_far;
        if near_at_work && self.active_far >= (threads / 2).max(1) {
            return None;
        }
        self.far.pop().map(|dir| (dir, true))
    }
}

/// Walk the trees rooted at `start` with `threads` threads, sending one
/// [`Listing`] per directory to `out`. A directory's listing is always sent
/// before the listings of its sub-directories, and folders on a cloud
/// drive that is mounted are listed after all the others.
///
/// `before_read` is invoked with each directory path just before it is read
/// (used to install file system watches without missing changes).
///
/// Returns when the walk is complete, `cancel` is set, or the receiver is
/// gone.
pub fn walk(
    start: Vec<String>,
    excluder: &Excluder,
    options: &WalkOptions,
    threads: usize,
    out: &Sender<Listing>,
    cancel: &AtomicBool,
    before_read: &(dyn Fn(&str) + Sync),
) {
    let threads = threads.max(1);
    let is_far = |dir: &str| options.cloud.is_far(Path::new(dir));
    let (far, near): (Vec<String>, Vec<String>) = start.into_iter().partition(|dir| is_far(dir));
    let queue = WorkQueue {
        state: Mutex::new(WorkState {
            stack: near,
            far,
            active: 0,
            active_far: 0,
        }),
        wake: Condvar::new(),
    };
    let stopped = AtomicBool::new(false);
    let stop = || stopped.load(Ordering::Relaxed) || cancel.load(Ordering::Relaxed);
    std::thread::scope(|scope| {
        for i in 0..threads {
            let builder = std::thread::Builder::new().name(format!("walk-{i}"));
            let spawned = builder.spawn_scoped(scope, || loop {
                let dir = {
                    let mut state = queue.state.lock();
                    loop {
                        if stop() {
                            break None;
                        }
                        if let Some((dir, far)) = state.next(threads) {
                            state.active += 1;
                            state.active_far += usize::from(far);
                            break Some((dir, far));
                        }
                        if state.active == 0 {
                            break None;
                        }
                        queue.wake.wait_for(&mut state, Duration::from_millis(50));
                    }
                };
                let Some((dir, far)) = dir else {
                    queue.wake.notify_all();
                    return;
                };
                before_read(&dir);
                let listing = read_listing(&dir, excluder, options);
                // What is in a folder that is far is far; a folder that
                // is near may hold the place where a drive is mounted.
                let (subdirs_far, subdirs): (Vec<String>, Vec<String>) = listing
                    .entries
                    .iter()
                    .filter(|(_, meta)| meta.is_dir)
                    .map(|(name, _)| join_path(&dir, name))
                    .partition(|sub| far || is_far(sub));
                // The parent's listing goes out before its children become
                // available to other threads.
                if out.send(listing).is_err() {
                    stopped.store(true, Ordering::Relaxed);
                }
                let mut state = queue.state.lock();
                state.stack.extend(subdirs);
                state.far.extend(subdirs_far);
                state.active -= 1;
                state.active_far -= usize::from(far);
                drop(state);
                queue.wake.notify_all();
            });
            if spawned.is_err() {
                break;
            }
        }
    });
}

/// Number of walker threads to use.
pub fn default_walk_threads() -> usize {
    std::thread::available_parallelism()
        .map_or(2, |n| n.get())
        .clamp(2, 8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossbeam_channel::unbounded;
    use std::collections::BTreeMap;
    use std::path::Path;

    fn options() -> WalkOptions {
        WalkOptions {
            cloud: crate::cloud::system(),
            index_hidden: false,
            index_contents: true,
            index_unknown_as_text: true,
            read_pictures: false,
            max_file_size: 1 << 20,
        }
    }

    fn make_tree(root: &Path) {
        for dir in ["docs/deep/deeper", "node_modules/pkg", ".hidden", "empty"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        for (file, content) in [
            ("a.txt", "alpha"),
            ("docs/b.pdf", "%PDF"),
            ("docs/deep/c.md", "# c"),
            ("docs/deep/deeper/d.rs", "fn d() {}"),
            ("node_modules/pkg/index.js", "x"),
            (".hidden/secret.txt", "s"),
            (".dotfile", "d"),
            ("zero.txt", ""),
            ("photo.jpg", "jpeg"),
            ("README", "no extension"),
            ("data.xyz", "unknown extension"),
        ] {
            std::fs::write(root.join(file), content).unwrap();
        }
    }

    fn run(root: &Path, options: &WalkOptions, excludes: &[String]) -> BTreeMap<String, Meta> {
        let excluder = Excluder::new(excludes, &[]);
        let (tx, rx) = unbounded();
        let cancel = AtomicBool::new(false);
        let root_str = root.to_str().unwrap().to_string();
        walk(
            vec![root_str.clone()],
            &excluder,
            options,
            4,
            &tx,
            &cancel,
            &|_| {},
        );
        drop(tx);
        let mut seen_dirs = vec![root_str.clone()];
        let mut out = BTreeMap::new();
        for listing in rx {
            assert!(listing.error.is_none());
            // Parents are always listed before their children.
            assert!(
                seen_dirs.contains(&listing.dir),
                "{} listed before its parent",
                listing.dir
            );
            for (name, meta) in listing.entries {
                let path = join_path(&listing.dir, &name);
                if meta.is_dir {
                    seen_dirs.push(path.clone());
                }
                let relative = path[root_str.len() + 1..].replace('\\', "/");
                out.insert(relative, meta);
            }
        }
        out
    }

    #[test]
    fn walks_tree_with_policy() {
        let tmp = tempfile::tempdir().unwrap();
        make_tree(tmp.path());
        let found = run(tmp.path(), &options(), &["node_modules".to_string()]);
        let names: Vec<&str> = found.keys().map(String::as_str).collect();
        assert_eq!(
            names,
            [
                "README",
                "a.txt",
                "data.xyz",
                "docs",
                "docs/b.pdf",
                "docs/deep",
                "docs/deep/c.md",
                "docs/deep/deeper",
                "docs/deep/deeper/d.rs",
                "empty",
                "photo.jpg",
                "zero.txt",
            ]
        );
        assert_eq!(found["a.txt"].kind, Some(ContentKind::Text));
        assert_eq!(found["a.txt"].size, 5);
        assert!(found["a.txt"].mtime > 0);
        assert_eq!(found["docs/b.pdf"].kind, Some(ContentKind::Pdf));
        assert_eq!(found["README"].kind, Some(ContentKind::Text));
        assert_eq!(found["data.xyz"].kind, Some(ContentKind::Text));
        assert_eq!(found["photo.jpg"].kind, None);
        assert_eq!(found["zero.txt"].kind, None);
        assert!(found["docs"].is_dir);
    }

    #[test]
    fn hidden_and_content_options() {
        let tmp = tempfile::tempdir().unwrap();
        make_tree(tmp.path());
        let with_hidden = WalkOptions {
            index_hidden: true,
            index_contents: false,
            ..options()
        };
        let found = run(tmp.path(), &with_hidden, &[]);
        assert!(found.contains_key(".hidden/secret.txt"));
        assert!(found.contains_key(".dotfile"));
        assert!(found.contains_key("node_modules/pkg/index.js"));
        assert!(found.values().all(|m| m.kind.is_none()));

        let no_unknown = WalkOptions {
            index_unknown_as_text: false,
            ..options()
        };
        let found = run(tmp.path(), &no_unknown, &[]);
        assert_eq!(found["data.xyz"].kind, None);
        assert_eq!(found["a.txt"].kind, Some(ContentKind::Text));
    }

    /// What the Finder hides (`~/Library` is the one that matters) is
    /// hidden here too, and files whose contents are in the cloud are told
    /// by their flag.
    #[cfg(target_os = "macos")]
    #[test]
    fn finder_flags() {
        assert!(attrs::flags_hidden(0x8000));
        assert!(!attrs::flags_hidden(0x4000_0000));

        let tmp = tempfile::tempdir().unwrap();
        make_tree(tmp.path());
        std::fs::create_dir(tmp.path().join("Library")).unwrap();
        std::fs::write(tmp.path().join("Library/prefs.txt"), "p").unwrap();
        std::fs::write(tmp.path().join("unseen.txt"), "u").unwrap();
        for name in ["Library", "unseen.txt"] {
            let status = std::process::Command::new("/usr/bin/chflags")
                .arg("hidden")
                .arg(tmp.path().join(name))
                .status()
                .unwrap();
            assert!(status.success());
        }
        let found = run(tmp.path(), &options(), &[]);
        assert!(found.contains_key("a.txt"));
        assert!(!found.contains_key("Library"));
        assert!(!found.contains_key("Library/prefs.txt"));
        assert!(!found.contains_key("unseen.txt"));
        let with_hidden = WalkOptions {
            index_hidden: true,
            ..options()
        };
        let found = run(tmp.path(), &with_hidden, &[]);
        assert!(found.contains_key("Library/prefs.txt"));
        assert!(found.contains_key("unseen.txt"));
        // Nothing here is kept in the cloud.
        assert!(found.values().all(|meta| !meta.online));
    }

    #[test]
    fn pictures_are_read_only_on_request() {
        let off = options();
        let on = WalkOptions {
            read_pictures: true,
            ..options()
        };
        assert_eq!(content_kind("scan.png", 50_000, &off), None);
        assert_eq!(
            content_kind("scan.png", 50_000, &on),
            Some(ContentKind::Image)
        );
        assert_eq!(
            content_kind("Photo.JPEG", 50_000, &on),
            Some(ContentKind::Image)
        );
        // Icons have nothing to read, and neither have huge files.
        assert_eq!(content_kind("icon.png", 900, &on), None);
        assert_eq!(content_kind("huge.tif", 2 << 20, &on), None);
        // Other pictures are not mistaken for text.
        assert_eq!(
            content_kind("drawing.svg", 50_000, &on),
            Some(ContentKind::Text)
        );
        assert_eq!(content_kind("clip.heic", 50_000, &on), None);
        let names_only = WalkOptions {
            index_contents: false,
            ..on
        };
        assert_eq!(content_kind("scan.png", 50_000, &names_only), None);
    }

    #[test]
    fn size_limits() {
        let o = WalkOptions {
            max_file_size: 100,
            ..options()
        };
        assert_eq!(content_kind("big.pdf", 101, &o), None);
        assert_eq!(content_kind("ok.pdf", 100, &o), Some(ContentKind::Pdf));
        assert_eq!(content_kind("scan.png", 50_000, &o), None);
        // Plain text is exempt from the limit, unknown types have their own.
        assert_eq!(
            content_kind("big.log", 1 << 30, &o),
            Some(ContentKind::Text)
        );
        assert_eq!(
            content_kind("big.unknown", UNKNOWN_TEXT_MAX_BYTES + 1, &o),
            None
        );
        assert_eq!(content_kind("movie.mkv", 10, &o), None);
    }

    #[test]
    fn unreadable_directory_reports_error() {
        let excluder = Excluder::new(&[], &[]);
        let listing = read_listing("/definitely/not/here", &excluder, &options());
        assert_eq!(listing.error, Some(io::ErrorKind::NotFound));
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_listed_but_not_followed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        std::fs::create_dir_all(root.join("real")).unwrap();
        std::fs::write(root.join("real/file.txt"), "content").unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("dirlink")).unwrap();
        std::os::unix::fs::symlink(root.join("real/file.txt"), root.join("filelink.txt")).unwrap();
        std::os::unix::fs::symlink(root.join("nowhere"), root.join("broken")).unwrap();
        std::os::unix::fs::symlink(&root, root.join("real/loop")).unwrap();
        let found = run(&root, &options(), &[]);
        let names: Vec<&str> = found.keys().map(String::as_str).collect();
        assert_eq!(names, ["filelink.txt", "real", "real/file.txt"]);
        assert_eq!(found["filelink.txt"].kind, None);
        assert_eq!(found["filelink.txt"].size, 7);
    }

    #[test]
    fn cancellation_stops_the_walk() {
        let tmp = tempfile::tempdir().unwrap();
        make_tree(tmp.path());
        let excluder = Excluder::new(&[], &[]);
        let (tx, rx) = unbounded();
        let cancel = AtomicBool::new(true);
        walk(
            vec![tmp.path().to_str().unwrap().to_string()],
            &excluder,
            &options(),
            2,
            &tx,
            &cancel,
            &|_| {},
        );
        drop(tx);
        assert_eq!(rx.iter().count(), 0);
    }

    /// A cloud drive that is mounted wherever a folder is called "Drive".
    #[derive(Debug)]
    struct Mounted;

    impl CloudFiles for Mounted {
        fn is_online(&self, path: &Path, _: &Metadata) -> bool {
            self.is_far(path)
        }

        fn release(&self, _: &Path) -> io::Result<crate::cloud::Released> {
            Ok(crate::cloud::Released::Wanted(
                "it is where its mount keeps it",
            ))
        }

        fn is_far(&self, dir: &Path) -> bool {
            dir.components().any(|part| part.as_os_str() == "Drive")
        }
    }

    /// The folders in the order they were listed, relative to the root.
    fn order_of_listing(root: &Path, threads: usize) -> Vec<String> {
        let excluder = Excluder::new(&[], &[]);
        let options = WalkOptions {
            cloud: Arc::new(Mounted),
            ..options()
        };
        let (tx, rx) = unbounded();
        let root = root.to_str().unwrap().to_string();
        walk(
            vec![root.clone()],
            &excluder,
            &options,
            threads,
            &tx,
            &AtomicBool::new(false),
            &|_| {},
        );
        drop(tx);
        rx.iter()
            .map(|listing| listing.dir[root.len()..].replace('\\', "/"))
            .collect()
    }

    #[test]
    fn folders_of_a_cloud_drive_are_listed_after_all_the_others() {
        let tmp = tempfile::tempdir().unwrap();
        // Whatever order a folder gives its entries in, some folder of
        // the disk comes after the drive, and some before.
        for dir in [
            "Drive/2023/reports",
            "Drive/2024",
            "aaa/deep/deeper/deepest",
            "zzz/deep/deeper",
            "Documents/Drive/inner",
            "Documents/letters",
        ] {
            std::fs::create_dir_all(tmp.path().join(dir)).unwrap();
            std::fs::write(tmp.path().join(dir).join("file.txt"), "text").unwrap();
        }
        let is_far = |dir: &String| dir.split('/').any(|part| part == "Drive");

        let order = order_of_listing(tmp.path(), 1);
        assert_eq!(order.len(), 16, "{order:?}");
        let first_far = order.iter().position(is_far).unwrap();
        assert_eq!(first_far, 10, "{order:?}");
        assert!(order[first_far..].iter().all(is_far), "{order:?}");
        // Every folder after the one it is in, far or near.
        for (at, dir) in order.iter().enumerate().skip(1) {
            let parent = &dir[..dir.rfind('/').unwrap()];
            let parent_at = order.iter().position(|other| other == parent).unwrap();
            assert!(parent_at < at, "{dir} before {parent}: {order:?}");
        }

        // With several at work, all of it is still listed, once.
        let mut all = order_of_listing(tmp.path(), 4);
        let mut expected = order;
        all.sort();
        expected.sort();
        assert_eq!(all, expected);
    }

    #[test]
    fn what_is_far_waits_while_what_is_near_may_bring_more() {
        let mut state = WorkState {
            stack: vec!["near".into()],
            far: vec!["far-1".into(), "far-2".into(), "far-3".into()],
            active: 0,
            active_far: 0,
        };
        // Near first.
        assert_eq!(state.next(4), Some(("near".into(), false)));
        state.active = 1;
        // It is being listed and may bring more: two of four may go far.
        assert_eq!(state.next(4), Some(("far-3".into(), true)));
        (state.active, state.active_far) = (2, 1);
        assert_eq!(state.next(4), Some(("far-2".into(), true)));
        (state.active, state.active_far) = (3, 2);
        assert_eq!(state.next(4), None);
        // It brought more: that goes first.
        state.stack.push("near/sub".into());
        assert_eq!(state.next(4), Some(("near/sub".into(), false)));
        // Nothing near is left or at work: everybody may go far.
        (state.active, state.active_far) = (2, 2);
        assert_eq!(state.next(4), Some(("far-1".into(), true)));
        assert_eq!(state.next(4), None);
        // One alone goes far while near is at work, rather than stand by.
        let mut state = WorkState {
            stack: Vec::new(),
            far: vec!["far".into()],
            active: 1,
            active_far: 0,
        };
        assert_eq!(state.next(1), Some(("far".into(), true)));
    }

    #[test]
    fn time_conversion() {
        assert_eq!(system_time_ns(UNIX_EPOCH), 0);
        assert_eq!(
            system_time_ns(UNIX_EPOCH + Duration::from_secs(2)),
            2_000_000_000
        );
        assert_eq!(
            system_time_ns(UNIX_EPOCH - Duration::from_secs(1)),
            -1_000_000_000
        );
    }
}
