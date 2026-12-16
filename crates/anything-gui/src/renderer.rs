//! Which renderer draws the window, as far as that depends on what happened
//! before.
//!
//! The window is drawn with the GPU through wgpu (Vulkan, DirectX or Metal),
//! and with OpenGL where wgpu says that it cannot. A driver can also bring
//! the whole program down while wgpu makes the window or draws its first
//! frame: an access violation in the driver's own code (reported of Intel's
//! Vulkan driver on Windows, `igvk64.dll`). Nothing in the program can catch
//! that, and every start would end the same way. So it is noted beforehand:
//! a note is written next to the settings as a window is made with wgpu,
//! and deleted once the window has drawn its first frame, or once making it
//! has ended in an ordinary way. A note that is there at a start was left
//! by a program that did not live to delete it, and from then on the window
//! is drawn with OpenGL. Deleting the note has wgpu tried again; so does a
//! start with `ANYTHING_RENDERER=wgpu` that gets as far as a frame.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// The note's name, next to the settings.
pub const FILE: &str = "renderer.json";

/// What the note says, for whoever opens it. That it is there is what
/// counts.
#[derive(serde::Serialize)]
struct Note<'a> {
    renderer: &'a str,
    version: &'a str,
    about: &'a str,
}

const ABOUT: &str = "Anything writes this as it makes its window with wgpu \
    and deletes it once the window is drawn. Found when Anything starts, it \
    means that the last one ended before that, and the window is drawn with \
    OpenGL instead. Delete this file to have wgpu tried again.";

/// What is known here about drawing the window with wgpu.
#[derive(Clone, Debug)]
pub struct Memory {
    note: PathBuf,
}

impl Memory {
    pub fn at(note: PathBuf) -> Memory {
        Memory { note }
    }

    pub fn note(&self) -> &std::path::Path {
        &self.note
    }

    /// Whether a program ended here while it made a window with wgpu (and
    /// wgpu has not drawn one since).
    pub fn wgpu_ended_the_program(&self) -> bool {
        self.note.exists()
    }

    /// A window is about to be made with wgpu. The note stays until the
    /// window has drawn a frame ([`Trial::drawn`]) or [`Trial::over`] is
    /// called; if the program ends before either, it stays for good.
    pub fn trial(&self) -> Arc<Trial> {
        let noted_before = self.wgpu_ended_the_program();
        if !noted_before {
            let note = Note {
                renderer: "wgpu",
                version: env!("CARGO_PKG_VERSION"),
                about: ABOUT,
            };
            let written = serde_json::to_string_pretty(&note)
                .map_err(std::io::Error::other)
                .and_then(|text| {
                    if let Some(folder) = self.note.parent() {
                        std::fs::create_dir_all(folder)?;
                    }
                    std::fs::write(&self.note, text)
                });
            if let Err(e) = written {
                // Without the note the window is made all the same; only a
                // driver that ends the program would do so again next time.
                log::warn!("cannot write {}: {e}", self.note.display());
            }
        }
        Arc::new(Trial {
            note: self.note.clone(),
            noted_before,
            settled: AtomicBool::new(false),
        })
    }
}

/// One window being made with wgpu.
#[derive(Debug)]
pub struct Trial {
    note: PathBuf,
    /// The note was there before this window (wgpu was asked for by name
    /// all the same).
    noted_before: bool,
    /// A frame has been drawn, or the window is gone.
    settled: AtomicBool,
}

impl Trial {
    /// The window has drawn its first frame: wgpu works here. Any note,
    /// also one from before, goes.
    pub fn drawn(&self) {
        if !self.settled.swap(true, Ordering::SeqCst) {
            log::debug!("the window was drawn with wgpu");
            remove(&self.note);
        }
    }

    /// The window is gone, or was never made, and the program is still
    /// there. Without a frame drawn that proves nothing either way: a note
    /// of this window goes, one from before stays.
    pub fn over(&self) {
        if !self.settled.swap(true, Ordering::SeqCst) && !self.noted_before {
            remove(&self.note);
        }
    }
}

fn remove(note: &std::path::Path) {
    match std::fs::remove_file(note) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => log::warn!("cannot delete {}: {e}", note.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory(dir: &tempfile::TempDir) -> Memory {
        Memory::at(dir.path().join("config").join(FILE))
    }

    #[test]
    fn a_window_that_draws_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let memory = memory(&dir);
        assert!(!memory.wgpu_ended_the_program());
        let trial = memory.trial();
        // While the window is being made, a program that ended would be
        // found out at the next start.
        assert!(memory.wgpu_ended_the_program());
        trial.drawn();
        assert!(!memory.wgpu_ended_the_program());
        // The window closing afterwards changes nothing.
        trial.over();
        assert!(!memory.wgpu_ended_the_program());
    }

    #[test]
    fn a_program_that_ends_while_the_window_is_made_is_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let memory = memory(&dir);
        // The driver ends the program: neither `drawn` nor `over` comes.
        std::mem::forget(memory.trial());
        let next_start = Memory::at(memory.note().to_path_buf());
        assert!(next_start.wgpu_ended_the_program());
        let text = std::fs::read_to_string(next_start.note()).unwrap();
        let note: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(note["renderer"], "wgpu");
        assert_eq!(note["version"], env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn a_window_that_could_not_be_made_proves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let memory = memory(&dir);
        // wgpu says it cannot (and OpenGL is tried next): no note.
        memory.trial().over();
        assert!(!memory.wgpu_ended_the_program());

        // wgpu asked for by name after it once ended the program, and it
        // says it cannot: the note from before stays.
        std::mem::forget(memory.trial());
        let trial = memory.trial();
        trial.over();
        assert!(memory.wgpu_ended_the_program());
        // Asked for by name, and it draws: the note goes.
        memory.trial().drawn();
        assert!(!memory.wgpu_ended_the_program());
    }

    #[test]
    fn a_note_that_cannot_be_written_does_not_stop_the_window() {
        let dir = tempfile::tempdir().unwrap();
        // A file where the folder of the note would be.
        let blocked = dir.path().join("config");
        std::fs::write(&blocked, "").unwrap();
        let memory = Memory::at(blocked.join(FILE));
        let trial = memory.trial();
        assert!(!memory.wgpu_ended_the_program());
        trial.drawn();
        trial.over();
    }
}
