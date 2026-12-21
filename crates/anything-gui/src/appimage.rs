//! Running from an AppImage.
//!
//! An AppImage is one file that holds the whole application. Started, its
//! runtime mounts what is in the file on a folder of its own — or unpacks
//! it there, where nothing can be mounted — and runs the program from that
//! folder. The folder is gone when the program ends, so the place this
//! program finds itself in is not the one to start it from again, nor the
//! one to put a new version in: for both, the image is.
//!
//! The runtime says where things are in the environment: `APPIMAGE` is the
//! image, `APPDIR` the folder. Everything a program starts inherits its
//! environment, though, and so does everything that those start, which
//! makes the two a poor witness: an Anything that came from a package and
//! is started in the terminal of an editor that is an AppImage finds them
//! naming the editor. An image is therefore taken for this program's only
//! when this program runs from the folder that goes with it. And for the
//! same reason the variables are taken out of this program's environment
//! once they are read: the programs that Anything opens files with are not
//! in the image, and must not be told that they are.
//!
//! The image also carries a few libraries that the window needs and that
//! not every system has ([`bring_libraries`]). They are for a system that
//! is without them and for nothing else: where the system has its own,
//! those are used, as they are by a program that was installed.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The image this program runs from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    /// The file.
    pub path: PathBuf,
    /// The image was unpacked instead of mounted, as it is where nothing
    /// can be mounted; another image has to be run the same way here.
    #[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
    pub unpacked: bool,
}

/// Has the runtime unpack an image instead of mounting it.
#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
pub const UNPACK: &str = "APPIMAGE_EXTRACT_AND_RUN";

/// What the runtime puts into the environment of the program for it.
const FROM_THE_RUNTIME: [&str; 7] = [
    "APPIMAGE",
    "APPOFFSET",
    "ARGV0",
    "ARG0",
    "OWD",
    "URUNTIME",
    "URUNTIME_DIR",
];

static IMAGE: OnceLock<Option<Image>> = OnceLock::new();

/// The folder that the contents of the image are in, if this program runs
/// from one.
static FOLDER: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Where an image has the libraries that came along, below its folder, and
/// the file there that lists them (see `packaging/linux/appimage.sh`).
#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
const LIBRARIES: &str = "usr/lib/anything";
#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
const LIBRARY_LIST: &str = "families";

/// Find out whether this program runs from an AppImage. To be called once,
/// when the program starts and before it has any threads: it changes the
/// environment.
pub fn take_note() {
    let (folder, image, under_sharun) = if cfg!(all(unix, not(target_os = "macos"))) {
        let folder = std::env::current_exe()
            .ok()
            .and_then(|exe| folder_of(std::env::var_os("APPDIR"), &exe));
        let image = folder
            .as_deref()
            .and_then(|folder| image_in(std::env::var_os("APPIMAGE"), folder));
        let under_sharun = folder
            .as_deref()
            .is_some_and(|folder| is_sharun_folder(std::env::var_os("SHARUN_DIR"), folder));
        (folder, image, under_sharun)
    } else {
        (None, None, false)
    };
    if folder.is_some() {
        for name in FROM_THE_RUNTIME {
            std::env::remove_var(name);
        }
        // Under Anylinux-sharun, the preloaded `anylinux.so` checks
        // `getenv("APPDIR")` in this process to tell external host binaries
        // apart from internal AppImage binaries and strip bundled library/data
        // paths from their environment. Removing `APPDIR` here would disable
        // that cleanup for third-party spawns such as `open::that_detached`.
        // Direct external `Command`s clean their child envp via [`clean_child`].
        if !under_sharun {
            std::env::remove_var("APPDIR");
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        for file in handed_down() {
            keep_from_children(file);
        }
    }
    let _ = FOLDER.set(folder);
    let _ = IMAGE.set(image);
}

/// Remove AppImage and sharun wrapper variables from an external host command's
/// child environment without disturbing this process's own `APPDIR`.
pub fn clean_child(command: &mut std::process::Command) {
    #[cfg(all(unix, not(target_os = "macos")))]
    if FOLDER.get().is_some_and(Option::is_some) {
        anything_core::config::clean_appimage_child(command);
    }
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    let _ = command;
}

/// Does `sharun_dir` point to the same AppDir as `folder`?
fn is_sharun_folder(sharun_dir: Option<OsString>, folder: &Path) -> bool {
    let Some(sharun_dir) = sharun_dir else {
        return false;
    };
    Path::new(&sharun_dir)
        .canonicalize()
        .is_ok_and(|path| path == folder)
}

/// Load the libraries that came along in the image where the system has
/// none of its own. To be called before the window is made, which is what
/// asks for them; [`take_note`] has to have been called.
///
/// The window toolkit loads its libraries by name when it needs them, and
/// a library that is loaded already is the one it gets. So nothing is put
/// into the environment for this, where every program that Anything starts
/// would find it and take the libraries of the image for its own.
pub fn bring_libraries() {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let Some(folder) = FOLDER.get().and_then(|folder| folder.as_deref()) else {
            return;
        };
        let libraries = folder.join(LIBRARIES);
        let Ok(list) = std::fs::read_to_string(libraries.join(LIBRARY_LIST)) else {
            return;
        };
        for family in families(&list) {
            match bring(&libraries, &family, &mut has_library, &mut load_library) {
                Brought::TheSystems => log::debug!("{}: the one of the system", family.asked()),
                Brought::Ours => log::info!(
                    "{}: the system has none; using the one that came along",
                    family.asked()
                ),
                Brought::Neither(missing) => log::warn!(
                    "{}: the system has none, and {missing} that came along cannot be loaded",
                    family.asked()
                ),
            }
        }
    }
}

/// Libraries that go together: the last is the one that is asked for, and
/// the ones before it are what it needs, in the order in which they have
/// to be loaded. They are of one build, so it is all of the system's or
/// all of the image's: a keyboard library of one version does not work
/// with its X11 half of another.
#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
#[derive(Debug, PartialEq, Eq)]
struct Family<'a>(Vec<&'a str>);

#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
impl Family<'_> {
    /// The library that the family is there for.
    fn asked(&self) -> &str {
        self.0.last().copied().unwrap_or_default()
    }
}

/// The families that a list names: one to a line, names separated by
/// blanks; `#` begins a comment.
#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
fn families(list: &str) -> Vec<Family<'_>> {
    list.lines()
        .map(|line| line.split('#').next().unwrap_or_default())
        .map(|line| Family(line.split_whitespace().collect()))
        .filter(|family| !family.0.is_empty())
        // A name is a name: nothing that leads out of the folder.
        .filter(|family| family.0.iter().all(|name| !name.contains(['/', '\\'])))
        .collect()
}

/// Whose library a family's turned out to be.
#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
#[derive(Debug, PartialEq, Eq)]
enum Brought {
    TheSystems,
    Ours,
    /// Nobody's: this one of ours could not be loaded.
    Neither(String),
}

/// See that the library a family is there for can be had: the system's if
/// it `has` one, else the family from `folder`, each member `load`ed and
/// kept.
#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
fn bring(
    folder: &Path,
    family: &Family,
    has: &mut dyn FnMut(&str) -> bool,
    load: &mut dyn FnMut(&Path) -> bool,
) -> Brought {
    if has(family.asked()) {
        return Brought::TheSystems;
    }
    for name in &family.0 {
        if !load(&folder.join(name)) {
            return Brought::Neither(name.to_string());
        }
    }
    Brought::Ours
}

/// Can the library of this name be loaded as the system has it? It is let
/// go of again: whoever needs it loads it.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn has_library(name: &str) -> bool {
    let Ok(name) = std::ffi::CString::new(name) else {
        return false;
    };
    // SAFETY: a name that ends where it should; what comes back is closed
    // once, and only if it was opened.
    unsafe {
        let library = libc::dlopen(name.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
        if library.is_null() {
            return false;
        }
        libc::dlclose(library);
    }
    true
}

/// Load the library in this file, to stay for as long as the program runs:
/// whoever asks for a library of its name from then on gets this one.
#[cfg(all(unix, not(target_os = "macos")))]
fn load_library(file: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(file) = std::ffi::CString::new(file.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: as above; the library is never closed.
    !unsafe { libc::dlopen(file.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) }.is_null()
}

/// The files that were open when this program was started, besides the
/// three that every program has.
///
/// The runtime leaves two open in the program it starts: the folder of the
/// image, and its end of a pipe by which the image stays mounted for as
/// long as anybody holds that end. Both go on to every program that this
/// one starts, so a viewer that Anything opened a document in would keep
/// the image mounted after Anything has ended — and a new version that
/// takes the place of this one would keep the old one's.
#[cfg(all(unix, not(target_os = "macos")))]
fn handed_down() -> Vec<libc::c_int> {
    let Ok(open) = std::fs::read_dir("/proc/self/fd") else {
        return Vec::new();
    };
    open.flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .filter(|file| *file > 2)
        .collect()
}

/// Have an open file closed in the programs that this one starts.
#[cfg(all(unix, not(target_os = "macos")))]
fn keep_from_children(file: libc::c_int) {
    // SAFETY: asks about, and changes, a mark on a number; a number that
    // is not an open file is an error that is passed over.
    unsafe {
        let marks = libc::fcntl(file, libc::F_GETFD);
        if marks >= 0 && marks & libc::FD_CLOEXEC == 0 {
            libc::fcntl(file, libc::F_SETFD, marks | libc::FD_CLOEXEC);
        }
    }
}

/// The AppImage this program runs from, if it runs from one.
pub fn image() -> Option<&'static Image> {
    IMAGE.get().and_then(|image| image.as_ref())
}

/// The folder with the contents of an image that the program at `exe` runs
/// from, going by what the environment says that folder is.
fn folder_of(folder: Option<OsString>, exe: &Path) -> Option<PathBuf> {
    // By their real names: the runtime gives the folder as it made it, in
    // a folder for temporary files that may be a link to another.
    let folder = Path::new(&folder?).canonicalize().ok()?;
    let exe = exe.canonicalize().ok()?;
    exe.starts_with(&folder).then_some(folder)
}

/// The image whose contents are in `folder`, going by what the environment
/// says the image is.
fn image_in(image: Option<OsString>, folder: &Path) -> Option<Image> {
    let image = PathBuf::from(image?);
    if !image.is_absolute() || !image.is_file() {
        return None;
    }
    // The runtime names the folders it unpacks into like this, and the ones
    // it mounts on `.mount_…`.
    let unpacked = folder
        .file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with("appimage_extracted_"));
    Some(Image {
        path: image,
        unpacked,
    })
}

/// The image that the program at `exe` runs from, going by what the
/// environment says: `image` is the image and `folder` where its contents
/// are.
#[cfg(test)]
fn image_of(image: Option<OsString>, folder: Option<OsString>, exe: &Path) -> Option<Image> {
    image_in(image, &folder_of(folder, exe)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(path: &Path) -> Option<OsString> {
        Some(path.as_os_str().to_os_string())
    }

    #[test]
    fn an_image_is_this_programs_when_the_program_runs_from_its_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let image = tmp.path().join("Anything.AppImage");
        std::fs::write(&image, "").unwrap();
        let mounted = tmp.path().join(".mount_anythiXYZ");
        let exe = mounted.join("usr/bin/anything");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, "").unwrap();
        assert_eq!(
            image_of(text(&image), text(&mounted), &exe),
            Some(Image {
                path: image.clone(),
                unpacked: false
            })
        );
        // Without the runtime having said anything.
        assert_eq!(image_of(None, None, &exe), None);
        assert_eq!(image_of(text(&image), None, &exe), None);
        assert_eq!(image_of(None, text(&mounted), &exe), None);
        // A program somewhere else that was started by one from an image,
        // and so told about that image.
        let installed = tmp.path().join("usr/bin/anything");
        std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
        std::fs::write(&installed, "").unwrap();
        assert_eq!(image_of(text(&image), text(&mounted), &installed), None);
        // An image that is no longer there, or not named in full.
        let gone = tmp.path().join("gone.AppImage");
        assert_eq!(image_of(text(&gone), text(&mounted), &exe), None);
        assert_eq!(
            image_of(Some("Anything.AppImage".into()), text(&mounted), &exe),
            None
        );
        // A folder that is no longer there.
        let nowhere = tmp.path().join(".mount_gone");
        assert_eq!(image_of(text(&image), text(&nowhere), &exe), None);
    }

    #[test]
    fn an_unpacked_image_is_told_from_a_mounted_one() {
        let tmp = tempfile::tempdir().unwrap();
        let image = tmp.path().join("Anything.AppImage");
        std::fs::write(&image, "").unwrap();
        let folder = tmp
            .path()
            .join("appimage_extracted_0123456789abcdef0123456789abcdef");
        let exe = folder.join("usr/bin/anything");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, "").unwrap();
        assert_eq!(
            image_of(text(&image), text(&folder), &exe),
            Some(Image {
                path: image,
                unpacked: true
            })
        );
    }

    #[test]
    fn the_list_of_libraries_is_read() {
        let list = "# What came along.\n\
                    libXcursor.so.1\n\
                    \n\
                    libxcb-xkb.so.1 libxkbcommon.so.0   libxkbcommon-x11.so.0  # together\n\
                    ../elsewhere.so\n\
                    one.so /etc/two.so\n";
        let families = families(list);
        assert_eq!(
            families,
            [
                Family(vec!["libXcursor.so.1"]),
                Family(vec![
                    "libxcb-xkb.so.1",
                    "libxkbcommon.so.0",
                    "libxkbcommon-x11.so.0"
                ]),
            ]
        );
        assert_eq!(families[1].asked(), "libxkbcommon-x11.so.0");
    }

    #[test]
    fn a_family_is_the_systems_or_all_ours() {
        let folder = Path::new("/image/usr/lib/anything");
        let family = Family(vec!["needed.so.1", "half.so.0", "asked.so.0"]);
        // The system has what is asked for: nothing of ours is loaded.
        let mut loaded: Vec<PathBuf> = Vec::new();
        let brought = bring(
            folder,
            &family,
            &mut |name| name == "asked.so.0",
            &mut |file| {
                loaded.push(file.to_path_buf());
                true
            },
        );
        assert_eq!(brought, Brought::TheSystems);
        assert!(loaded.is_empty());
        // It has not, though it has a part: all of ours, in their order.
        let mut asked: Vec<String> = Vec::new();
        let brought = bring(
            folder,
            &family,
            &mut |name| {
                asked.push(name.to_string());
                name == "half.so.0"
            },
            &mut |file| {
                loaded.push(file.to_path_buf());
                true
            },
        );
        assert_eq!(brought, Brought::Ours);
        assert_eq!(asked, ["asked.so.0"]);
        assert_eq!(
            loaded,
            ["needed.so.1", "half.so.0", "asked.so.0"].map(|name| folder.join(name))
        );
        // One of ours cannot be loaded: said, and no further.
        loaded.clear();
        let brought = bring(folder, &family, &mut |_| false, &mut |file| {
            loaded.push(file.to_path_buf());
            !file.ends_with("half.so.0")
        });
        assert_eq!(brought, Brought::Neither("half.so.0".to_string()));
        assert_eq!(loaded.len(), 2);
    }

    /// The system is asked the way the window toolkit asks it.
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn libraries_are_asked_for_and_loaded() {
        assert!(has_library("libc.so.6"));
        assert!(!has_library("libno-such-library-anywhere.so.0"));
        let tmp = tempfile::tempdir().unwrap();
        let no_library = tmp.path().join("libnothing.so.0");
        assert!(!load_library(&no_library));
        std::fs::write(&no_library, "not a library").unwrap();
        assert!(!load_library(&no_library));
    }

    /// What the runtime leaves open is found, and marked so that the
    /// programs this one starts do not get it.
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn what_was_handed_down_is_kept_from_children() {
        let mut ends = [0 as libc::c_int; 2];
        // SAFETY: `ends` has room for the two ends of a pipe.
        assert_eq!(unsafe { libc::pipe(ends.as_mut_ptr()) }, 0);
        let marked = |file| unsafe { libc::fcntl(file, libc::F_GETFD) } & libc::FD_CLOEXEC != 0;
        assert!(!marked(ends[0]) && !marked(ends[1]));
        let open = handed_down();
        assert!(
            open.contains(&ends[0]) && open.contains(&ends[1]),
            "{open:?}"
        );
        assert!(open.iter().all(|file| *file > 2), "{open:?}");
        keep_from_children(ends[0]);
        assert!(marked(ends[0]) && !marked(ends[1]));
        // A program started now is not handed the marked end: the pipe is
        // closed for it once this end is closed here.
        let seen = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!(
                "test -e /proc/self/fd/{} && echo open || echo closed",
                ends[0]
            ))
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&seen.stdout).trim(), "closed");
        // Not an open file: nothing happens.
        // SAFETY: the two ends are open, and nobody else has them.
        unsafe {
            libc::close(ends[0]);
            libc::close(ends[1]);
        }
        keep_from_children(ends[0]);
    }

    /// The folder for temporary files may be a link to another folder; the
    /// program then finds itself under the real name and is told the other.
    #[cfg(unix)]
    #[test]
    fn the_folder_may_be_named_through_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let image = tmp.path().join("Anything.AppImage");
        std::fs::write(&image, "").unwrap();
        let real = tmp.path().join("real");
        let exe = real.join(".mount_anythiXYZ/usr/bin/anything");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, "").unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let found = image_of(
            text(&image),
            text(&link.join(".mount_anythiXYZ")),
            &exe.canonicalize().unwrap(),
        );
        assert_eq!(
            found.map(|image| image.path),
            Some(image),
            "the image is found"
        );
    }

    #[cfg(unix)]
    #[test]
    fn sharun_folder_matches_appdir_even_through_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let real = real.canonicalize().unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let other = tmp.path().join("other");
        std::fs::create_dir(&other).unwrap();

        assert!(is_sharun_folder(text(&real), &real));
        assert!(is_sharun_folder(text(&link), &real));
        assert!(!is_sharun_folder(text(&other), &real));
        assert!(!is_sharun_folder(None, &real));
    }
}
