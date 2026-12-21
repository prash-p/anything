//! User configuration and on-disk locations.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf, MAIN_SEPARATOR};

use serde::{Deserialize, Serialize};

use crate::matcher::glob_to_regex;
use crate::text::fold;

/// What to index and how. Stored as `config.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Folders to index (absolute paths).
    pub roots: Vec<String>,
    /// Files and folders to skip. An entry without a path separator is
    /// compared with file/folder *names* (`node_modules`, `*.bak`); an entry
    /// with a separator is compared with full paths (`/home/me/tmp`,
    /// `C:\Users\me\Videos\*.mkv`). `*` and `?` are wildcards.
    pub exclude: Vec<String>,
    /// Folders that are left out with everything in them (absolute paths):
    /// nothing in them is indexed, and so nothing in them is found. Unlike
    /// the patterns in `exclude`, an entry is one folder, taken as it is
    /// written: a `*` in it is a character of its name.
    pub excluded_folders: Vec<String>,
    /// Those of `roots` whose files are found by name only: their contents
    /// are not read, whatever `index_contents` says. It is said when the
    /// folder is added, before anything of it is read, and can be changed
    /// afterwards.
    pub names_only: Vec<String>,
    /// Index hidden files and folders (dot-files; hidden/system on Windows;
    /// hidden from the Finder on macOS).
    pub index_hidden: bool,
    /// Index file contents (otherwise only names). Folders in `names_only`
    /// are the exception where this is on; where it is off there is none.
    pub index_contents: bool,
    /// Try to read files with unrecognised extensions as plain text.
    pub index_unknown_as_text: bool,
    /// Files larger than this are found by name only.
    pub max_file_size_mb: u64,
    /// Number of parallel text extraction workers; 0 picks automatically.
    pub content_threads: usize,
    /// Watch the file system and update the index as files change.
    pub watch: bool,
    /// Go through all folders for changes without being asked: when the
    /// program starts, and from time to time while it runs. Without this
    /// the folders are gone through when the user asks for it, and what is
    /// in the index is taken as it is until then; a folder that has never
    /// been gone through to the end still is, once. Changes that happen
    /// while the program runs are followed all the same, where `watch`
    /// says so.
    pub rescan_automatically: bool,
    /// Minutes between full rescans; 0 picks automatically.
    pub rescan_interval_minutes: u64,
    /// Read the text of scanned documents with text recognition (OCR).
    pub ocr: bool,
    /// Also read the text in pictures: photos, screenshots, faxes.
    pub ocr_images: bool,
    /// Languages to recognise, most important first (`en`, `de`, … or the
    /// names the recogniser itself uses). Empty: those of the system.
    pub ocr_languages: Vec<String>,
    /// At most this many pages of one document are recognised; 0 is no limit.
    pub ocr_max_pages: u32,
    /// Number of documents recognised at the same time; 0 picks
    /// automatically.
    pub ocr_threads: usize,
    /// Windows: list the folders on NTFS drives from the file table of the
    /// drive, which takes seconds where going through the folders takes
    /// minutes. Reading it takes the rights of an administrator.
    pub ntfs_fast_scan: bool,
    /// Read the contents of files that cloud storage keeps online
    /// (OneDrive, Google Drive, Dropbox, iCloud Drive, …): each is fetched,
    /// read and given back, one at a time. Without this they are found by
    /// name, and by what was read of them while they were on the computer.
    pub cloud_read: bool,
    /// Files that are kept online and larger than this are not fetched.
    pub cloud_max_file_size_mb: u64,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            roots: Vec::new(),
            exclude: default_excludes(),
            excluded_folders: Vec::new(),
            names_only: Vec::new(),
            index_hidden: false,
            index_contents: true,
            index_unknown_as_text: true,
            max_file_size_mb: 256,
            content_threads: 0,
            watch: true,
            rescan_automatically: true,
            rescan_interval_minutes: 0,
            ocr: true,
            ocr_images: true,
            ocr_languages: Vec::new(),
            ocr_max_pages: 200,
            ocr_threads: 0,
            ntfs_fast_scan: false,
            cloud_read: false,
            cloud_max_file_size_mb: 64,
        }
    }
}

pub fn default_excludes() -> Vec<String> {
    let mut list: Vec<String> = [
        "node_modules",
        "__pycache__",
        "$RECYCLE.BIN",
        "System Volume Information",
        "lost+found",
        "~$*",
        "Thumbs.db",
        "desktop.ini",
        // What macOS leaves on every drive it has seen.
        ".DS_Store",
        ".Spotlight-V100",
        ".fseventsd",
        ".Trashes",
        ".TemporaryItems",
        ".DocumentRevisions-V100",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if cfg!(windows) {
        if let Ok(system_root) = std::env::var("SystemRoot") {
            list.push(system_root);
        }
    }
    if cfg!(target_os = "macos") {
        // The library of the Photos app: tens of thousands of files named
        // by number, and macOS asks for permission before it lets a
        // program look inside.
        list.push("*.photoslibrary".to_string());
    }
    list
}

/// Make a user-supplied folder path absolute and canonical-looking, without
/// a trailing separator.
pub fn normalize_root(path: &str) -> io::Result<String> {
    let path = path.trim();
    if path.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty path"));
    }
    let expanded = expand_home(path);
    #[cfg(not(windows))]
    let absolute = std::fs::canonicalize(&expanded)?;
    #[cfg(windows)]
    let absolute = {
        // `canonicalize` yields verbatim (`\\?\`) paths on Windows, which
        // confuse other programs; `absolute` only normalises.
        let p = std::path::absolute(&expanded)?;
        std::fs::metadata(&p)?;
        p
    };
    if !absolute.is_dir() {
        return Err(io::Error::new(io::ErrorKind::NotADirectory, "not a folder"));
    }
    spelled(&absolute)
}

/// The same for a folder that is to be left out (see
/// [`Config::excluded_folders`]). Such a folder need not be there: it may
/// be on a drive that is not connected just now, and one that is gone has
/// to be nameable still, to take it off the list.
pub fn normalize_excluded_folder(path: &str) -> io::Result<String> {
    match normalize_root(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let absolute = std::path::absolute(expand_home(path.trim()))?;
            // By name only, so what is written has to say where it is.
            if absolute.components().any(|part| {
                matches!(
                    part,
                    std::path::Component::ParentDir | std::path::Component::CurDir
                )
            }) {
                return Err(e);
            }
            spelled(&absolute)
        }
        other => other,
    }
}

/// An absolute path as text, spelled the same way each time.
fn spelled(absolute: &Path) -> io::Result<String> {
    let mut text = absolute
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path is not valid Unicode"))?
        .to_string();
    drop_trailing_separators(&mut text);
    #[cfg(windows)]
    {
        // Upper-case the drive letter so that the same folder always has the
        // same spelling.
        let bytes = text.as_bytes();
        if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_lowercase() {
            text = format!("{}{}", (bytes[0] as char).to_ascii_uppercase(), &text[1..]);
        }
    }
    Ok(text)
}

/// `/home/me/` is `/home/me`; `/` and `C:\` stay what they are.
fn drop_trailing_separators(path: &mut String) {
    while path.len() > 1 && path.ends_with(MAIN_SEPARATOR) && !is_drive_root(path) {
        path.pop();
    }
}

fn is_drive_root(path: &str) -> bool {
    // `C:\`
    path.len() == 3 && path.as_bytes()[1] == b':'
}

fn expand_home(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix('~') {
        if rest.is_empty() || rest.starts_with(['/', '\\']) {
            if let Some(dirs) = directories::BaseDirs::new() {
                return dirs.home_dir().join(rest.trim_start_matches(['/', '\\']));
            }
        }
    }
    PathBuf::from(path)
}

/// Is `path` equal to `ancestor` or located below it?
pub fn path_is_within(path: &str, ancestor: &str) -> bool {
    if path == ancestor {
        return true;
    }
    match path.strip_prefix(ancestor) {
        Some(rest) => ancestor.ends_with(MAIN_SEPARATOR) || rest.starts_with(MAIN_SEPARATOR),
        None => false,
    }
}

impl Config {
    /// Remove duplicate roots and roots nested inside other roots.
    pub fn normalize(&mut self) {
        let mut roots = std::mem::take(&mut self.roots);
        roots.sort();
        roots.dedup();
        let all = roots.clone();
        roots.retain(|r| {
            !all.iter()
                .any(|other| other != r && path_is_within(r, other))
        });
        self.roots = roots;
        self.exclude.retain(|e| !e.trim().is_empty());
        for e in &mut self.exclude {
            *e = e.trim().to_string();
        }
        self.exclude.dedup();
        // Each folder that is left out once, and none that lies in another.
        let mut folders: Vec<String> = std::mem::take(&mut self.excluded_folders)
            .iter()
            .map(|folder| {
                let mut folder = folder.trim().to_string();
                drop_trailing_separators(&mut folder);
                folder
            })
            .filter(|folder| !folder.is_empty())
            .collect();
        folders.sort();
        folders.dedup();
        let all = folders.clone();
        folders.retain(|folder| {
            !all.iter()
                .any(|other| other != folder && path_is_within(folder, other))
        });
        // A folder that was chosen for indexing is indexed.
        folders.retain(|folder| !self.roots.contains(folder));
        self.excluded_folders = folders;
        // By name only is said of an indexed folder, and goes with it.
        let mut names_only: Vec<String> = std::mem::take(&mut self.names_only)
            .iter()
            .map(|folder| {
                let mut folder = folder.trim().to_string();
                drop_trailing_separators(&mut folder);
                folder
            })
            .filter(|folder| self.roots.contains(folder))
            .collect();
        names_only.sort();
        names_only.dedup();
        self.names_only = names_only;
        for language in &mut self.ocr_languages {
            *language = language.trim().to_string();
        }
        self.ocr_languages.retain(|l| !l.is_empty());
        self.ocr_languages.dedup();
    }

    /// Why `folder` (normalised) cannot be left out, if it cannot: an
    /// indexed folder is indexed, whatever it lies in, so leaving out one
    /// of them, or a folder that holds one, would do nothing to it.
    pub fn why_not_excluded(&self, folder: &str) -> Option<String> {
        let root = self
            .roots
            .iter()
            .find(|root| path_is_within(root, folder))?;
        Some(if root == folder {
            format!("{folder} is an indexed folder; remove it from the indexed folders instead")
        } else {
            format!(
                "{folder} holds the indexed folder {root}; remove that from the indexed \
                 folders instead"
            )
        })
    }

    /// Are the contents of the files in `path` read: an indexed folder, or
    /// something in one? Not where no contents are read at all, and not in
    /// a folder that was added to be found by name only.
    pub fn reads_contents_in(&self, path: &str) -> bool {
        self.index_contents
            && !self
                .names_only
                .iter()
                .any(|root| path_is_within(path, root))
    }

    /// Have the contents of the files in the indexed folder `root` read, or
    /// its files found by name only.
    pub fn set_reads_contents(&mut self, root: &str, read: bool) {
        self.names_only.retain(|folder| folder != root);
        if !read {
            self.names_only.push(root.to_string());
        }
    }

    /// The folder on the list of those left out that `path` is, or lies in.
    pub fn excluded_folder_of(&self, path: &str) -> Option<&str> {
        self.excluded_folders
            .iter()
            .find(|folder| path_is_within(path, folder))
            .map(String::as_str)
    }

    pub fn load(path: &Path) -> Config {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) => {
                if e.kind() != io::ErrorKind::NotFound {
                    log::warn!("cannot read {}: {e}", path.display());
                }
                return Config::default();
            }
        };
        match serde_json::from_str::<Config>(&text) {
            Ok(mut config) => {
                config.normalize();
                config
            }
            Err(e) => {
                log::warn!(
                    "invalid configuration {}: {e}; using defaults",
                    path.display()
                );
                // Keep the broken file for the user to inspect.
                let _ = std::fs::rename(path, path.with_extension("json.bad"));
                Config::default()
            }
        }
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self).map_err(io::Error::other)?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, path)
    }

    /// Number of extraction workers to run.
    pub fn effective_content_threads(&self) -> usize {
        if self.content_threads > 0 {
            return self.content_threads.min(64);
        }
        let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
        // Leave a core for the user interface and searches.
        cores.saturating_sub(1).clamp(1, 12)
    }

    /// Number of documents to recognise at the same time. Recognition is
    /// the most expensive thing Anything does, and it is never urgent.
    pub fn effective_ocr_threads(&self) -> usize {
        if self.ocr_threads > 0 {
            return self.ocr_threads.min(16);
        }
        let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
        (cores / 4).clamp(1, 4)
    }

    /// Are pictures given to text recognition?
    pub fn reads_pictures(&self) -> bool {
        self.index_contents && self.ocr && self.ocr_images
    }

    /// Are files that are kept online fetched to be read?
    pub fn reads_online_files(&self) -> bool {
        self.index_contents && self.cloud_read
    }
}

/// A folder of this name next to the program holds settings and index:
/// the program is *portable* then, and takes both along wherever it is
/// carried (see [`DataPaths::beside`]).
pub const PORTABLE_FOLDER: &str = "anything-data";

/// Where configuration and index data live.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataPaths {
    pub config_file: PathBuf,
    pub data_dir: PathBuf,
}

impl DataPaths {
    /// Where a program keeps its things that was told nothing about it on
    /// its command line. `program` is the file that is the program to
    /// whoever starts it (see [`program_file`]).
    ///
    /// The environment variables come first, as something that was said.
    /// Then the folder [`PORTABLE_FOLDER`] next to the program, if there is
    /// one: a program on a memory stick keeps its index on the stick. Then
    /// the places the system has for such things.
    pub fn for_program(program: Option<&Path>) -> DataPaths {
        let told = ["ANYTHING_CONFIG_DIR", "ANYTHING_DATA_DIR"]
            .iter()
            .any(|name| std::env::var_os(name).is_some());
        if !told {
            if let Some(paths) = program.and_then(DataPaths::beside) {
                return paths;
            }
        }
        DataPaths::default_locations()
    }

    /// The portable folder of the program at `program`, if it has one.
    pub fn beside(program: &Path) -> Option<DataPaths> {
        let folder = portable_folder(program)?;
        folder.is_dir().then(|| DataPaths::in_dir(&folder))
    }

    /// Platform default locations, overridable with the environment
    /// variables `ANYTHING_CONFIG_DIR` and `ANYTHING_DATA_DIR`.
    pub fn default_locations() -> DataPaths {
        let dirs = directories::ProjectDirs::from("", "", "Anything");
        let config_dir = std::env::var_os("ANYTHING_CONFIG_DIR")
            .map(PathBuf::from)
            .or_else(|| dirs.as_ref().map(|d| d.config_dir().to_path_buf()))
            .unwrap_or_else(|| PathBuf::from(".anything"));
        let data_dir = std::env::var_os("ANYTHING_DATA_DIR")
            .map(PathBuf::from)
            .or_else(|| dirs.as_ref().map(default_data_dir))
            .unwrap_or_else(|| PathBuf::from(".anything").join("data"));
        DataPaths {
            config_file: config_dir.join("config.json"),
            data_dir,
        }
    }

    /// Everything inside one directory (portable installs, tests).
    pub fn in_dir(dir: &Path) -> DataPaths {
        DataPaths {
            config_file: dir.join("config.json"),
            data_dir: dir.join("data"),
        }
    }

    /// The folders the program keeps its own things in — its index, and
    /// its settings — by every path at which going through `roots` comes
    /// upon them. These are never indexed (see [`Excluder::new`]).
    ///
    /// That is the path the program has for each, and the path from an
    /// indexed folder to where it really is. The two differ when the
    /// program came to its folder through a link: Scoop installs it in a
    /// folder that is a junction, with the portable folder in there a
    /// junction to one that outlives the versions. A link is not gone
    /// into, so the folder is never met by the name the program has for
    /// it; it is met where it is, by a name that was not left out.
    pub fn own_folders(&self, roots: &[String]) -> Vec<PathBuf> {
        let mut folders = vec![self.data_dir.clone()];
        if let Some(dir) = self.config_file.parent() {
            folders.push(dir.to_path_buf());
        }
        // Where they are is compared with where the indexed folder is,
        // and then spelled the way of that folder, which is how paths in
        // it are spelled: its own spelling need not be that of the system
        // (on Windows `canonicalize` puts `\\?\` in front, and writes
        // short names out).
        let real: Vec<PathBuf> = folders
            .iter()
            .filter_map(|folder| std::fs::canonicalize(folder).ok())
            .collect();
        for root in roots {
            let Ok(real_root) = std::fs::canonicalize(root) else {
                continue;
            };
            for folder in &real {
                let Ok(below) = folder.strip_prefix(&real_root) else {
                    continue;
                };
                let met = Path::new(root).join(below);
                if !folders.contains(&met) {
                    folders.push(met);
                }
            }
        }
        folders
    }

    pub fn table_file(&self) -> PathBuf {
        self.data_dir.join("files.bin")
    }

    /// Where recognised pages are remembered (see `ocr::cache`).
    pub fn reading_cache_dir(&self) -> PathBuf {
        self.data_dir.join("ocr")
    }

    pub fn content_dir(&self) -> PathBuf {
        self.data_dir.join("content")
    }

    /// Where the copy of a file that is kept online is while it is read
    /// (see [`crate::cloud`]).
    pub fn fetch_dir(&self) -> PathBuf {
        self.data_dir.join("fetched")
    }

    pub fn log_file(&self) -> PathBuf {
        self.data_dir.join("anything.log")
    }

    /// The record of what was opened (see [`crate::usage`]). It is kept
    /// with the settings and not with the index: the index can be deleted
    /// and made again, this cannot.
    pub fn usage_file(&self) -> PathBuf {
        self.config_file.with_file_name("opened.json")
    }

    /// The filters, once they are not the standard ones (see
    /// [`crate::filters`]). With the settings, like everything that is
    /// somebody's own doing.
    pub fn filters_file(&self) -> PathBuf {
        self.config_file.with_file_name("filters.json")
    }

    /// The note of where the settings were when they were last used (see
    /// [`crate::place`]). With the settings: it is about them.
    pub fn place_file(&self) -> PathBuf {
        self.config_file.with_file_name("place.json")
    }

    /// The record of when each folder was last gone through (see
    /// [`crate::checked`]). With the index: it says how far the index is
    /// to be trusted, and goes when the index goes.
    pub fn checked_file(&self) -> PathBuf {
        self.data_dir.join("checked.json")
    }
}

/// Where the portable folder of the program at `program` is, or would be:
/// next to the program. An application bundle of macOS is the program
/// there, not the file deep inside it, so the folder is next to the bundle.
pub fn portable_folder(program: &Path) -> Option<PathBuf> {
    let folder = program.parent()?;
    let beside = match bundle_of(program) {
        Some(bundle) => bundle.parent()?,
        None => folder,
    };
    Some(beside.join(PORTABLE_FOLDER))
}

/// The application bundle (`Anything.app`) that the executable at
/// `program` is in: `Anything.app/Contents/MacOS/anything`.
fn bundle_of(program: &Path) -> Option<&Path> {
    let programs = program.parent()?;
    let contents = programs.parent()?;
    let bundle = contents.parent()?;
    (programs.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && bundle.extension()? == "app")
        .then_some(bundle)
}

/// The file that is this program to whoever starts it: the executable, or
/// the AppImage that the executable came out of. An image is one file that
/// unpacks itself into a folder that is gone when the program ends, and
/// runs the program from there; what stands next to that folder is of no
/// use to anybody.
///
/// The runtime of an image names the image and its folder in the
/// environment (`APPIMAGE`, `APPDIR`), and every program started from
/// there inherits both, whatever it is. So they are believed only by a
/// program that runs from the folder they name.
pub fn program_file() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    if cfg!(all(unix, not(target_os = "macos"))) {
        let image = image_of(
            std::env::var_os("APPIMAGE").map(PathBuf::from),
            std::env::var_os("APPDIR").map(PathBuf::from),
            &exe,
        );
        if let Some(image) = image {
            return Some(image);
        }
    }
    Some(exe)
}

fn image_of(image: Option<PathBuf>, folder: Option<PathBuf>, exe: &Path) -> Option<PathBuf> {
    let (image, folder) = (image?, folder?.canonicalize().ok()?);
    let ours = exe.canonicalize().ok()?.starts_with(folder);
    (ours && image.is_absolute() && image.is_file()).then_some(image)
}

/// Remove AppImage, uruntime, sharun, and cross-libc-dlopen wrapper variables
/// from an external host command's child environment and restore host `PATH`,
/// `XDG_CACHE_HOME`, and `XDG_DATA_DIRS`.
///
/// This is applied to the child's `Command` rather than removing `APPDIR` from
/// this process's own `environ`, because under `Anylinux-sharun` the preloaded
/// `anylinux.so` reads `getenv("APPDIR")` in the parent to clean third-party
/// spawns (such as `xdg-open`), whereas Rust's `Command` with `pre_exec` mutates
/// the forked child's `environ` before `execvp`/`execve` runs.
pub fn clean_appimage_child(command: &mut std::process::Command) {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let appdir = std::env::var_os("APPDIR").or_else(|| std::env::var_os("SHARUN_DIR"));
        if appdir.is_some() {
            clean_appimage_command_with(
                command,
                appdir.as_deref(),
                |name| std::env::var_os(name),
                std::env::vars_os(),
            );
        }
    }
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    let _ = command;
}

#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
fn clean_appimage_command_with(
    command: &mut std::process::Command,
    appdir: Option<&std::ffi::OsStr>,
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
    vars: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) {
    const ALWAYS_DROP: [&str; 19] = [
        "APPIMAGE",
        "APPDIR",
        "APPOFFSET",
        "ARGV0",
        "ARG0",
        "OWD",
        "SHARUN_DIR",
        "SHARUN_BIN_NAME",
        "URUNTIME",
        "URUNTIME_DIR",
        "APPIMAGE_ARCH",
        "APPIMAGE_UID",
        "HOST_KERNEL_VERSION",
        "CROSS_LIBC_DLOPEN_ROOT",
        "HOST_HOME",
        "HOST_XDG_CONFIG_HOME",
        "HOST_XDG_DATA_HOME",
        "HOST_XDG_CACHE_HOME",
        "HOST_XDG_STATE_HOME",
    ];
    for name in ALWAYS_DROP {
        command.env_remove(name);
    }

    if let Some(host_path) = env("HOSTPATH") {
        if !host_path.is_empty() {
            command.env("PATH", host_path);
        }
        command.env_remove("HOSTPATH");
    }

    if let Some(host_cache) = env("HOST_XDG_CACHE_HOME") {
        if !host_cache.is_empty() {
            command.env("XDG_CACHE_HOME", host_cache);
        }
    }

    if let Some(appdir) = appdir.filter(|dir| !dir.is_empty()) {
        let appdir_str = appdir.to_string_lossy();
        let appdir_trimmed = appdir_str.trim_end_matches('/');
        for (key, value) in vars {
            let key_str = key.to_string_lossy();
            let val_str = value.to_string_lossy();
            if key_str == "XDG_DATA_DIRS" {
                let filtered: Vec<&str> = val_str
                    .split(':')
                    .filter(|entry| {
                        let trimmed = entry.trim_end_matches('/');
                        trimmed != appdir_trimmed
                            && !trimmed.starts_with(&format!("{appdir_trimmed}/"))
                    })
                    .collect();
                if filtered.is_empty() {
                    command.env_remove(&key);
                } else {
                    command.env(&key, filtered.join(":"));
                }
            } else if !appdir_trimmed.is_empty()
                && val_str.contains(appdir_trimmed)
                && matches!(
                    key_str.as_ref(),
                    "GCONV_PATH"
                        | "LOCPATH"
                        | "TZDIR"
                        | "TEXTDOMAINDIR"
                        | "XKB_CONFIG_ROOT"
                        | "QT_XKB_CONFIG_ROOT"
                        | "LIBGL_DRIVERS_PATH"
                        | "LIBVA_DRIVERS_PATH"
                        | "GBM_BACKENDS_PATH"
                        | "VK_DRIVER_FILES"
                        | "__EGL_VENDOR_LIBRARY_DIRS"
                        | "__EGL_VENDOR_LIBRARY_FILENAMES"
                        | "OPENSSL_CONF"
                        | "LD_LIBRARY_PATH"
                        | "LD_PRELOAD"
                        | "PATH_MAPPING"
                        | "PATH_MAPPING_EXCLUDE"
                )
            {
                command.env_remove(&key);
            }
        }
    }
}

/// Where the index is kept unless the user says otherwise.
fn default_data_dir(dirs: &directories::ProjectDirs) -> PathBuf {
    if cfg!(target_os = "macos") {
        // macOS has one folder for settings and data alike
        // (`~/Library/Application Support/Anything`). The index gets a
        // folder of its own in it, so that it can be told from the settings
        // and deleted.
        dirs.data_local_dir().join("data")
    } else {
        dirs.data_local_dir().to_path_buf()
    }
}

/// Compiled exclusion rules.
pub struct Excluder {
    /// Folded names excluded outright.
    names: HashSet<String>,
    name_globs: Vec<regex::Regex>,
    /// Folded path prefixes.
    paths: Vec<String>,
    path_globs: Vec<regex::Regex>,
    /// The folders that are left out one by one
    /// ([`Config::excluded_folders`]): the folder each is in, and its name
    /// there. Like the folders of the system they are not gone into from
    /// above, and a folder chosen for indexing is indexed wherever it lies.
    folders: Vec<(String, String)>,
    /// Folders of the system that are not gone into from above. A folder
    /// chosen for indexing that lies inside one of them is indexed all the
    /// same (a memory stick under `/run/media`, say).
    system: Vec<&'static str>,
}

/// Folders that hold no files of anybody's: views of the kernel and of
/// devices, and on macOS the volumes that the system shows a second time
/// (everything under `/Users` is under `/System/Volumes/Data/Users` as
/// well).
const SYSTEM_FOLDERS: &[&str] = if cfg!(target_os = "linux") {
    &["/proc", "/sys", "/dev", "/run"]
} else if cfg!(target_os = "macos") {
    &["/dev", "/System/Volumes", "/.vol"]
} else {
    &[]
};

impl Excluder {
    /// Build from the configured patterns plus paths that are always skipped
    /// (`always`, e.g. the index's own data directory).
    pub fn new(patterns: &[String], always: &[&Path]) -> Excluder {
        let mut ex = Excluder {
            names: HashSet::new(),
            name_globs: Vec::new(),
            paths: Vec::new(),
            path_globs: Vec::new(),
            folders: Vec::new(),
            system: SYSTEM_FOLDERS.to_vec(),
        };
        for pattern in patterns {
            let pattern = pattern.trim();
            if pattern.is_empty() {
                continue;
            }
            let has_wildcard = pattern.contains(['*', '?']);
            let is_path = pattern.contains(['/', '\\']);
            let folded = fold(pattern);
            match (is_path, has_wildcard) {
                (false, false) => {
                    ex.names.insert(folded);
                }
                (false, true) => ex
                    .name_globs
                    .extend(regex::Regex::new(&glob_to_regex(&folded))),
                (true, false) => ex
                    .paths
                    .push(strip_trailing_separator(&native_separators(&folded))),
                (true, true) => {
                    ex.path_globs
                        .extend(regex::Regex::new(&glob_to_regex(&native_separators(
                            &folded,
                        ))))
                }
            }
        }
        for path in always {
            if let Some(text) = path.to_str() {
                ex.paths.push(strip_trailing_separator(&fold(text)));
            }
        }
        ex
    }

    /// The rules of a configuration: its patterns and the folders it
    /// leaves out, plus the paths that are always skipped.
    pub fn for_config(config: &Config, always: &[&Path]) -> Excluder {
        let mut ex = Excluder::new(&config.exclude, always);
        for folder in &config.excluded_folders {
            let mut folder = folder.trim().to_string();
            drop_trailing_separators(&mut folder);
            if let Some((above, name)) = folder.rsplit_once(MAIN_SEPARATOR) {
                if !name.is_empty() {
                    ex.folders
                        .push((same_folder_key(above), same_folder_key(name)));
                }
            }
        }
        ex
    }

    /// Should the entry `name` inside `dir` be skipped?
    pub fn is_excluded(&self, dir: &str, name: &str) -> bool {
        let folded_name = fold(name);
        if self.names.contains(&folded_name)
            || self.name_globs.iter().any(|g| g.is_match(&folded_name))
        {
            return true;
        }
        if !self.system.is_empty() || !self.folders.is_empty() {
            let parent = dir.strip_suffix(MAIN_SEPARATOR).unwrap_or(dir);
            let is_system = self.system.iter().any(|folder| {
                folder
                    .rsplit_once(MAIN_SEPARATOR)
                    .is_some_and(|(above, last)| above == parent && last == name)
            });
            if is_system {
                return true;
            }
            // The name first: it is the shorter of the two, and nearly
            // always another.
            let is_left_out = self
                .folders
                .iter()
                .any(|(above, last)| is_same_folder(name, last) && is_same_folder(parent, above));
            if is_left_out {
                return true;
            }
        }
        if self.paths.is_empty() && self.path_globs.is_empty() {
            return false;
        }
        let mut path = fold(dir);
        if !path.ends_with(MAIN_SEPARATOR) {
            path.push(MAIN_SEPARATOR);
        }
        path.push_str(&folded_name);
        self.paths.iter().any(|p| path_is_within(&path, p))
            || self.path_globs.iter().any(|g| g.is_match(&path))
    }

    /// Should a full path be skipped (checking every component)?
    pub fn is_path_excluded(&self, path: &str, root: &str) -> bool {
        if !path_is_within(path, root) {
            return true;
        }
        let mut dir = root.to_string();
        let rest = &path[root.len()..];
        for component in rest.split(MAIN_SEPARATOR).filter(|c| !c.is_empty()) {
            if self.is_excluded(&dir, component) {
                return true;
            }
            if !dir.ends_with(MAIN_SEPARATOR) {
                dir.push(MAIN_SEPARATOR);
            }
            dir.push_str(component);
        }
        false
    }
}

/// Do file systems here take names that differ in case for the same? The
/// ones that Windows and macOS are installed on do.
const NAMES_IGNORE_CASE: bool = cfg!(any(windows, target_os = "macos"));

/// A path, or a part of one, as [`is_same_folder`] wants what it compares
/// with.
fn same_folder_key(text: &str) -> String {
    if NAMES_IGNORE_CASE {
        text.to_lowercase()
    } else {
        text.to_string()
    }
}

/// Is `text` the folder (or the part of its path) that `key` was made of?
fn is_same_folder(text: &str, key: &str) -> bool {
    if NAMES_IGNORE_CASE {
        text.chars().flat_map(char::to_lowercase).eq(key.chars())
    } else {
        text == key
    }
}

fn native_separators(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c == '/' || c == '\\' {
                MAIN_SEPARATOR
            } else {
                c
            }
        })
        .collect()
}

fn strip_trailing_separator(s: &str) -> String {
    let mut s = s.to_string();
    while s.len() > 1 && s.ends_with(MAIN_SEPARATOR) {
        s.pop();
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_with_a_folder_next_to_it_is_portable() {
        let tmp = tempfile::tempdir().unwrap();
        let program = tmp.path().join("tools").join("anything");
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        let folder = tmp.path().join("tools").join(PORTABLE_FOLDER);
        assert_eq!(portable_folder(&program), Some(folder.clone()));
        // Not while there is no such folder, and not for a file of the name.
        assert_eq!(DataPaths::beside(&program), None);
        std::fs::write(&folder, "").unwrap();
        assert_eq!(DataPaths::beside(&program), None);
        std::fs::remove_file(&folder).unwrap();
        std::fs::create_dir(&folder).unwrap();
        let paths = DataPaths::beside(&program).unwrap();
        assert_eq!(paths, DataPaths::in_dir(&folder));
        assert_eq!(paths.config_file, folder.join("config.json"));
        assert_eq!(paths.data_dir, folder.join("data"));
    }

    #[cfg(unix)]
    #[test]
    fn own_folders_are_named_where_they_really_are() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let kept = base.join("drive/persist/anything-data");
        std::fs::create_dir_all(kept.join("data")).unwrap();
        std::fs::create_dir_all(base.join("drive/apps")).unwrap();
        std::fs::create_dir_all(base.join("other")).unwrap();
        let link = base.join("drive/apps/anything-data");
        std::os::unix::fs::symlink(&kept, &link).unwrap();
        let paths = DataPaths::in_dir(&link);
        let given = vec![link.join("data"), link.clone()];
        let text = |path: PathBuf| path.to_str().unwrap().to_string();

        // Nothing is indexed, or not the folder they are in.
        assert_eq!(paths.own_folders(&[]), given);
        assert_eq!(paths.own_folders(&[text(base.join("other"))]), given);
        assert_eq!(paths.own_folders(&[text(base.join("nowhere"))]), given);
        // The folder they are in is.
        let mut both = given.clone();
        both.extend([kept.join("data"), kept.clone()]);
        assert_eq!(paths.own_folders(&[text(base.join("drive"))]), both);
        // And it is skipped by both names.
        let all = paths.own_folders(&[text(base.join("drive"))]);
        let always: Vec<&Path> = all.iter().map(PathBuf::as_path).collect();
        let ex = Excluder::new(&[], &always);
        let drive = text(base.join("drive"));
        assert!(ex.is_path_excluded(&text(kept.join("data")), &drive));
        assert!(ex.is_path_excluded(&text(kept.clone()), &drive));
        assert!(ex.is_path_excluded(&text(link.join("data")), &drive));
        assert!(!ex.is_path_excluded(&text(base.join("drive/persist")), &drive));

        // Folders that are where the program has them are named once.
        let plain = DataPaths::in_dir(&kept);
        assert_eq!(
            plain.own_folders(&[drive]),
            vec![kept.join("data"), kept.clone()]
        );
    }

    #[test]
    fn the_portable_folder_of_an_application_bundle_is_next_to_the_bundle() {
        let program = Path::new("/Volumes/Stick/Anything.app/Contents/MacOS/anything");
        assert_eq!(
            portable_folder(program),
            Some(Path::new("/Volumes/Stick").join(PORTABLE_FOLDER))
        );
        let tool = Path::new("/Volumes/Stick/Anything.app/Contents/MacOS/anything-cli");
        assert_eq!(portable_folder(tool), portable_folder(program));
        // A folder that only looks a little like one.
        let program = Path::new("/opt/MacOS/anything");
        assert_eq!(
            portable_folder(program),
            Some(Path::new("/opt/MacOS").join(PORTABLE_FOLDER))
        );
    }

    #[test]
    fn an_image_is_the_program_only_for_what_runs_from_its_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let image = tmp.path().join("Anything.AppImage");
        std::fs::write(&image, "").unwrap();
        let folder = tmp.path().join("mount");
        let exe = folder.join("usr/bin/anything-cli");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, "").unwrap();
        let other = tmp.path().join("anything-cli");
        std::fs::write(&other, "").unwrap();

        let (some_image, some_folder) = (Some(image.clone()), Some(folder.clone()));
        assert_eq!(
            image_of(some_image.clone(), some_folder.clone(), &exe),
            Some(image.clone())
        );
        // Started from a program that is an image, and not one itself.
        assert_eq!(
            image_of(some_image.clone(), some_folder.clone(), &other),
            None
        );
        assert_eq!(image_of(None, some_folder.clone(), &exe), None);
        assert_eq!(image_of(some_image, None, &exe), None);
        assert_eq!(
            image_of(Some(tmp.path().join("gone.AppImage")), some_folder, &exe),
            None
        );
    }

    #[test]
    fn settings_from_before_go_through_the_folders_as_before() {
        let config: Config = serde_json::from_str(r#"{"roots":[],"watch":false}"#).unwrap();
        assert!(config.rescan_automatically);
        assert!(!config.watch);
        let config: Config = serde_json::from_str(r#"{"rescan_automatically":false}"#).unwrap();
        assert!(!config.rescan_automatically);
    }

    fn sep(s: &str) -> String {
        s.replace('/', std::path::MAIN_SEPARATOR_STR)
    }

    #[test]
    fn round_trip_and_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("sub").join("config.json");
        assert_eq!(Config::load(&path), Config::default());
        let config = Config {
            roots: vec![sep("/a/b"), sep("/c")],
            index_hidden: true,
            content_threads: 3,
            ..Default::default()
        };
        config.save(&path).unwrap();
        assert_eq!(Config::load(&path), config);

        // Unknown and missing fields are tolerated.
        std::fs::write(&path, r#"{"roots": [], "future_option": 1}"#).unwrap();
        assert_eq!(Config::load(&path), Config::default());

        // A broken file falls back to defaults and is kept aside.
        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(Config::load(&path), Config::default());
        assert!(path.with_extension("json.bad").exists());
    }

    #[test]
    fn normalize_drops_nested_and_duplicate_roots() {
        let mut config = Config {
            roots: vec![
                sep("/data/docs"),
                sep("/data"),
                sep("/data"),
                sep("/database"),
                sep("/other"),
            ],
            exclude: vec!["  x  ".into(), "".into()],
            ..Default::default()
        };
        config.normalize();
        assert!(config.excluded_folders.is_empty());
        assert_eq!(
            config.roots,
            [sep("/data"), sep("/database"), sep("/other")]
        );
        assert_eq!(config.exclude, ["x"]);
    }

    #[test]
    fn within() {
        assert!(path_is_within(&sep("/a/b"), &sep("/a")));
        assert!(path_is_within(&sep("/a"), &sep("/a")));
        assert!(!path_is_within(&sep("/ab"), &sep("/a")));
        assert!(!path_is_within(&sep("/a"), &sep("/a/b")));
        assert!(path_is_within(&sep("/a"), std::path::MAIN_SEPARATOR_STR));
    }

    #[test]
    fn normalize_root_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("Some Folder");
        std::fs::create_dir(&dir).unwrap();
        let with_slash = format!("{}{}", dir.display(), MAIN_SEPARATOR);
        let normalized = normalize_root(&with_slash).unwrap();
        assert!(normalized.ends_with("Some Folder"));
        assert!(Path::new(&normalized).is_absolute());
        assert!(normalize_root(&dir.join("missing").to_string_lossy()).is_err());
        let file = dir.join("f.txt");
        std::fs::write(&file, "x").unwrap();
        assert!(normalize_root(&file.to_string_lossy()).is_err());
        assert!(normalize_root("  ").is_err());
    }

    #[test]
    fn exclusion_rules() {
        let data = PathBuf::from(sep("/home/me/.local/share/anything"));
        let ex = Excluder::new(
            &[
                "node_modules".into(),
                "*.bak".into(),
                "~$*".into(),
                sep("/home/me/tmp"),
                sep("/home/me/Videos/*.mkv"),
            ],
            &[&data],
        );
        let home = sep("/home/me");
        assert!(ex.is_excluded(&home, "node_modules"));
        assert!(ex.is_excluded(&home, "Node_Modules"));
        assert!(!ex.is_excluded(&home, "node_modules2"));
        assert!(ex.is_excluded(&home, "old.BAK"));
        assert!(ex.is_excluded(&home, "~$report.docx"));
        assert!(ex.is_excluded(&home, "tmp"));
        assert!(!ex.is_excluded(&home, "tmp2"));
        assert!(!ex.is_excluded(&sep("/home/other"), "tmp"));
        assert!(ex.is_excluded(&sep("/home/me/tmp"), "anything-inside"));
        assert!(ex.is_excluded(&sep("/home/me/Videos"), "film.mkv"));
        assert!(!ex.is_excluded(&sep("/home/me/Videos"), "film.mp4"));
        assert!(ex.is_excluded(&sep("/home/me/.local/share"), "anything"));

        assert!(ex.is_path_excluded(&sep("/home/me/src/node_modules/x/y.js"), &home));
        assert!(!ex.is_path_excluded(&sep("/home/me/src/x/y.js"), &home));
        assert!(ex.is_path_excluded(&sep("/elsewhere/file"), &home));
    }

    #[test]
    fn folders_that_are_found_by_name_only() {
        // A configuration from before there were any reads every folder.
        let config: Config =
            serde_json::from_str(r#"{"roots":["/data/docs"],"index_contents":true}"#).unwrap();
        assert!(config.names_only.is_empty());
        assert!(config.reads_contents_in("/data/docs"));

        let mut config = Config {
            roots: vec![sep("/data/docs"), sep("/data/films"), sep("/data/music")],
            names_only: vec![
                format!(" {} ", sep("/data/films/")),
                sep("/data/films"),
                // Not an indexed folder, and one that lies in one: by name
                // only is said of indexed folders.
                sep("/data/gone"),
                sep("/data/docs/old"),
            ],
            ..Default::default()
        };
        config.normalize();
        assert_eq!(config.names_only, [sep("/data/films")]);
        assert!(config.reads_contents_in(&sep("/data/docs")));
        assert!(config.reads_contents_in(&sep("/data/docs/old/letter.txt")));
        assert!(!config.reads_contents_in(&sep("/data/films")));
        assert!(!config.reads_contents_in(&sep("/data/films/2024/notes.txt")));
        assert!(config.reads_contents_in(&sep("/data/filmsy")));

        config.set_reads_contents(&sep("/data/music"), false);
        config.set_reads_contents(&sep("/data/music"), false);
        config.set_reads_contents(&sep("/data/films"), true);
        config.normalize();
        assert_eq!(config.names_only, [sep("/data/music")]);

        // It goes with the folder: one that is added again is asked about
        // again.
        config.roots.retain(|root| *root != sep("/data/music"));
        config.normalize();
        assert!(config.names_only.is_empty());

        // Where no contents are read at all there is no exception.
        config.index_contents = false;
        assert!(!config.reads_contents_in(&sep("/data/docs")));

        // And it is written down and read back.
        config.set_reads_contents(&sep("/data/docs"), false);
        let text = serde_json::to_string(&config).unwrap();
        let back: Config = serde_json::from_str(&text).unwrap();
        assert_eq!(back.names_only, [sep("/data/docs")]);
    }

    #[test]
    fn folders_that_are_left_out() {
        let config = Config {
            roots: vec![sep("/home/me"), sep("/mnt/stick/papers")],
            excluded_folders: vec![
                sep("/home/me/Archive"),
                sep("/home/me/pro*"),
                sep("/mnt/stick"),
            ],
            ..Default::default()
        };
        let ex = Excluder::for_config(&config, &[]);
        let home = sep("/home/me");
        // The folder, where it is, and with it what is in it.
        assert!(ex.is_excluded(&home, "Archive"));
        assert!(ex.is_path_excluded(&sep("/home/me/Archive/2019/tax.pdf"), &home));
        assert!(!ex.is_excluded(&home, "Archive 2"));
        assert!(!ex.is_excluded(&home, "Arch"));
        // A folder of that name somewhere else is another folder.
        assert!(!ex.is_excluded(&sep("/home/me/work"), "Archive"));
        assert!(!ex.is_path_excluded(&sep("/home/me/work/Archive/a.txt"), &home));
        // What is written is the name: nothing in it is a wildcard.
        assert!(ex.is_excluded(&home, "pro*"));
        assert!(!ex.is_excluded(&home, "projects"));
        // Where names are told apart by case, so are these.
        assert_eq!(ex.is_excluded(&home, "archive"), NAMES_IGNORE_CASE);
        // A folder that was chosen for indexing is indexed, wherever it is.
        let papers = sep("/mnt/stick/papers");
        assert!(!ex.is_path_excluded(&sep("/mnt/stick/papers/a.txt"), &papers));
        assert!(ex.is_path_excluded(&sep("/mnt/stick/papers/a.txt"), &sep("/mnt")));
        // The patterns still count.
        assert!(ex.is_excluded(&home, "node_modules"));
    }

    #[test]
    fn folders_left_out_are_listed_once() {
        let mut config = Config {
            excluded_folders: vec![
                format!("  {}  ", sep("/data/old/")),
                sep("/data/old/older"),
                sep("/data/old"),
                sep("/data/older"),
                "".into(),
                std::path::MAIN_SEPARATOR_STR.into(),
            ],
            ..Default::default()
        };
        config.normalize();
        // (Everything lies in the folder that holds everything.)
        assert_eq!(config.excluded_folders, [std::path::MAIN_SEPARATOR_STR]);
        config.excluded_folders = vec![
            format!("  {}  ", sep("/data/old/")),
            sep("/data/old/older"),
            sep("/data/old"),
            sep("/data/older"),
            "".into(),
        ];
        config.normalize();
        assert_eq!(
            config.excluded_folders,
            [sep("/data/old"), sep("/data/older")]
        );
        assert_eq!(
            config.excluded_folder_of(&sep("/data/old/older/x.txt")),
            Some(sep("/data/old").as_str())
        );
        assert_eq!(config.excluded_folder_of(&sep("/data/olde")), None);
        // Chosen for indexing, a folder is not left out as well.
        config.roots = vec![sep("/data/older")];
        config.normalize();
        assert_eq!(config.excluded_folders, [sep("/data/old")]);
    }

    #[test]
    fn an_indexed_folder_is_not_left_out() {
        let config = Config {
            roots: vec![sep("/home/me/Documents")],
            ..Default::default()
        };
        assert_eq!(
            config.why_not_excluded(&sep("/home/me/Documents/old")),
            None
        );
        assert_eq!(config.why_not_excluded(&sep("/home/me/Music")), None);
        let itself = config.why_not_excluded(&sep("/home/me/Documents")).unwrap();
        assert!(itself.contains("is an indexed folder"), "{itself}");
        let above = config.why_not_excluded(&sep("/home/me")).unwrap();
        assert!(above.contains("holds the indexed folder"), "{above}");
    }

    #[test]
    fn a_folder_to_leave_out_need_not_be_there() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let there = base.join("there");
        std::fs::create_dir(&there).unwrap();
        let with_slash = format!("{}{}", there.display(), MAIN_SEPARATOR);
        assert_eq!(
            normalize_excluded_folder(&with_slash).unwrap(),
            there.to_str().unwrap()
        );
        // Gone, or not there yet: taken by its name.
        let gone = base.join("gone").join("deeper");
        assert_eq!(
            normalize_excluded_folder(&format!("{}{}", gone.display(), MAIN_SEPARATOR)).unwrap(),
            gone.to_str().unwrap()
        );
        // A file is not a folder, and nothing is not a name.
        let file = base.join("f.txt");
        std::fs::write(&file, "x").unwrap();
        assert!(normalize_excluded_folder(&file.to_string_lossy()).is_err());
        assert!(normalize_excluded_folder("  ").is_err());
        // A name that only says where it is from somewhere else, and that
        // nothing answers to. (Windows takes such a name apart itself.)
        if cfg!(unix) {
            let roundabout = base.join("gone").join("..").join("other");
            assert!(normalize_excluded_folder(&roundabout.to_string_lossy()).is_err());
        }
    }

    #[test]
    fn system_folders_are_not_gone_into_from_above() {
        let ex = Excluder::new(&[], &[]);
        if cfg!(target_os = "linux") {
            assert!(ex.is_excluded("/", "proc"));
            assert!(ex.is_excluded("/", "run"));
            assert!(!ex.is_excluded("/", "home"));
            assert!(!ex.is_excluded("/home", "run"));
            // A drive that is mounted inside one of them can be indexed.
            assert!(!ex.is_excluded("/run/media/me", "USB"));
            assert!(!ex.is_excluded("/run/media/me/USB", "notes.txt"));
            assert!(!ex.is_path_excluded("/run/media/me/USB/a/notes.txt", "/run/media/me/USB"));
            assert!(ex.is_path_excluded("/proc/1/status", "/"));
        }
        if cfg!(target_os = "macos") {
            assert!(ex.is_excluded("/", "dev"));
            assert!(ex.is_excluded("/System", "Volumes"));
            assert!(!ex.is_excluded("/", "System"));
            assert!(!ex.is_excluded("/", "Volumes"));
            assert!(!ex.is_excluded("/Users/me", "Volumes"));
            assert!(ex.is_path_excluded("/System/Volumes/Data/Users/me/a.txt", "/"));
            assert!(!ex.is_path_excluded("/Users/me/a.txt", "/"));
            assert!(!ex.is_path_excluded("/Volumes/Backup/a.txt", "/"));
        }
        if cfg!(windows) {
            assert!(!ex.is_excluded(r"C:\", "dev"));
        }
    }

    #[test]
    fn the_index_has_a_folder_of_its_own() {
        // Settings and index must never share a folder: "the index can
        // always be deleted".
        if let Some(dirs) = directories::ProjectDirs::from("", "", "Anything") {
            let data = default_data_dir(&dirs);
            assert_ne!(data, dirs.config_dir());
            if cfg!(target_os = "macos") {
                assert!(data.ends_with("Library/Application Support/Anything/data"));
                assert!(dirs
                    .config_dir()
                    .ends_with("Library/Application Support/Anything"));
            }
        }
    }

    #[test]
    fn default_paths_are_overridable() {
        let paths = DataPaths::in_dir(Path::new("portable"));
        assert_eq!(
            paths.table_file(),
            Path::new("portable").join("data").join("files.bin")
        );
        assert_eq!(
            paths.content_dir(),
            Path::new("portable").join("data").join("content")
        );
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn clean_appimage_command_strips_wrapper_vars_and_restores_host_env() {
        use std::ffi::OsString;
        let appdir = "/tmp/.mount_anyth123";
        let mut cmd = std::process::Command::new("sh");
        cmd.arg("-c").arg(
            "printf '%s|%s|%s|%s|%s|%s|%s|%s' \
             \"${APPDIR:-}\" \"${APPOFFSET:-}\" \"${SHARUN_DIR:-}\" \
             \"${GCONV_PATH:-}\" \"${CROSS_LIBC_DLOPEN_ROOT:-}\" \
             \"$PATH\" \"${XDG_CACHE_HOME:-}\" \"${XDG_DATA_DIRS:-}\"",
        );
        let fake_vars = vec![
            (OsString::from("APPDIR"), OsString::from(appdir)),
            (OsString::from("APPOFFSET"), OsString::from("12345")),
            (OsString::from("SHARUN_DIR"), OsString::from(appdir)),
            (
                OsString::from("GCONV_PATH"),
                OsString::from(format!("{appdir}/lib/gconv")),
            ),
            (
                OsString::from("CROSS_LIBC_DLOPEN_ROOT"),
                OsString::from(appdir),
            ),
            (OsString::from("HOSTPATH"), OsString::from("/usr/bin:/bin")),
            (
                OsString::from("PATH"),
                OsString::from(format!("{appdir}/bin:/usr/bin:/bin")),
            ),
            (
                OsString::from("HOST_XDG_CACHE_HOME"),
                OsString::from("/home/me/.cache"),
            ),
            (
                OsString::from("XDG_CACHE_HOME"),
                OsString::from("/home/me/.cache/AppImage-Cache"),
            ),
            (
                OsString::from("XDG_DATA_DIRS"),
                OsString::from(format!("{appdir}/share:/usr/local/share:/usr/share")),
            ),
        ];
        for (k, v) in &fake_vars {
            cmd.env(k, v);
        }
        clean_appimage_command_with(
            &mut cmd,
            Some(std::ffi::OsStr::new(appdir)),
            |name| {
                fake_vars
                    .iter()
                    .find(|(k, _)| k == name)
                    .map(|(_, v)| v.clone())
            },
            fake_vars.clone(),
        );
        let output = cmd.output().unwrap();
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "|||||/usr/bin:/bin|/home/me/.cache|/usr/local/share:/usr/share"
        );
    }
}
