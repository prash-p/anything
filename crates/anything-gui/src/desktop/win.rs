//! The notification-area icon and the global shortcut on Windows.
//!
//! Both need a window to receive their messages. It lives on a thread of
//! its own, is never shown, and has nothing to do with the main window.

use std::cell::Cell;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;

use crate::i18n::t;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
};
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, GetSystemMetrics, GetWindowLongPtrW, LoadIconW,
    LoadImageW, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
    SetForegroundWindow, SetMenuDefaultItem, SetWindowLongPtrW, TrackPopupMenu, TranslateMessage,
    GWLP_USERDATA, HICON, IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTCOLOR, MF_SEPARATOR, MF_STRING,
    MSG, SM_CXSMICON, SM_CYSMICON, TPM_BOTTOMALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY, WM_HOTKEY, WM_LBUTTONDBLCLK, WM_LBUTTONUP,
    WM_NULL, WM_RBUTTONUP, WNDCLASSW,
};

use super::hotkey::Hotkey;
use super::{Command, Desktop, HotkeyState};

/// The icon tells us about clicks with this message.
const WM_TRAY: u32 = WM_APP + 1;
/// Asks the thread to register the wanted shortcut.
const WM_APPLY_HOTKEY: u32 = WM_APP + 2;

const ICON_ID: u32 = 1;
const HOTKEY_ID: i32 = 1;

const MENU_SHOW: usize = 1;
const MENU_SETTINGS: usize = 2;
const MENU_QUIT: usize = 3;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Handle of the thread that owns the icon and the shortcut.
pub struct Shell {
    window: Arc<AtomicIsize>,
    wanted: Arc<Mutex<Option<Hotkey>>>,
    thread: JoinHandle<()>,
}

/// What the window procedure works with. Only ever shared: the window
/// procedure is re-entered while a menu is open.
struct State {
    desktop: Desktop,
    wanted: Arc<Mutex<Option<Hotkey>>>,
    icon: HICON,
    /// Explorer broadcasts this when the taskbar is (re)created.
    taskbar_created: u32,
    registered: Cell<bool>,
}

impl Shell {
    pub fn start(desktop: Desktop) -> Option<Shell> {
        let window = Arc::new(AtomicIsize::new(0));
        let wanted = Arc::new(Mutex::new(None));
        let (ready_tx, ready_rx) = mpsc::channel();
        let thread = {
            let (window, wanted) = (window.clone(), wanted.clone());
            std::thread::Builder::new()
                .name("tray".into())
                .spawn(move || run(desktop, wanted, window, ready_tx))
                .ok()?
        };
        // The thread says whether its window exists.
        match ready_rx.recv() {
            Ok(true) => Some(Shell {
                window,
                wanted,
                thread,
            }),
            _ => {
                log::warn!("no tray icon and no global shortcut: cannot create their window");
                None
            }
        }
    }

    fn post(&self, message: u32) {
        let hwnd = self.window.load(Ordering::Relaxed) as HWND;
        // SAFETY: posting to a window handle is safe from any thread; a
        // stale handle makes the call fail.
        unsafe { PostMessageW(hwnd, message, 0, 0) };
    }

    /// Change the shortcut; the thread reports how it went.
    pub fn set_hotkey(&self, hotkey: Option<Hotkey>) {
        *self.wanted.lock().unwrap() = hotkey;
        self.post(WM_APPLY_HOTKEY);
    }

    pub fn stop(self) {
        self.post(WM_CLOSE);
        let _ = self.thread.join();
    }
}

fn run(
    desktop: Desktop,
    wanted: Arc<Mutex<Option<Hotkey>>>,
    window: Arc<AtomicIsize>,
    ready: mpsc::Sender<bool>,
) {
    // SAFETY: plain Win32 calls with valid, NUL-terminated strings; the
    // state stored in the window is freed only after the message loop, when
    // the window is gone.
    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let class_name = wide("AnythingShell");
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: class_name.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassW(&class);
        let title = wide("Anything");
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            let _ = ready.send(false);
            return;
        }
        // The application icon is resource 1 of the executable.
        let mut icon = LoadImageW(
            instance,
            // MAKEINTRESOURCE: a resource number in place of a name.
            std::ptr::without_provenance::<u16>(1),
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_DEFAULTCOLOR,
        ) as HICON;
        if icon.is_null() {
            icon = LoadIconW(std::ptr::null_mut(), IDI_APPLICATION);
        }
        let taskbar_created = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
        let state = Box::into_raw(Box::new(State {
            desktop,
            wanted,
            icon,
            taskbar_created,
            registered: Cell::new(false),
        }));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);
        add_icon(hwnd, &*state);
        window.store(hwnd as isize, Ordering::Relaxed);
        let _ = ready.send(true);

        let mut message: MSG = std::mem::zeroed();
        while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        window.store(0, Ordering::Relaxed);
        drop(Box::from_raw(state));
    }
}

fn icon_data(hwnd: HWND, state: &State) -> NOTIFYICONDATAW {
    // SAFETY: the structure is plain data; all-zero is a valid value.
    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = ICON_ID;
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    data.uCallbackMessage = WM_TRAY;
    data.hIcon = state.icon;
    for (slot, unit) in data.szTip.iter_mut().zip("Anything".encode_utf16()) {
        *slot = unit;
    }
    data
}

fn add_icon(hwnd: HWND, state: &State) {
    let data = icon_data(hwnd, state);
    // Fails while the taskbar does not exist yet (right after sign-in);
    // the "TaskbarCreated" message brings us back here.
    let added = unsafe { Shell_NotifyIconW(NIM_ADD, &data) } != 0;
    state.desktop.set_tray_visible(added);
}

fn apply_hotkey(hwnd: HWND, state: &State) {
    if state.registered.replace(false) {
        unsafe { UnregisterHotKey(hwnd, HOTKEY_ID) };
    }
    let Some(hotkey) = *state.wanted.lock().unwrap() else {
        return;
    };
    let mut modifiers = MOD_NOREPEAT;
    for (held, flag) in [
        (hotkey.ctrl, MOD_CONTROL),
        (hotkey.alt, MOD_ALT),
        (hotkey.shift, MOD_SHIFT),
        (hotkey.logo, MOD_WIN),
    ] {
        if held {
            modifiers |= flag;
        }
    }
    // Fails when another program registered the same combination.
    let registered = unsafe { RegisterHotKey(hwnd, HOTKEY_ID, modifiers, hotkey.vk()) } != 0;
    state.registered.set(registered);
    state.desktop.set_hotkey_state(if registered {
        HotkeyState::Active(hotkey)
    } else {
        HotkeyState::Taken(hotkey)
    });
}

fn show_menu(hwnd: HWND, state: &State) {
    // SAFETY: the menu handle is created and destroyed here.
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        AppendMenuW(
            menu,
            MF_STRING,
            MENU_SHOW,
            wide(t("Show Anything")).as_ptr(),
        );
        SetMenuDefaultItem(menu, MENU_SHOW as u32, 0);
        AppendMenuW(
            menu,
            MF_STRING,
            MENU_SETTINGS,
            wide(t("Settings\u{2026}")).as_ptr(),
        );
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(menu, MF_STRING, MENU_QUIT, wide(t("Quit")).as_ptr());
        let mut at = POINT { x: 0, y: 0 };
        GetCursorPos(&mut at);
        // Without this the menu does not close when the user clicks away.
        SetForegroundWindow(hwnd);
        let chosen = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
            at.x,
            at.y,
            0,
            hwnd,
            std::ptr::null(),
        );
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);
        match chosen as usize {
            MENU_SHOW => state.desktop.send(Command::Show { query: None }),
            MENU_SETTINGS => state.desktop.send(Command::Settings),
            MENU_QUIT => state.desktop.send(Command::Quit),
            _ => {}
        }
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: the pointer is set by `run` before any message of ours can
    // arrive and stays valid until the message loop ends.
    let state = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State).as_ref() };
    let Some(state) = state else {
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    };
    match message {
        WM_TRAY => match lparam as u32 {
            WM_LBUTTONUP | WM_LBUTTONDBLCLK => state.desktop.send(Command::Show { query: None }),
            WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(hwnd, state),
            _ => {}
        },
        WM_HOTKEY => state.desktop.send(Command::Toggle),
        WM_APPLY_HOTKEY => apply_hotkey(hwnd, state),
        WM_CLOSE => unsafe {
            DestroyWindow(hwnd);
        },
        WM_DESTROY => unsafe {
            if state.registered.replace(false) {
                UnregisterHotKey(hwnd, HOTKEY_ID);
            }
            Shell_NotifyIconW(NIM_DELETE, &icon_data(hwnd, state));
            state.desktop.set_tray_visible(false);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            PostQuitMessage(0);
        },
        other if other == state.taskbar_created && other != 0 => add_icon(hwnd, state),
        _ => return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
    0
}
