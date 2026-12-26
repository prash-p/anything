//! Files that were cut, on the clipboard of Windows.
//!
//! Three things go there: the list of the files, in the form that every
//! program on Windows takes files in; what is to be done with them on
//! pasting, in the form that Explorer writes when it cuts ("Preferred
//! DropEffect": move); and the paths as text.
//!
//! Windows keeps what is put on its clipboard, and counts the changes to
//! it. The count after ours tells whether it still holds what was put
//! there.

use std::os::windows::ffi::OsStrExt as _;

use windows_sys::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardSequenceNumber, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};

/// Text, two bytes to a character.
const CF_UNICODETEXT: u32 = 13;
/// A list of files.
const CF_HDROP: u32 = 15;
/// What whoever pastes is to do with the files: move them.
const DROPEFFECT_MOVE: u32 = 2;

pub struct Held {
    /// How often the clipboard had changed when the files were on it.
    changes: u32,
}

/// The clipboard, open for this program until this is let go of.
struct Open;

impl Open {
    /// Another program may have it open for a moment: tried for a while.
    fn new() -> Option<Open> {
        for _ in 0..40 {
            // SAFETY: a plain call; no window of ours is named as the one
            // that has it open.
            if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
                return Some(Open);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        None
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: it was opened by this thread in `new`.
        unsafe { CloseClipboard() };
    }
}

fn wide(text: &str) -> impl Iterator<Item = u16> + '_ {
    std::ffi::OsStr::new(text).encode_wide()
}

/// The list of files as the system takes it (`DROPFILES`): where the names
/// begin, then the names, each ended by a zero and the last by two.
fn file_list(paths: &[&str]) -> Vec<u8> {
    const HEAD: u32 = 20;
    let mut list = Vec::new();
    list.extend_from_slice(&HEAD.to_le_bytes());
    // No place where they were dropped (two numbers and a yes or no).
    list.extend_from_slice(&[0; 12]);
    // The names are two bytes to a character.
    list.extend_from_slice(&1u32.to_le_bytes());
    for path in paths {
        for unit in wide(path).chain(std::iter::once(0)) {
            list.extend_from_slice(&unit.to_le_bytes());
        }
    }
    list.extend_from_slice(&0u16.to_le_bytes());
    list
}

fn text_of(text: &str) -> Vec<u8> {
    wide(text)
        .chain(std::iter::once(0))
        .flat_map(u16::to_le_bytes)
        .collect()
}

/// Put `bytes` on the open clipboard in this form.
fn put(form: u32, bytes: &[u8]) -> bool {
    // SAFETY: memory of the kind the clipboard takes, written to while it
    // is held in place and for no more than its length. Once the clipboard
    // has it, it is the system's; if not, it is given back.
    unsafe {
        let memory: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
        if memory.is_null() {
            return false;
        }
        let place = GlobalLock(memory);
        if place.is_null() {
            GlobalFree(memory);
            return false;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), place.cast::<u8>(), bytes.len());
        GlobalUnlock(memory);
        let taken: HANDLE = SetClipboardData(form, memory);
        if taken.is_null() {
            GlobalFree(memory);
            return false;
        }
        true
    }
}

pub fn offer(paths: &[&str], text: &str) -> Result<Held, String> {
    let failed = || "Cannot put the files on the clipboard".to_string();
    let name: Vec<u16> = wide("Preferred DropEffect")
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: a plain call with a text that ends in a zero.
    let effect = unsafe { RegisterClipboardFormatW(name.as_ptr()) };
    {
        let _open = Open::new().ok_or_else(failed)?;
        // SAFETY: the clipboard is open.
        if unsafe { EmptyClipboard() } == 0 || !put(CF_HDROP, &file_list(paths)) {
            log::warn!("cannot put files on the clipboard");
            return Err(failed());
        }
        // Without these two the files are there all the same: to be
        // copied by whoever pastes, and not to be known again by the
        // program, which then puts the text there itself.
        if effect == 0 || !put(effect, &DROPEFFECT_MOVE.to_le_bytes()) {
            log::warn!("cannot say on the clipboard that the files are to be moved");
            return Err(failed());
        }
        if !put(CF_UNICODETEXT, &text_of(text)) {
            log::warn!("cannot put the paths of the files on the clipboard");
            return Err(failed());
        }
    }
    // (Counted once the clipboard is closed, which is when a change is
    // done.)
    // SAFETY: a plain call.
    let changes = unsafe { GetClipboardSequenceNumber() };
    Ok(Held { changes })
}

impl Held {
    pub fn still(&self) -> bool {
        // SAFETY: a plain call.
        unsafe { GetClipboardSequenceNumber() == self.changes }
    }

    pub fn withdraw(self) {
        if !self.still() {
            return;
        }
        let Some(_open) = Open::new() else {
            log::warn!("cannot take the files off the clipboard");
            return;
        };
        // Changed while it was being opened: then it is somebody else's.
        if self.still() {
            // SAFETY: the clipboard is open.
            unsafe { EmptyClipboard() };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_of_files_is_as_the_system_reads_it() {
        let list = file_list(&[r"C:\a b.txt", r"D:\ü"]);
        // Where the names begin; then that they are two bytes a character.
        assert_eq!(&list[..4], &20u32.to_le_bytes());
        assert_eq!(&list[16..20], &1u32.to_le_bytes());
        let names: Vec<u16> = list[20..]
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        let expected: Vec<u16> = "C:\\a b.txt\0D:\\ü\0\0".encode_utf16().collect();
        assert_eq!(names, expected);
        assert_eq!(text_of("a"), [b'a', 0, 0, 0]);
    }
}
