//! Files that were cut, on the clipboard of the system.
//!
//! Cutting marks files in this program, and pasting in its window moves
//! them (`moving`). The clipboard of the system is told as well, each in
//! its own way, so that pasting in a file manager moves them too:
//!
//! * **Linux.** The program hands the files out itself, in the forms that
//!   file managers read, with the word in them that says "cut"
//!   (`fileclip`).
//! * **Windows.** The list of the files as every program there takes it,
//!   and next to it what Explorer puts there when it cuts: that whoever
//!   pastes should move them.
//! * **macOS.** The clipboard there knows no cutting. It holds the files,
//!   and whoever pastes says what is to become of them: in the Finder,
//!   Command+V copies them and Option+Command+V moves them.
//!
//! Everywhere the paths are on the clipboard as text as well, one to a
//! line. That is what pasting into a letter gives, and it is how the
//! program knows its own cut again when the key for pasting is pressed in
//! its window: the key arrives as the text on the clipboard (`app.rs`).
//!
//! Files are on the clipboard as cut for exactly as long as the program
//! shows them as cut. When that is over (Escape, the window put away, the
//! files moved) they are taken off again, or the next paste in a file
//! manager would move files that the program said are no longer cut.

#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "macos")]
use macos as system;
#[cfg(windows)]
use windows as system;

/// The clipboard of a Linux desktop: see `fileclip`.
#[cfg(all(unix, not(target_os = "macos")))]
mod system {
    pub use crate::fileclip::Held;

    pub fn offer(paths: &[&str], _text: &str) -> Result<Held, String> {
        // (The text there is the paths, one to a line, as here.)
        crate::fileclip::offer(paths, true)
    }
}

/// The files that this program has on the clipboard as cut, for as long
/// as they are there.
pub struct Held(system::Held);

/// What the clipboard holds as text when these files (absolute paths) are
/// on it: the paths, one to a line.
pub fn text(paths: &[&str]) -> String {
    paths.join("\n")
}

/// Put these files (absolute paths) on the clipboard as cut: whoever
/// pastes them is to move them, where the system has a way of saying so.
pub fn offer(paths: &[&str]) -> Result<Held, String> {
    if paths.is_empty() {
        return Err("Nothing to put on the clipboard".to_string());
    }
    system::offer(paths, &text(paths)).map(Held)
}

impl Held {
    /// Are they still what the clipboard holds? Not once somebody has
    /// copied something else, here or in another program, and not once a
    /// file manager that moved them has emptied the clipboard.
    pub fn still(&self) -> bool {
        self.0.still()
    }

    /// Take them off the clipboard, which is empty then. What somebody
    /// else has put there since stays.
    pub fn withdraw(self) {
        self.0.withdraw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On the real clipboard of whoever runs this, so only when asked for
    /// (as the tests of `platform` that change the desktop).
    fn asked_for() -> bool {
        if !std::env::var_os("ANYTHING_TEST_DESKTOP").is_some_and(|value| !value.is_empty()) {
            eprintln!("ANYTHING_TEST_DESKTOP is not set: not tested");
            return false;
        }
        // No desktop to have a clipboard, as on a Linux build machine.
        if arboard::Clipboard::new().is_err() {
            eprintln!("no clipboard here: not tested");
            return false;
        }
        true
    }

    /// The tests of the clipboard, here and in `platform`, one after the
    /// other: there is one clipboard.
    fn alone() -> std::sync::MutexGuard<'static, ()> {
        crate::platform::CLIPBOARD_TESTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn files(folder: &std::path::Path) -> Vec<String> {
        ["a b.txt", "Zürich.jpg"]
            .iter()
            .map(|name| {
                let path = folder.join(name);
                std::fs::write(&path, name).unwrap();
                path.to_str().unwrap().to_string()
            })
            .collect()
    }

    #[test]
    fn files_that_are_cut_are_on_the_clipboard_as_files_and_as_their_paths() {
        if !asked_for() {
            return;
        }
        let _alone = alone();
        let folder = tempfile::tempdir().unwrap();
        let paths = files(folder.path());
        let paths: Vec<&str> = paths.iter().map(String::as_str).collect();

        let held = offer(&paths).unwrap();
        assert!(held.still());
        let mut clipboard = arboard::Clipboard::new().unwrap();
        // What the key for pasting brings to the window of this program.
        assert_eq!(clipboard.get_text().unwrap(), text(&paths));
        // What a file manager pastes.
        let same = |path: &std::path::Path| std::fs::canonicalize(path).unwrap();
        let listed = clipboard.get().file_list().unwrap();
        assert_eq!(
            listed.iter().map(|path| same(path)).collect::<Vec<_>>(),
            paths
                .iter()
                .map(|path| same(std::path::Path::new(path)))
                .collect::<Vec<_>>()
        );
        // Nothing changes by being looked at, nor by waiting.
        std::thread::sleep(std::time::Duration::from_millis(1200));
        assert!(held.still());

        // No longer cut: nothing is left to paste.
        held.withdraw();
        std::thread::sleep(std::time::Duration::from_millis(300));
        let mut clipboard = arboard::Clipboard::new().unwrap();
        assert!(clipboard.get().file_list().is_err());
        assert!(clipboard.get_text().is_err());
    }

    #[test]
    fn what_somebody_else_copied_since_is_left_on_the_clipboard() {
        if !asked_for() {
            return;
        }
        let _alone = alone();
        let folder = tempfile::tempdir().unwrap();
        let paths = files(folder.path());
        let paths: Vec<&str> = paths.iter().map(String::as_str).collect();

        let held = offer(&paths).unwrap();
        assert!(held.still());
        let mut other = arboard::Clipboard::new().unwrap();
        other.set_text("something else").unwrap();
        // (On Linux the thread that handed the files out hears of it.)
        let since = std::time::Instant::now();
        while held.still() && since.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(!held.still());
        held.withdraw();
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(other.get_text().unwrap(), "something else");

        // A second cut takes the place of the first, which is then no
        // longer there to be taken off.
        let first = offer(&paths[..1]).unwrap();
        let second = offer(&paths).unwrap();
        let since = std::time::Instant::now();
        while first.still() && since.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(!first.still() && second.still());
        first.withdraw();
        std::thread::sleep(std::time::Duration::from_millis(300));
        let mut clipboard = arboard::Clipboard::new().unwrap();
        assert_eq!(clipboard.get_text().unwrap(), text(&paths));
        second.withdraw();
    }

    #[test]
    fn nothing_is_not_put_on_the_clipboard() {
        assert!(offer(&[]).is_err());
        assert_eq!(text(&["/a/b", "/c d"]), "/a/b\n/c d");
    }
}
