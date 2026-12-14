//! Desktop integration: opening files, revealing them in the file manager.
//!
//! These functions may block for a moment while the other program starts;
//! the window calls them from a background thread.

use std::collections::HashSet;
use std::path::Path;
use std::process::Command;

use crate::i18n::{t, tf};

/// The key that makes a shortcut inside the window, as it is called here.
pub const CMD: &str = if cfg!(target_os = "macos") {
    "Cmd"
} else {
    "Ctrl"
};

/// What showing a file where it is kept is called here.
pub const SHOW_IN_FOLDER: &str = if cfg!(target_os = "macos") {
    "Show in Finder"
} else {
    "Show in folder"
};

/// What moving a file to where deleted files are kept is called here.
pub const MOVE_TO_TRASH: &str = if cfg!(windows) {
    "Move to Recycle Bin"
} else if cfg!(target_os = "macos") {
    "Move to Trash"
} else {
    "Move to trash"
};

/// Where deleted files are kept, as it is called here in a sentence.
pub const TRASH: &str = if cfg!(windows) {
    "the Recycle Bin"
} else if cfg!(target_os = "macos") {
    "the Trash"
} else {
    "the trash"
};

/// Open a file or folder with the application registered for it.
pub fn open_path(path: &str) -> Result<(), String> {
    if !Path::new(path).exists() {
        return Err(tf("{} no longer exists", &[path]));
    }
    open::that_detached(path).map_err(|e| {
        log::warn!("cannot open {path}: {e}");
        tf(
            "Cannot open {}. Is a program installed for this kind of file?",
            &[path],
        )
    })
}

/// Open a web page in the browser.
pub fn open_link(url: &str) -> Result<(), String> {
    open::that_detached(url).map_err(|e| {
        log::warn!("cannot open {url}: {e}");
        tf("Cannot open {}. Is a web browser installed?", &[url])
    })
}

/// Open a PDF at a page (counted from 1), when its viewer can be told the
/// page; otherwise as [`open_path`] does.
pub fn open_at_page(path: &str, page: u32) -> Result<(), String> {
    if !Path::new(path).exists() {
        return Err(tf("{} no longer exists", &[path]));
    }
    if page > 1 && crate::openpage::start_at_page(path, page) {
        return Ok(());
    }
    open_path(path)
}

/// Show a file in the system file manager, selected where possible.
pub fn reveal_path(path: &str) -> Result<(), String> {
    if !Path::new(path).exists() {
        // Fall back to the nearest folder that still exists.
        let mut parent = Path::new(path).parent();
        while let Some(dir) = parent {
            if dir.is_dir() {
                return open_folder(dir);
            }
            parent = dir.parent();
        }
        return Err(tf("{} no longer exists", &[path]));
    }
    reveal_existing(path)
}

fn open_folder(dir: &Path) -> Result<(), String> {
    open::that_detached(dir).map_err(|e| {
        log::warn!("cannot open {}: {e}", dir.display());
        tf("Cannot open the folder {}", &[&dir.display().to_string()])
    })
}

#[cfg(windows)]
fn reveal_existing(path: &str) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    // Explorer parses its own command line: the path must be quoted as a
    // whole after `/select,`.
    Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{path}\""))
        .spawn()
        .map(|_| ())
        .map_err(|e| tf("Cannot start Explorer: {}", &[&e.to_string()]))
}

#[cfg(target_os = "macos")]
fn reveal_existing(path: &str) -> Result<(), String> {
    Command::new("open")
        .arg("-R")
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn reveal_existing(path: &str) -> Result<(), String> {
    use std::process::Stdio;
    // The freedesktop file manager interface selects the file in Nautilus,
    // Dolphin, Nemo, Thunar, … Fall back to opening the folder.
    let uri = file_uri(path);
    let shown = Command::new("dbus-send")
        .args([
            "--session",
            "--print-reply",
            "--reply-timeout=2000",
            "--dest=org.freedesktop.FileManager1",
            "--type=method_call",
            "/org/freedesktop/FileManager1",
            "org.freedesktop.FileManager1.ShowItems",
        ])
        .arg(format!("array:string:{uri}"))
        .arg("string:")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if shown {
        return Ok(());
    }
    let target = if Path::new(path).is_dir() {
        Path::new(path)
    } else {
        Path::new(path).parent().unwrap_or(Path::new("/"))
    };
    open_folder(target)
}

/// Put files on the clipboard, as copying them in the file manager does:
/// they can be pasted into a folder, a letter, a chat. Returns how many
/// went there; files that no longer exist are left out.
///
/// On Windows and macOS the system keeps what is put there. On Linux the
/// program hands the files out itself for as long as it runs: see
/// `fileclip`.
pub fn copy_files(paths: &[String]) -> Result<usize, String> {
    let existing: Vec<&str> = paths
        .iter()
        .map(String::as_str)
        .filter(|path| Path::new(path).exists())
        .collect();
    if existing.is_empty() {
        return Err(match paths {
            [one] => tf("{} no longer exists", &[one]),
            _ => t("These files no longer exist").to_string(),
        });
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    crate::fileclip::offer(&existing)?;
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    {
        let failed = |e: arboard::Error| {
            log::warn!("cannot put files on the clipboard: {e}");
            t("Cannot put the files on the clipboard").to_string()
        };
        let mut clipboard = arboard::Clipboard::new().map_err(failed)?;
        clipboard.set().file_list(&existing).map_err(failed)?;
    }
    Ok(existing.len())
}

/// What became of the files that were to go to the trash.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Trashed {
    /// The files that are in the trash now.
    pub moved: Vec<String>,
    /// How many could not be moved, and why the first of them could not.
    pub failed: usize,
    pub reason: Option<String>,
}

/// Move files and folders to the trash of the system, from where they can
/// be put back. One that cannot be moved does not stop the others.
pub fn move_to_trash(paths: &[String]) -> Trashed {
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut trash = trash::TrashContext::default();
    #[cfg(target_os = "macos")]
    {
        use trash::macos::{DeleteMethod, TrashContextExtMacos as _};
        // Not through the Finder, which macOS lets a program steer only
        // after asking the user for permission to.
        trash.set_delete_method(DeleteMethod::NsFileManager);
    }
    let mut outcome = Trashed::default();
    // What was moved itself; what lay inside it went along.
    let mut gone: HashSet<&Path> = HashSet::new();
    for path in outermost(paths) {
        // A link goes to the trash itself, not what it points to; one that
        // points nowhere exists all the same.
        if std::fs::symlink_metadata(path).is_err() {
            outcome.failed += 1;
            outcome
                .reason
                .get_or_insert_with(|| tf("{} no longer exists", &[path]));
            continue;
        }
        match trash.delete(path) {
            Ok(()) => {
                gone.insert(Path::new(path));
            }
            Err(e) => {
                log::warn!("cannot move {path} to the trash: {e}");
                outcome.failed += 1;
                outcome
                    .reason
                    .get_or_insert_with(|| tf("Cannot move {} to {}", &[path, t(TRASH)]));
            }
        }
    }
    outcome.moved = paths
        .iter()
        .filter(|path| {
            Path::new(path)
                .ancestors()
                .any(|above| gone.contains(above))
        })
        .cloned()
        .collect();
    outcome
}

/// These paths, each once, without the ones that lie inside another of
/// them: a folder takes what is in it along, so that is not to be moved a
/// second time. (By the folders above each path, and not each against
/// each: there may be very many.)
fn outermost(paths: &[String]) -> Vec<&String> {
    let all: HashSet<&Path> = paths.iter().map(Path::new).collect();
    let mut seen: HashSet<&Path> = HashSet::new();
    let mut left = Vec::new();
    for path in paths {
        let place = Path::new(path);
        if !place.ancestors().skip(1).any(|above| all.contains(above)) && seen.insert(place) {
            left.push(path);
        }
    }
    left
}

/// `file://` URI for an absolute path (percent-encoded).
pub fn file_uri(path: &str) -> String {
    let mut uri = String::from("file://");
    for &byte in path.as_bytes() {
        let keep = byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~');
        if keep {
            uri.push(byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

/// Ask the user for a folder with the native dialog. Blocks; call it from a
/// background thread.
pub fn pick_folder(title: &str, start: Option<&str>) -> Option<String> {
    let mut dialog = rfd::FileDialog::new().set_title(title);
    if let Some(start) = start {
        dialog = dialog.set_directory(start);
    }
    dialog
        .pick_folder()
        .and_then(|path| path.to_str().map(str::to_string))
}

/// Folders worth offering on first start: (label, path).
pub fn suggested_folders() -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut add = |label: &str, path: Option<&Path>| {
        if let Some(path) = path {
            if path.is_dir() {
                if let Some(text) = path.to_str() {
                    if !out.iter().any(|(_, existing)| existing == text) {
                        out.push((label.to_string(), text.to_string()));
                    }
                }
            }
        }
    };
    if let Some(dirs) = directories::UserDirs::new() {
        add(t("Home folder"), Some(dirs.home_dir()));
        add(t("Documents"), dirs.document_dir());
        add(t("Desktop"), dirs.desktop_dir());
        add(t("Downloads"), dirs.download_dir());
    }
    // Cloud storage: on a Mac it is where indexing the home folder does
    // not reach it.
    for folder in anything_core::cloudfolders::folders().into_iter().take(4) {
        add(&folder.name, Some(&folder.path));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris_are_percent_encoded() {
        assert_eq!(file_uri("/home/me/a b.txt"), "file:///home/me/a%20b.txt");
        assert_eq!(file_uri("/tmp/é#1.pdf"), "file:///tmp/%C3%A9%231.pdf");
    }

    #[test]
    fn what_lies_inside_a_folder_goes_with_the_folder() {
        let paths: Vec<String> = [
            "/home/me/docs/a.txt",
            "/home/me/docs",
            "/home/me/docs/deep/b.txt",
            "/home/me/docs-old/c.txt",
            "/home/me/notes.txt",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(
            outermost(&paths),
            [
                "/home/me/docs",
                "/home/me/docs-old/c.txt",
                "/home/me/notes.txt"
            ]
        );
        // The same path twice is one thing to move, and no reason to drop
        // it; however it is written.
        let twice = ["/a/b", "/a/b", "/a/b/"].map(String::from);
        assert_eq!(outermost(&twice), ["/a/b"]);
        assert!(outermost(&[]).is_empty());
        // Many at once, in no time: every file of a large folder, and the
        // folder.
        let mut many: Vec<String> = (0..200_000)
            .map(|number| format!("/home/me/photos/{}/img-{number}.jpg", number % 500))
            .collect();
        many.push("/home/me/photos/7".to_string());
        let started = std::time::Instant::now();
        let left = outermost(&many);
        assert_eq!(left.len(), 200_000 - 400 + 1);
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
    }

    /// The tests below change what belongs to the person at the computer:
    /// the clipboard, and the trash. They run only when asked for, as the
    /// build machines do.
    fn may_touch_the_desktop() -> bool {
        std::env::var_os("ANYTHING_TEST_DESKTOP").is_some_and(|value| !value.is_empty())
    }

    fn text(path: &Path) -> String {
        path.to_str().unwrap().to_string()
    }

    #[test]
    fn what_goes_to_the_trash_is_gone_from_its_folder_and_nothing_else() {
        if !may_touch_the_desktop() {
            return;
        }
        let folder = tempfile::tempdir().unwrap();
        // The folder as the system calls it: /private/var/… on a Mac.
        let root = folder.path().canonicalize().unwrap();
        let mark = format!("anything-test-{}", std::process::id());
        let file = root.join(format!("{mark} letter.txt"));
        let kept = root.join("kept.txt");
        let nested = root.join(format!("{mark} folder"));
        let missing = root.join("never-was.txt");
        std::fs::write(&file, "to the trash").unwrap();
        std::fs::write(&kept, "stays").unwrap();
        std::fs::create_dir(&nested).unwrap();
        std::fs::write(nested.join("inside.txt"), "goes along").unwrap();

        // The file inside the folder is named as well: it goes with the
        // folder, and is not looked for a second time.
        let inside = nested.join("inside.txt");
        let outcome = move_to_trash(&[text(&file), text(&missing), text(&inside), text(&nested)]);
        assert_eq!(outcome.moved, [text(&file), text(&inside), text(&nested)]);
        assert_eq!(outcome.failed, 1);
        assert!(outcome.reason.unwrap().contains("no longer exists"));
        assert!(!file.exists());
        assert!(!nested.exists());
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), "stays");

        // They are in the trash, and not deleted. (Where the trash can be
        // looked into; they are taken out again so that none pile up.)
        #[cfg(not(target_os = "macos"))]
        {
            let mine: Vec<trash::TrashItem> = trash::os_limited::list()
                .unwrap()
                .into_iter()
                .filter(|item| item.name.to_string_lossy().starts_with(&mark))
                .collect();
            assert_eq!(mine.len(), 2, "{mine:?}");
            trash::os_limited::purge_all(mine).unwrap();
        }
    }

    #[test]
    fn files_are_put_on_the_clipboard_as_files() {
        if !may_touch_the_desktop() {
            return;
        }
        // No desktop to have a clipboard, as on a Linux build machine.
        if arboard::Clipboard::new().is_err() {
            eprintln!("no clipboard here: not tested");
            return;
        }
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        let first = root.join("one file.txt");
        let second = root.join("zwei – two.txt");
        std::fs::write(&first, "1").unwrap();
        std::fs::write(&second, "2").unwrap();
        let gone = root.join("gone.txt");

        assert_eq!(
            copy_files(&[text(&first), text(&gone), text(&second)]),
            Ok(2)
        );
        let mut clipboard = arboard::Clipboard::new().unwrap();
        let listed = clipboard.get().file_list().unwrap();
        let listed: Vec<std::path::PathBuf> = listed
            .into_iter()
            .map(|path| path.canonicalize().unwrap_or(path))
            .collect();
        assert_eq!(listed, [first.clone(), second.clone()]);

        // Nothing that exists: said, and the clipboard is left as it was.
        let failure = copy_files(&[text(&gone)]).unwrap_err();
        assert!(failure.contains("no longer exists"), "{failure}");
        assert_eq!(clipboard.get().file_list().unwrap().len(), 2);
    }
}
