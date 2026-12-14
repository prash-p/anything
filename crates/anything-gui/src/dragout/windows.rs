//! Dragging on Windows.
//!
//! The shell makes the object that stands for the files: the very one a
//! folder window drags, with every form in it that anything on Windows
//! takes files in. The shell also runs the drag, and draws what goes along
//! under the pointer. The call that does so returns when the button is let
//! go or Escape is pressed; until then the system hands out the window's
//! messages itself, as it does while a window is being moved, and the
//! window goes on being drawn.

use std::cell::{Cell, RefCell};
use std::os::windows::ffi::OsStrExt as _;
use std::sync::Arc;

use crate::i18n::t;

use windows::core::PCWSTR;
use windows::Win32::System::Com::{IBindCtx, IDataObject};
use windows::Win32::System::Ole::{
    IDropSource, OleInitialize, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_NONE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, ILCreateFromPathW, ILFree, SHCreateShellItemArrayFromIDLists, SHDoDragDrop,
};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetSystemMetrics, PostMessageW, SetWindowLongPtrW,
    GWLP_WNDPROC, HWND_MESSAGE, SM_SWAPBUTTON, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP,
};

use super::{Ended, Progress};

/// The message that tells the window below to begin the drag.
const BEGIN: u32 = WM_APP + 0x0d;

thread_local! {
    /// A window that nobody sees, of the window's thread. The system runs
    /// a drag as a call that returns when the drag is over, and hands out
    /// the thread's messages itself until then. Made from within the
    /// drawing of a frame, that call would keep the frame from ever being
    /// finished, and the window asked to draw it again and again. A
    /// message to this window is handled between frames.
    static STARTER: Cell<Option<HWND>> = const { Cell::new(None) };
    /// What is to be dragged once the message arrives, and who hears the
    /// end.
    static WAITING: RefCell<Option<(IDataObject, Arc<Progress>)>> = const { RefCell::new(None) };
}

/// Make this thread, the window's, ready for dragging. Early, as the
/// window toolkit would do it for a window that takes drops: before
/// anything else decides how this thread talks to the system's objects.
pub fn prepare() {
    // SAFETY: plain calls. Neither is ever undone: the thread lives as
    // long as the program. `starter` is a window procedure, and is given
    // to a window of this thread.
    unsafe {
        if let Err(e) = OleInitialize(None) {
            log::warn!("files cannot be dragged out of the window: {e}");
            return;
        }
        // A window of a kind the system has, that only takes messages.
        match CreateWindowExW(
            WINDOW_EX_STYLE(0),
            windows::core::w!("STATIC"),
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        ) {
            Ok(window) => {
                let starter: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT =
                    starter;
                SetWindowLongPtrW(window, GWLP_WNDPROC, starter as usize as isize);
                STARTER.set(Some(window));
            }
            Err(e) => log::warn!("files cannot be dragged out of the window: {e}"),
        }
    }
}

/// The procedure of the window that nobody sees.
unsafe extern "system" fn starter(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == BEGIN {
        if let Some((files, progress)) = WAITING.take() {
            run(&files, &progress);
        }
        return LRESULT(0);
    }
    // SAFETY: what the system handed in is handed on.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

/// Whether the button that drags is down, as the system knows it now.
fn held() -> bool {
    // SAFETY: plain calls.
    unsafe {
        let button = if GetSystemMetrics(SM_SWAPBUTTON) != 0 {
            VK_RBUTTON
        } else {
            VK_LBUTTON
        };
        GetAsyncKeyState(i32::from(button.0)) < 0
    }
}

/// Begin to drag these files out of the window. Returns at once; the drag
/// begins when the frame that is being drawn is done, and `progress`
/// hears how it ends.
pub fn drag(paths: &[String], progress: Arc<Progress>) -> Result<(), String> {
    let failed = |e: windows::core::Error| {
        log::warn!("cannot drag: {e}");
        "Cannot drag the files".to_string()
    };
    let Some(window) = STARTER.get() else {
        return Err(t("Files cannot be dragged out of the window").to_string());
    };
    // SAFETY: the thread was made ready in `prepare`.
    let files = unsafe { data_object(paths) }.map_err(failed)?;
    WAITING.set(Some((files, progress)));
    // SAFETY: a message to a window of this thread.
    unsafe { PostMessageW(Some(window), BEGIN, WPARAM(0), LPARAM(0)) }.map_err(|e| {
        WAITING.set(None);
        failed(e)
    })
}

/// Drag the files until they are dropped or the drag is called off; then
/// `progress` knows which.
fn run(files: &IDataObject, progress: &Progress) {
    if !held() {
        // Let go of already. The system would take that for the end of
        // the drag, and drop the files on whatever the pointer is over.
        progress.end(Ended::Cancelled);
        return;
    }
    // SAFETY: a plain call into the system, with what it asks for; the
    // thread was made ready in `prepare`. No source of our own: the
    // shell's ends the drag when the button is let go, and calls it off
    // on Escape.
    let effect = unsafe {
        SHDoDragDrop(
            None,
            files,
            None::<&IDropSource>,
            DROPEFFECT_COPY | DROPEFFECT_LINK,
        )
    };
    progress.end(match effect {
        Ok(effect) if effect != DROPEFFECT_NONE => Ended::Dropped,
        _ => Ended::Cancelled,
    });
}

/// The names the shell knows files by, let go of when this is.
struct Names(Vec<*const ITEMIDLIST>);

impl Drop for Names {
    fn drop(&mut self) {
        for name in &self.0 {
            // SAFETY: each was made by `ILCreateFromPathW` and is let go
            // of once.
            unsafe { ILFree(Some(*name)) };
        }
    }
}

/// The object that stands for these files (absolute paths), as the shell
/// makes it. Files that are gone are left out.
///
/// # Safety
/// COM is set up on this thread.
unsafe fn data_object(paths: &[String]) -> windows::core::Result<IDataObject> {
    let mut names = Names(Vec::with_capacity(paths.len()));
    for path in paths {
        let wide: Vec<u16> = std::ffi::OsStr::new(path)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let name = unsafe { ILCreateFromPathW(PCWSTR(wide.as_ptr())) };
        if !name.is_null() {
            names.0.push(name);
        }
    }
    if names.0.is_empty() {
        return Err(windows::core::Error::from_hresult(
            windows::Win32::Foundation::E_INVALIDARG,
        ));
    }
    let files = unsafe { SHCreateShellItemArrayFromIDLists(&names.0) }?;
    unsafe { files.BindToHandler(None::<&IBindCtx>, &BHID_DataObject) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
    use windows::Win32::System::Ole::{ReleaseStgMedium, CF_HDROP};
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

    /// What a program reads that files are dropped on: the list of them,
    /// in the form every such program on Windows understands.
    fn dropped(files: &IDataObject) -> Vec<String> {
        let wanted = FORMATETC {
            cfFormat: CF_HDROP.0,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        unsafe {
            let mut medium = files.GetData(&wanted).expect("no list of files");
            let list = HDROP(medium.u.hGlobal.0);
            let count = DragQueryFileW(list, u32::MAX, None);
            let names = (0..count)
                .map(|index| {
                    let length = DragQueryFileW(list, index, None) as usize;
                    let mut name = vec![0u16; length + 1];
                    DragQueryFileW(list, index, Some(&mut name));
                    String::from_utf16_lossy(&name[..length])
                })
                .collect();
            ReleaseStgMedium(&mut medium);
            names
        }
    }

    #[test]
    fn what_is_dragged_is_the_files() {
        let folder = tempfile::tempdir().unwrap();
        let mut paths = Vec::new();
        for name in ["a b.txt", "Zürich.jpg", "sub"] {
            let path = folder.path().join(name);
            if name == "sub" {
                std::fs::create_dir(&path).unwrap();
            } else {
                std::fs::write(&path, name).unwrap();
            }
            paths.push(path.to_str().unwrap().to_string());
        }
        // One that is not there is not dragged, and not in the way.
        let gone = folder.path().join("gone.txt");
        let mut asked = paths.clone();
        asked.insert(1, gone.to_str().unwrap().to_string());

        let got = unsafe {
            let _ = OleInitialize(None);
            dropped(&data_object(&asked).unwrap())
        };
        // The shell writes a path in its own way (the long names of
        // folders, for one); the files are the same.
        let same = |path: &String| std::fs::canonicalize(path).unwrap();
        assert_eq!(
            got.iter().map(same).collect::<Vec<_>>(),
            paths.iter().map(same).collect::<Vec<_>>()
        );

        // Nothing that is there: nothing to drag.
        let nothing = [gone.to_str().unwrap().to_string()];
        assert!(unsafe { data_object(&nothing) }.is_err());
    }
}
