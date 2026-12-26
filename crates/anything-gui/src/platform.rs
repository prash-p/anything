//! Desktop integration: opening files, revealing them in the file manager.
//!
//! These functions may block for a moment while the other program starts;
//! the window calls them from a background thread.

use std::collections::HashSet;
use std::path::Path;
use std::process::Command;

/// There is one clipboard: the tests that put things on it, here and in
/// `cutclip`, do so one after the other.
#[cfg(test)]
pub(crate) static CLIPBOARD_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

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

/// What opening a terminal in a folder is called here.
pub const OPEN_TERMINAL: &str = if cfg!(windows) {
    "Open in Terminal"
} else {
    "Open terminal here"
};

/// The library that the window toolkit reads the keyboard of an X11
/// display with, by the names under which it asks for it. It is no part of
/// X11 itself and not every system has it; without it the toolkit ends the
/// program the moment it makes a window.
#[cfg(all(unix, not(target_os = "macos")))]
const X11_KEYBOARD: [&str; 2] = ["libxkbcommon-x11.so.0", "libxkbcommon-x11.so"];

/// Is the window going to be an X11 window, and the library for its
/// keyboard not there? `variable` is the environment and `has` says
/// whether a library can be loaded. (The toolkit takes Wayland where the
/// environment names a Wayland display, and X11 where it names an X11
/// display only; an empty name is no name.)
#[cfg(all(unix, not(target_os = "macos")))]
fn x11_keyboard_is_missing(
    variable: impl Fn(&str) -> Option<String>,
    has: impl Fn(&str) -> bool,
) -> bool {
    let named = |name: &str| variable(name).is_some_and(|value| !value.is_empty());
    let wayland = named("WAYLAND_DISPLAY") || named("WAYLAND_SOCKET");
    !wayland && named("DISPLAY") && !X11_KEYBOARD.iter().any(|library| has(library))
}

/// What the system lacks that the window cannot be made without, as words
/// for the person at the computer: what is missing, and how to get it. To
/// be asked before the window is made, and after the libraries that came
/// along in an AppImage were loaded.
pub fn missing_for_the_window() -> Option<String> {
    #[cfg(all(unix, not(target_os = "macos")))]
    if x11_keyboard_is_missing(
        |name| std::env::var(name).ok(),
        crate::appimage::has_library,
    ) {
        return Some(
            "Anything cannot make its window: the library libxkbcommon-x11 is not \
             installed. It is needed for the keyboard on an X11 display.\n\n\
             Install it and start Anything again:\n\n\
             Debian, Ubuntu, Mint:  sudo apt install libxkbcommon-x11-0\n\
             Fedora:  sudo dnf install libxkbcommon-x11\n\
             Arch:  sudo pacman -S libxkbcommon-x11\n\
             openSUSE:  sudo zypper install libxkbcommon-x11-0"
                .to_string(),
        );
    }
    None
}

/// Open a file or folder with the application registered for it.
pub fn open_path(path: &str) -> Result<(), String> {
    if !Path::new(path).exists() {
        return Err(format!("{path} no longer exists"));
    }
    open::that_detached(path).map_err(|e| {
        log::warn!("cannot open {path}: {e}");
        format!("Cannot open {path}. Is a program installed for this kind of file?")
    })
}

/// Open a web page in the browser.
pub fn open_link(url: &str) -> Result<(), String> {
    open::that_detached(url).map_err(|e| {
        log::warn!("cannot open {url}: {e}");
        format!("Cannot open {url}. Is a web browser installed?")
    })
}

/// Open a PDF at a page (counted from 1), when its viewer can be told the
/// page; otherwise as [`open_path`] does.
pub fn open_at_page(path: &str, page: u32) -> Result<(), String> {
    if !Path::new(path).exists() {
        return Err(format!("{path} no longer exists"));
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
        return Err(format!("{path} no longer exists"));
    }
    reveal_existing(path)
}

fn open_folder(dir: &Path) -> Result<(), String> {
    open::that_detached(dir).map_err(|e| {
        log::warn!("cannot open {}: {e}", dir.display());
        format!("Cannot open the folder {}", dir.display())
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
        .map_err(|e| format!("Cannot start Explorer: {e}"))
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

/// Open a terminal in this folder, or in the folder of this file.
pub fn open_terminal(path: &str) -> Result<(), String> {
    let place = Path::new(path);
    let folder = if place.is_dir() {
        place
    } else {
        match place.parent() {
            Some(folder) if folder.is_dir() => folder,
            _ => return Err(format!("{path} no longer exists")),
        }
    };
    terminal_in(folder)
}

#[cfg(windows)]
fn terminal_in(folder: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    // A window of its own for it, whether or not this program has one.
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    // Windows Terminal, where it is installed. A `;` ends a command for
    // it, unless a backslash is before it.
    let named = folder.to_string_lossy().replace(';', "\\;");
    if Command::new("wt.exe").arg("-d").arg(named).spawn().is_ok() {
        return Ok(());
    }
    Command::new("cmd.exe")
        .current_dir(folder)
        .creation_flags(CREATE_NEW_CONSOLE)
        .spawn()
        .map(|_| ())
        .map_err(|e| {
            log::warn!("cannot open a terminal in {}: {e}", folder.display());
            "Cannot open a terminal".to_string()
        })
}

#[cfg(target_os = "macos")]
fn terminal_in(folder: &Path) -> Result<(), String> {
    Command::new("open")
        .args(["-a", "Terminal"])
        .arg(folder)
        .spawn()
        .map(reap)
        .map_err(|e| {
            log::warn!("cannot open a terminal in {}: {e}", folder.display());
            "Cannot open a terminal".to_string()
        })
}

#[cfg(all(unix, not(target_os = "macos")))]
fn terminal_in(folder: &Path) -> Result<(), String> {
    let chosen = std::env::var("TERMINAL").ok();
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let folder_text = folder.to_string_lossy();
    if start_first(
        &terminals(chosen.as_deref(), &desktop, &folder_text),
        folder,
    ) {
        Ok(())
    } else {
        Err("Cannot find a terminal to open. Name yours in the variable TERMINAL.".to_string())
    }
}

/// The terminals to try in `folder`, the likeliest first: each a program
/// and what to start it with. Every one is started in the folder; the
/// ones that are known to are also told the folder, for where a terminal
/// that runs already opens the window and has a folder of its own.
#[cfg(all(unix, not(target_os = "macos")))]
fn terminals(chosen: Option<&str>, desktop: &str, folder: &str) -> Vec<Vec<String>> {
    let equals = |program: &str, option: &str| vec![program.into(), format!("{option}={folder}")];
    let apart = |program: &str, option: &str| vec![program.into(), option.into(), folder.into()];
    let alone = |program: &str| vec![program.to_string()];
    let gnome = || {
        vec![
            vec![
                "ptyxis".into(),
                "--new-window".into(),
                format!("--working-directory={folder}"),
            ],
            equals("kgx", "--working-directory"),
            equals("gnome-terminal", "--working-directory"),
        ]
    };
    let mut list: Vec<Vec<String>> = Vec::new();
    // What the person said they use, then what the desktop says they use.
    if let Some(chosen) = chosen {
        let words: Vec<String> = chosen.split_whitespace().map(str::to_string).collect();
        if !words.is_empty() {
            list.push(words);
        }
    }
    list.push(alone("xdg-terminal-exec"));
    // The terminal that belongs to the desktop.
    for part in desktop.split(':') {
        match part.to_ascii_lowercase().as_str() {
            "gnome" | "unity" | "budgie" => list.extend(gnome()),
            "kde" => list.push(apart("konsole", "--workdir")),
            "xfce" => list.push(equals("xfce4-terminal", "--working-directory")),
            "mate" => list.push(equals("mate-terminal", "--working-directory")),
            "x-cinnamon" | "cinnamon" => list.push(equals("gnome-terminal", "--working-directory")),
            "lxqt" => list.push(apart("qterminal", "--workdir")),
            "lxde" => list.push(equals("lxterminal", "--working-directory")),
            "pantheon" => list.push(equals("io.elementary.terminal", "--working-directory")),
            "cosmic" => list.push(alone("cosmic-term")),
            "deepin" | "dde" => list.push(apart("deepin-terminal", "--work-directory")),
            _ => {}
        }
    }
    // The one the system was told to use (Debian and its relatives).
    list.push(alone("x-terminal-emulator"));
    // Whichever is there.
    list.extend(gnome());
    list.extend([
        apart("konsole", "--workdir"),
        equals("xfce4-terminal", "--working-directory"),
        equals("mate-terminal", "--working-directory"),
        apart("qterminal", "--workdir"),
        equals("lxterminal", "--working-directory"),
        equals("tilix", "--working-directory"),
        equals("terminator", "--working-directory"),
        apart("alacritty", "--working-directory"),
        apart("kitty", "--directory"),
        equals("foot", "--working-directory"),
        vec![
            "wezterm".into(),
            "start".into(),
            "--cwd".into(),
            folder.into(),
        ],
        alone("cosmic-term"),
        alone("xterm"),
    ]);
    let mut seen = HashSet::new();
    list.retain(|command| seen.insert(command[0].clone()));
    list
}

/// Start the first of these programs that there is, in `folder`. One that
/// ends at once and unhappily is taken for not there: it did not open
/// anything. `false` if none started.
#[cfg(all(unix, not(target_os = "macos")))]
fn start_first(commands: &[Vec<String>], folder: &Path) -> bool {
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    for command in commands {
        let Some((program, arguments)) = command.split_first() else {
            continue;
        };
        let started = Command::new(program)
            .args(arguments)
            .current_dir(folder)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut child) = started else {
            continue;
        };
        let until = Instant::now() + Duration::from_millis(400);
        let failed = loop {
            match child.try_wait() {
                Ok(Some(status)) => break !status.success(),
                Ok(None) if Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                _ => break false,
            }
        };
        if failed {
            log::debug!("{program} did not open a terminal");
            continue;
        }
        reap(child);
        return true;
    }
    false
}

/// Wait for a program that was started to end, somewhere it holds nothing
/// up: one that nobody waits for stays in the list of processes, dead, for
/// as long as this program runs.
#[cfg(unix)]
fn reap(mut child: std::process::Child) {
    let waiting = std::thread::Builder::new().name("reap".into());
    let _ = waiting.spawn(move || {
        let _ = child.wait();
    });
}

/// Why a file cannot have this name, if it cannot.
pub fn name_problem(name: &str) -> Option<&'static str> {
    if name.trim().is_empty() {
        return Some("A name is needed");
    }
    if name == "." || name == ".." {
        return Some("This name stands for a folder already");
    }
    if name.contains('/') {
        return Some("A name cannot have a / in it");
    }
    if name.chars().any(char::is_control) {
        return Some("A name cannot have such a character in it");
    }
    if cfg!(windows) {
        if name.contains(['\\', ':', '*', '?', '"', '<', '>', '|']) {
            return Some("A name cannot have any of \\ : * ? \" < > | in it");
        }
        if name.ends_with(['.', ' ']) {
            return Some("A name cannot end with a dot or a space");
        }
    }
    None
}

/// Give a file or folder another name in the folder it is in. Returns the
/// path it has from then on. Nothing that is there already is replaced.
pub fn rename(path: &str, new_name: &str) -> Result<String, String> {
    if let Some(problem) = name_problem(new_name) {
        return Err(problem.to_string());
    }
    let Some((folder, old_name)) = anything_core::table::split_path(path) else {
        return Err(format!("{path} cannot be renamed"));
    };
    // A link is renamed itself, and not what it points to; one that
    // points nowhere exists all the same.
    let Ok(here) = std::fs::symlink_metadata(path) else {
        return Err(format!("{path} no longer exists"));
    };
    if old_name == new_name {
        return Ok(path.to_string());
    }
    let target = anything_core::table::join_path(folder, new_name);
    if let Ok(there) = std::fs::symlink_metadata(&target) {
        // The same file under its new name: where capital and small
        // letters are one, and only they were changed.
        if !same_entry(&here, &there, old_name, new_name) {
            return Err(format!(
                "There is a {} named {new_name} in this folder already",
                if there.is_dir() { "folder" } else { "file" }
            ));
        }
    }
    std::fs::rename(path, &target).map_err(|e| {
        log::warn!("cannot rename {path} to {new_name}: {e}");
        match e.kind() {
            std::io::ErrorKind::PermissionDenied => {
                format!("Cannot rename {old_name}: you may not change this folder")
            }
            _ => format!("Cannot rename {old_name}: {e}"),
        }
    })?;
    Ok(target)
}

/// Are these two one entry of a folder, found under two names?
#[cfg(unix)]
fn same_entry(here: &std::fs::Metadata, there: &std::fs::Metadata, _: &str, _: &str) -> bool {
    use std::os::unix::fs::MetadataExt;
    here.dev() == there.dev() && here.ino() == there.ino()
}

/// Are these two one entry of a folder, found under two names? Here that
/// is told by the names: they differ in nothing but capital letters.
#[cfg(not(unix))]
fn same_entry(_: &std::fs::Metadata, _: &std::fs::Metadata, old: &str, new: &str) -> bool {
    old.to_lowercase() == new.to_lowercase()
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
            [one] => format!("{one} no longer exists"),
            _ => "These files no longer exist".to_string(),
        });
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    crate::fileclip::offer(&existing, false)?;
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    {
        let failed = |e: arboard::Error| {
            log::warn!("cannot put files on the clipboard: {e}");
            "Cannot put the files on the clipboard".to_string()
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
                .get_or_insert_with(|| format!("{path} no longer exists"));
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
                    .get_or_insert_with(|| format!("Cannot move {path} to {TRASH}"));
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

/// Bring back from the trash what was at these paths when it went there:
/// of several that were at one path, the one that went last. Returns the
/// paths that have their file again. A path that something else is at by
/// now is left alone, and so is everything where the trash cannot be
/// looked into, as on a Mac.
pub fn put_back_from_trash(paths: &[String]) -> Vec<String> {
    #[cfg(not(target_os = "macos"))]
    {
        let in_trash = match trash::os_limited::list() {
            Ok(items) => items,
            Err(e) => {
                log::warn!("cannot look into the trash: {e}");
                return Vec::new();
            }
        };
        paths
            .iter()
            .filter(|path| {
                let Some(item) = last_put_away(&in_trash, Path::new(path)) else {
                    log::warn!("{path} is not found in the trash");
                    return false;
                };
                match trash::os_limited::restore_all([item.clone()]) {
                    Ok(()) => true,
                    Err(e) => {
                        log::warn!("cannot bring {path} back from the trash: {e}");
                        false
                    }
                }
            })
            .cloned()
            .collect()
    }
    #[cfg(target_os = "macos")]
    {
        let _ = paths;
        Vec::new()
    }
}

/// Of what is in the trash, the last that went there from `path`.
#[cfg(not(target_os = "macos"))]
fn last_put_away<'a>(
    in_trash: &'a [trash::TrashItem],
    path: &Path,
) -> Option<&'a trash::TrashItem> {
    let name = path.file_name()?;
    // The trash knows a file by the folder it was in as the system calls
    // it, which need not be how it was written here.
    let folder = path.parent()?;
    let folder = folder
        .canonicalize()
        .unwrap_or_else(|_| folder.to_path_buf());
    // (Windows takes capital and small letters in a name for one.)
    let same_name = |other: &std::ffi::OsStr| {
        if cfg!(windows) {
            other.to_string_lossy().to_lowercase() == name.to_string_lossy().to_lowercase()
        } else {
            other == name
        }
    };
    in_trash
        .iter()
        .filter(|item| same_name(&item.name))
        .filter(|item| {
            item.original_parent == folder
                || item
                    .original_parent
                    .canonicalize()
                    .is_ok_and(|parent| parent == folder)
        })
        .max_by_key(|item| item.time_deleted)
}

/// These paths, each once, without the ones that lie inside another of
/// them: a folder takes what is in it along, so that is not to be moved a
/// second time. (By the folders above each path, and not each against
/// each: there may be very many.)
pub(crate) fn outermost(paths: &[String]) -> Vec<&String> {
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
        add("Home folder", Some(dirs.home_dir()));
        add("Documents", dirs.document_dir());
        add("Desktop", dirs.desktop_dir());
        add("Downloads", dirs.download_dir());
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

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn the_keyboard_library_is_missed_only_where_the_window_needs_it() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| value.to_string())
            }
        };
        let none = |_: &str| false;
        let all = |_: &str| true;
        // An X11 display and no library: the window cannot be made.
        assert!(x11_keyboard_is_missing(env(&[("DISPLAY", ":0")]), none));
        assert!(!x11_keyboard_is_missing(env(&[("DISPLAY", ":0")]), all));
        // Under either of its names.
        for name in X11_KEYBOARD {
            let only = |library: &str| library == name;
            assert!(!x11_keyboard_is_missing(env(&[("DISPLAY", ":0")]), only));
        }
        // A Wayland display does without it, whether or not X11 programs
        // can run there too.
        let wayland = &[("WAYLAND_DISPLAY", "wayland-0"), ("DISPLAY", ":0")];
        assert!(!x11_keyboard_is_missing(env(wayland), none));
        assert!(!x11_keyboard_is_missing(
            env(&[("WAYLAND_SOCKET", "5")]),
            none
        ));
        // An empty name is no display.
        let empty = &[("WAYLAND_DISPLAY", ""), ("DISPLAY", ":1")];
        assert!(x11_keyboard_is_missing(env(empty), none));
        // No display at all: that is for the toolkit to say.
        assert!(!x11_keyboard_is_missing(env(&[]), none));
        assert!(!x11_keyboard_is_missing(env(&[("DISPLAY", "")]), none));
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn the_terminal_that_was_named_is_tried_before_the_desktops_and_any_other() {
        let programs = |chosen: Option<&str>, desktop: &str| -> Vec<String> {
            terminals(chosen, desktop, "/home/me/my docs")
                .into_iter()
                .map(|command| command[0].clone())
                .collect()
        };
        let gnome = programs(None, "ubuntu:GNOME");
        assert_eq!(
            gnome[..5],
            [
                "xdg-terminal-exec",
                "ptyxis",
                "kgx",
                "gnome-terminal",
                "x-terminal-emulator"
            ]
        );
        let kde = programs(Some("kitty --single-instance"), "KDE");
        assert_eq!(kde[..3], ["kitty", "xdg-terminal-exec", "konsole"]);
        // None is tried twice, and the last resort is always there.
        for list in [
            &gnome,
            &kde,
            &programs(None, ""),
            &programs(Some("  "), "X"),
        ] {
            let once: HashSet<&String> = list.iter().collect();
            assert_eq!(once.len(), list.len(), "{list:?}");
            assert_eq!(list.last().map(String::as_str), Some("xterm"));
        }
        // The folder is one argument, with whatever is in its name.
        let commands = terminals(Some("kitty --single-instance"), "KDE", "/home/me/my docs");
        assert_eq!(commands[0], ["kitty", "--single-instance"]);
        let konsole = commands.iter().find(|c| c[0] == "konsole").unwrap();
        assert_eq!(konsole[1..], ["--workdir", "/home/me/my docs"]);
        let gnome = commands.iter().find(|c| c[0] == "gnome-terminal").unwrap();
        assert_eq!(gnome[1..], ["--working-directory=/home/me/my docs"]);
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn a_terminal_starts_in_the_folder_and_one_that_fails_is_passed_over() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let folder = root.join("my folder");
        std::fs::create_dir(&folder).unwrap();
        let script = |name: &str, body: &str| -> String {
            let file = root.join(name);
            std::fs::write(&file, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
            file.to_str().unwrap().to_string()
        };
        let note = root.join("where.txt");
        let good = script(
            "terminal",
            &format!(
                "pwd > '{}'; echo \"$1\" >> '{}'",
                note.display(),
                note.display()
            ),
        );
        let broken = script("broken", "exit 3");
        let commands = vec![
            vec![root.join("not-there").to_str().unwrap().to_string()],
            vec![broken],
            vec![good, "an argument".to_string()],
        ];
        assert!(start_first(&commands, &folder));
        // It is not waited for: give it a moment to write.
        let mut said = String::new();
        for _ in 0..200 {
            said = std::fs::read_to_string(&note).unwrap_or_default();
            if said.lines().count() == 2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(said, format!("{}\nan argument\n", folder.display()));
        // Nothing that starts: said so.
        assert!(!start_first(&commands[..2], &folder));
        assert!(!start_first(&[], &folder));
        // A file's terminal is that of its folder; what is gone has none.
        let gone = folder.join("deep").join("gone.txt");
        assert!(open_terminal(gone.to_str().unwrap())
            .unwrap_err()
            .contains("no longer exists"));
    }

    #[test]
    fn names_that_no_file_can_have_are_told() {
        for good in ["letter.txt", ".hidden", "a b", "naïve – 2.pdf", "..."] {
            if cfg!(windows) && good == "..." {
                continue;
            }
            assert_eq!(name_problem(good), None, "{good}");
        }
        for bad in ["", "   ", ".", "..", "a/b", "a\nb", "tab\there"] {
            assert!(name_problem(bad).is_some(), "{bad:?}");
        }
        if cfg!(windows) {
            for bad in ["a\\b", "a:b", "what?", "a*", "end.", "end "] {
                assert!(name_problem(bad).is_some(), "{bad:?}");
            }
        } else {
            assert_eq!(name_problem("what?: a*"), None);
        }
    }

    #[test]
    fn a_file_is_renamed_where_it_is_and_nothing_is_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let path = |name: &str| root.join(name).to_str().unwrap().to_string();
        std::fs::write(path("draft.txt"), "the letter").unwrap();
        std::fs::write(path("other.txt"), "another").unwrap();
        std::fs::create_dir(path("folder")).unwrap();
        std::fs::write(root.join("folder").join("inside.txt"), "in it").unwrap();

        assert_eq!(
            rename(&path("draft.txt"), "letter.txt"),
            Ok(path("letter.txt"))
        );
        assert!(!root.join("draft.txt").exists());
        assert_eq!(
            std::fs::read_to_string(path("letter.txt")).unwrap(),
            "the letter"
        );
        // The name it has: nothing to do, and nothing wrong.
        assert_eq!(
            rename(&path("letter.txt"), "letter.txt"),
            Ok(path("letter.txt"))
        );

        // A name that is taken, by a file or by a folder: both stay.
        let taken = rename(&path("letter.txt"), "other.txt").unwrap_err();
        assert!(taken.contains("a file named other.txt"), "{taken}");
        let taken = rename(&path("letter.txt"), "folder").unwrap_err();
        assert!(taken.contains("a folder named folder"), "{taken}");
        assert_eq!(
            std::fs::read_to_string(path("letter.txt")).unwrap(),
            "the letter"
        );
        assert_eq!(
            std::fs::read_to_string(path("other.txt")).unwrap(),
            "another"
        );

        // Only its capital letters: the same file, wherever those count
        // and wherever they do not.
        assert_eq!(
            rename(&path("letter.txt"), "Letter.TXT"),
            Ok(path("Letter.TXT"))
        );
        let names: Vec<String> = std::fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(names.contains(&"Letter.TXT".to_string()), "{names:?}");
        assert!(!names.contains(&"letter.txt".to_string()), "{names:?}");

        // A folder goes with what is in it.
        assert_eq!(rename(&path("folder"), "papers"), Ok(path("papers")));
        assert!(root.join("papers").join("inside.txt").exists());

        // No name, a name with a folder in it, a file that is gone.
        assert!(rename(&path("other.txt"), " ").is_err());
        assert!(rename(&path("other.txt"), "papers/other.txt").is_err());
        assert!(root.join("other.txt").exists());
        let gone = rename(&path("gone.txt"), "back.txt").unwrap_err();
        assert!(gone.contains("no longer exists"), "{gone}");

        // A link is renamed itself, also one that points nowhere.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("nowhere", root.join("link")).unwrap();
            assert_eq!(rename(&path("link"), "pointer"), Ok(path("pointer")));
            assert!(std::fs::symlink_metadata(root.join("pointer")).is_ok());
        }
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
    fn what_went_to_the_trash_last_is_what_comes_back_from_it() {
        if !may_touch_the_desktop() {
            return;
        }
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        // (Not what the test above calls its files: both look for theirs
        // in the one trash.)
        let mark = format!("anything-back-{}", std::process::id());
        let file = root.join(format!("{mark} back.txt"));
        let other = root.join(format!("{mark} other.txt"));
        // Two of one name went from this folder, one after the other.
        std::fs::write(&file, "the first").unwrap();
        assert_eq!(move_to_trash(&[text(&file)]).failed, 0);
        // (The trash keeps the time to the second.)
        std::thread::sleep(std::time::Duration::from_millis(1100));
        std::fs::write(&file, "the second").unwrap();
        std::fs::write(&other, "another").unwrap();
        assert_eq!(move_to_trash(&[text(&file), text(&other)]).failed, 0);
        assert!(!file.exists() && !other.exists());

        let never = root.join("never-was.txt");
        let back = put_back_from_trash(&[text(&file), text(&never)]);
        // On a Mac the trash cannot be looked into: nothing comes back,
        // and that is said.
        if cfg!(target_os = "macos") {
            assert!(back.is_empty());
            return;
        }
        assert_eq!(back, [text(&file)]);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "the second");
        assert!(!other.exists());
        // While something is at the path, nothing is put there.
        assert!(put_back_from_trash(&[text(&file)]).is_empty());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "the second");

        // (Taken out again, so that none pile up.)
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
        let _alone = CLIPBOARD_TESTS.lock().unwrap_or_else(|e| e.into_inner());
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
