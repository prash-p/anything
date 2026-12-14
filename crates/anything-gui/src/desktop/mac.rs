//! macOS: the icon in the menu bar, the program's menus, the global
//! shortcut, and what the Dock and the system ask of the program.
//!
//! All of it belongs to the main thread, the only one that may talk to the
//! window system on a Mac, and all of it needs the application object that
//! the window toolkit makes. So nothing here happens before there is a
//! window ([`install`]); on a Mac the program therefore keeps one window for
//! as long as it runs, and "in the background" means that the window is not
//! on screen.

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, NSObject, NSObjectProtocol, Sel};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationWillTerminateNotification, NSEventModifierFlags, NSImage, NSMenu,
    NSMenuItem, NSStatusBar, NSStatusItem, NSVariableStatusItemLength, NSView, NSWindow,
};
use objc2_foundation::{ns_string, NSNotificationCenter, NSString};

use crate::i18n::t;

use super::hotkey::Hotkey;
use super::{Command, Desktop, HotkeyState};

define_class!(
    // SAFETY: `NSObject` asks nothing of its subclasses, and this one has
    // no `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AnythingDesktopHandler"]
    #[ivars = Desktop]
    struct Handler;

    /// What the menus, the Dock and the system call.
    impl Handler {
        #[unsafe(method(showAnything:))]
        fn show(&self, _sender: Option<&AnyObject>) {
            self.ivars().send(Command::Show { query: None });
        }

        #[unsafe(method(showSettings:))]
        fn settings(&self, _sender: Option<&AnyObject>) {
            self.ivars().send(Command::Settings);
        }

        #[unsafe(method(quitAnything:))]
        fn quit(&self, _sender: Option<&AnyObject>) {
            self.ivars().send(Command::Quit);
        }

        /// The program was started again while it runs, or its icon in the
        /// Dock was clicked.
        #[unsafe(method(reopen:withReplyEvent:))]
        fn reopen(&self, _event: Option<&AnyObject>, _reply: Option<&AnyObject>) {
            self.ivars().send(Command::Show { query: None });
        }

        /// Quit from the Dock, from another program, or because the user
        /// signs out.
        #[unsafe(method(quit:withReplyEvent:))]
        fn quit_event(&self, _event: Option<&AnyObject>, _reply: Option<&AnyObject>) {
            self.ivars().send(Command::Quit);
        }

        /// The application object ends the process itself, without going
        /// back to `main`.
        #[unsafe(method(willTerminate:))]
        fn will_terminate(&self, _notification: Option<&AnyObject>) {
            log::info!("the system ends the program");
            self.ivars().terminated();
        }
    }

    unsafe impl NSObjectProtocol for Handler {}
);

impl Handler {
    fn new(mtm: MainThreadMarker, desktop: Desktop) -> Retained<Handler> {
        let this = Self::alloc(mtm).set_ivars(desktop);
        // SAFETY: `init` of `NSObject` takes no arguments.
        unsafe { msg_send![super(this), init] }
    }
}

struct Installed {
    /// The menus call it and do not keep it alive themselves.
    _handler: Retained<Handler>,
    status_item: Option<Retained<NSStatusItem>>,
}

thread_local! {
    static INSTALLED: RefCell<Option<Installed>> = const { RefCell::new(None) };
    /// The program's window, once it is known.
    static WINDOW: RefCell<Option<Retained<NSWindow>>> = const { RefCell::new(None) };
}

/// The application object exists: shortcuts can be registered.
static READY: AtomicBool = AtomicBool::new(false);

/// A four-letter code as the system writes them.
const fn code(letters: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*letters)
}

fn menu_item(
    mtm: MainThreadMarker,
    title: &str,
    action: Sel,
    key: &str,
    target: Option<&Handler>,
) -> Retained<NSMenuItem> {
    // SAFETY: the action is a selector that takes the sender, which is
    // what menu items send.
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            Some(action),
            &NSString::from_str(key),
        )
    };
    if let Some(target) = target {
        // SAFETY: the handler outlives the menus (see `Installed`), and
        // responds to the action.
        unsafe { item.setTarget(Some(target)) };
    }
    item
}

/// The menus at the top of the screen. The window toolkit's own would do,
/// except that its Quit ends the process on the spot; this one asks the
/// program to stop the way the window's own Quit does.
fn main_menu(mtm: MainThreadMarker, app: &NSApplication, handler: &Handler) {
    let bar = NSMenu::new(mtm);

    // The first menu is shown under the program's name.
    let program = NSMenu::initWithTitle(NSMenu::alloc(mtm), ns_string!("Anything"));
    program.addItem(&menu_item(
        mtm,
        t("About Anything"),
        sel!(orderFrontStandardAboutPanel:),
        "",
        None,
    ));
    program.addItem(&NSMenuItem::separatorItem(mtm));
    program.addItem(&menu_item(
        mtm,
        t("Settings\u{2026}"),
        sel!(showSettings:),
        ",",
        Some(handler),
    ));
    program.addItem(&NSMenuItem::separatorItem(mtm));
    program.addItem(&menu_item(mtm, t("Hide Anything"), sel!(hide:), "h", None));
    let others = menu_item(
        mtm,
        t("Hide Others"),
        sel!(hideOtherApplications:),
        "h",
        None,
    );
    others
        .setKeyEquivalentModifierMask(NSEventModifierFlags::Option | NSEventModifierFlags::Command);
    program.addItem(&others);
    program.addItem(&menu_item(
        mtm,
        t("Show All"),
        sel!(unhideAllApplications:),
        "",
        None,
    ));
    program.addItem(&NSMenuItem::separatorItem(mtm));
    program.addItem(&menu_item(
        mtm,
        t("Quit Anything"),
        sel!(quitAnything:),
        "q",
        Some(handler),
    ));
    let program_item = NSMenuItem::new(mtm);
    program_item.setSubmenu(Some(&program));
    bar.addItem(&program_item);

    // There is no Edit menu on purpose: its shortcuts would be taken away
    // from the window, which copies and pastes by itself.
    let window = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(t("Window")));
    window.addItem(&menu_item(mtm, t("Close"), sel!(performClose:), "w", None));
    window.addItem(&menu_item(
        mtm,
        t("Minimize"),
        sel!(performMiniaturize:),
        "m",
        None,
    ));
    window.addItem(&menu_item(mtm, t("Zoom"), sel!(performZoom:), "", None));
    let window_item = NSMenuItem::new(mtm);
    window_item.setSubmenu(Some(&window));
    bar.addItem(&window_item);

    app.setMainMenu(Some(&bar));
    app.setWindowsMenu(Some(&window));
}

/// The icon in the menu bar, with its menu.
fn status_item(mtm: MainThreadMarker, handler: &Handler) -> Option<Retained<NSStatusItem>> {
    let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
    let Some(button) = item.button(mtm) else {
        NSStatusBar::systemStatusBar().removeStatusItem(&item);
        return None;
    };
    // One of the system's own drawings, which follow the colours of the
    // menu bar. Not the plain magnifier: that is Spotlight's.
    let image = ["doc.text.magnifyingglass", "text.magnifyingglass"]
        .into_iter()
        .find_map(|name| {
            NSImage::imageWithSystemSymbolName_accessibilityDescription(
                &NSString::from_str(name),
                Some(ns_string!("Anything")),
            )
        });
    match image {
        Some(image) => {
            image.setTemplate(true);
            button.setImage(Some(&image));
        }
        None => button.setTitle(ns_string!("Anything")),
    }
    button.setToolTip(Some(ns_string!("Anything")));

    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), ns_string!("Anything"));
    menu.addItem(&menu_item(
        mtm,
        t("Show Anything"),
        sel!(showAnything:),
        "",
        Some(handler),
    ));
    menu.addItem(&menu_item(
        mtm,
        t("Settings\u{2026}"),
        sel!(showSettings:),
        "",
        Some(handler),
    ));
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    menu.addItem(&menu_item(
        mtm,
        t("Quit Anything"),
        sel!(quitAnything:),
        "",
        Some(handler),
    ));
    item.setMenu(Some(&menu));
    Some(item)
}

/// Have the handler told when the Dock or the system wants something.
fn listen_to_the_system(handler: &Handler) {
    // SAFETY: the class and the selectors are the documented ones; the
    // handler implements both methods with these arguments, and it lives
    // as long as the program.
    unsafe {
        if let Some(class) = AnyClass::get(c"NSAppleEventManager") {
            let manager: Option<Retained<AnyObject>> = msg_send![class, sharedAppleEventManager];
            if let Some(manager) = manager {
                // "Open again": the Dock icon, or a second start from the
                // Finder.
                let _: () = msg_send![
                    &*manager,
                    setEventHandler: handler,
                    andSelector: sel!(reopen:withReplyEvent:),
                    forEventClass: code(b"aevt"),
                    andEventID: code(b"rapp"),
                ];
                let _: () = msg_send![
                    &*manager,
                    setEventHandler: handler,
                    andSelector: sel!(quit:withReplyEvent:),
                    forEventClass: code(b"aevt"),
                    andEventID: code(b"quit"),
                ];
            }
        }
        NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
            handler,
            sel!(willTerminate:),
            Some(NSApplicationWillTerminateNotification),
            None,
        );
    }
}

/// Take the program's place on the desktop: menus, the icon in the menu
/// bar, and the shortcut. Called when there is a window; doing it again
/// changes nothing.
pub fn install(desktop: &Desktop) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    if INSTALLED.with(|installed| installed.borrow().is_some()) {
        return;
    }
    let app = NSApplication::sharedApplication(mtm);
    let handler = Handler::new(mtm, desktop.clone());
    main_menu(mtm, &app, &handler);
    let status_item = status_item(mtm, &handler);
    desktop.set_tray_visible(status_item.is_some());
    listen_to_the_system(&handler);
    INSTALLED.with(|installed| {
        *installed.borrow_mut() = Some(Installed {
            _handler: handler,
            status_item,
        });
    });
    READY.store(true, Ordering::Relaxed);
    desktop.apply_hotkey();
}

/// Leave the menu bar and give up the shortcut. The handler stays: menus
/// that still exist point at it.
pub fn uninstall(desktop: &Desktop) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    set_hotkey(desktop, None);
    INSTALLED.with(|installed| {
        if let Some(installed) = installed.borrow_mut().as_mut() {
            if let Some(item) = installed.status_item.take() {
                NSStatusBar::systemStatusBar().removeStatusItem(&item);
            }
        }
    });
    WINDOW.with(|window| window.borrow_mut().take());
    desktop.set_tray_visible(false);
}

/// Remember which window is the program's. `view` is the window's content
/// view as the window toolkit hands it out.
///
/// # Safety
///
/// `view` must point to a live `NSView`.
pub unsafe fn adopt_window(view: *mut c_void) {
    if MainThreadMarker::new().is_none() || view.is_null() {
        return;
    }
    // SAFETY: the caller's promise.
    let view: &NSView = unsafe { &*view.cast() };
    WINDOW.with(|window| *window.borrow_mut() = view.window());
}

/// Keep the program's window from being seen: the window toolkit puts a
/// new window on screen once, whatever it is told. Undone by
/// [`come_forward`].
pub fn conceal_window() {
    WINDOW.with(|window| {
        if let Some(window) = &*window.borrow() {
            window.setAlphaValue(0.0);
        }
    });
}

/// Step back: the program before this one gets the keyboard again, which
/// taking a window off the screen does not do by itself.
pub fn step_back() {
    if let Some(mtm) = MainThreadMarker::new() {
        NSApplication::sharedApplication(mtm).hide(None);
    }
}

/// Come to the front, from wherever the program was.
pub fn come_forward() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    WINDOW.with(|window| {
        if let Some(window) = &*window.borrow() {
            window.setAlphaValue(1.0);
        }
    });
    let app = NSApplication::sharedApplication(mtm);
    if app.isHidden() {
        app.unhideWithoutActivation();
    }
    if !app.isActive() {
        // The newer way of asking only works when the program in front
        // agrees to step aside, which it does not know to do for a
        // shortcut.
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
    }
}

// ---------------------------------------------------------------------------
// The global shortcut. The system offers it through an old interface
// (Carbon), which is still the only one that needs no permission from the
// user: the newer ways of seeing keys go through "Input Monitoring" or
// "Accessibility".

#[repr(C)]
struct EventTypeSpec {
    class: u32,
    kind: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct EventHotKeyId {
    signature: u32,
    id: u32,
}

type EventHandler = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32;

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    static kTISPropertyUnicodeKeyLayoutData: *const c_void;

    fn GetApplicationEventTarget() -> *mut c_void;
    fn InstallEventHandler(
        target: *mut c_void,
        handler: EventHandler,
        types: usize,
        list: *const EventTypeSpec,
        user_data: *mut c_void,
        installed: *mut *mut c_void,
    ) -> i32;
    fn RegisterEventHotKey(
        key_code: u32,
        modifiers: u32,
        id: EventHotKeyId,
        target: *mut c_void,
        options: u32,
        registered: *mut *mut c_void,
    ) -> i32;
    fn UnregisterEventHotKey(registered: *mut c_void) -> i32;

    fn TISCopyCurrentKeyboardLayoutInputSource() -> *mut c_void;
    fn TISCopyCurrentASCIICapableKeyboardLayoutInputSource() -> *mut c_void;
    fn TISGetInputSourceProperty(source: *mut c_void, key: *const c_void) -> *mut c_void;
    fn LMGetKbdType() -> u8;
    fn UCKeyTranslate(
        layout: *const c_void,
        key_code: u16,
        action: u16,
        modifiers: u32,
        keyboard_type: u32,
        options: u32,
        dead_keys: *mut u32,
        capacity: usize,
        length: *mut usize,
        text: *mut u16,
    ) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFDataGetBytePtr(data: *const c_void) -> *const u8;
    fn CFRelease(object: *const c_void);
}

/// `kEventClassKeyboard`, `kEventHotKeyPressed`.
const HOTKEY_PRESSED: EventTypeSpec = EventTypeSpec {
    class: code(b"keyb"),
    kind: 5,
};
const HOTKEY_ID: EventHotKeyId = EventHotKeyId {
    signature: code(b"Anyt"),
    id: 1,
};
const CMD_KEY: u32 = 0x0100;
const SHIFT_KEY: u32 = 0x0200;
const OPTION_KEY: u32 = 0x0800;
const CONTROL_KEY: u32 = 0x1000;

struct Listener {
    desktop: Option<Desktop>,
    /// The handler for presses is installed (once, for good).
    listening: bool,
    /// What the system gave for the shortcut in use, to give it back.
    registered: usize,
}

static LISTENER: Mutex<Listener> = Mutex::new(Listener {
    desktop: None,
    listening: false,
    registered: 0,
});

unsafe extern "C" fn hotkey_pressed(_: *mut c_void, _: *mut c_void, _: *mut c_void) -> i32 {
    let desktop = LISTENER.lock().ok().and_then(|l| l.desktop.clone());
    if let Some(desktop) = desktop {
        desktop.send(Command::Toggle);
    }
    0
}

/// The letter a key gives on its own with this keyboard layout.
///
/// # Safety
///
/// `layout` must point to the layout data of an input source.
unsafe fn letter_of(layout: *const c_void, key_code: u16) -> Option<char> {
    /// `kUCKeyActionDisplay`: what the key shows, without side effects.
    const DISPLAY: u16 = 3;
    /// `kUCKeyTranslateNoDeadKeysMask`.
    const NO_DEAD_KEYS: u32 = 1;
    let mut dead_keys = 0u32;
    let mut text = [0u16; 4];
    let mut length = 0usize;
    // SAFETY: the buffers are as large as the call is told.
    let status = unsafe {
        UCKeyTranslate(
            layout,
            key_code,
            DISPLAY,
            0,
            LMGetKbdType() as u32,
            NO_DEAD_KEYS,
            &mut dead_keys,
            text.len(),
            &mut length,
            text.as_mut_ptr(),
        )
    };
    if status != 0 || length != 1 {
        return None;
    }
    char::from_u32(text[0] as u32).map(|c| c.to_ascii_lowercase())
}

/// The key that types `letter` with the keyboard layout in use, so that a
/// shortcut is where its letter is (on a German keyboard Z and Y are the
/// other way round; on a French one A is where Q is elsewhere).
fn key_for_letter(letter: char) -> Option<u32> {
    type Source = unsafe extern "C" fn() -> *mut c_void;
    let sources: [Source; 2] = [
        TISCopyCurrentKeyboardLayoutInputSource,
        // For layouts without Latin letters: the one the system itself
        // falls back on for shortcuts.
        TISCopyCurrentASCIICapableKeyboardLayoutInputSource,
    ];
    for source in sources {
        // SAFETY: plain calls; the source is released below, and the
        // layout data belongs to it.
        unsafe {
            let source = source();
            if source.is_null() {
                continue;
            }
            let data = TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData);
            let found = if data.is_null() {
                None
            } else {
                let layout = CFDataGetBytePtr(data.cast()).cast::<c_void>();
                // The keys of the main block have the low numbers.
                (0..0x40u16).find(|key| letter_of(layout, *key) == Some(letter))
            };
            CFRelease(source.cast());
            if found.is_some() {
                return found.map(u32::from);
            }
        }
    }
    None
}

/// Register `hotkey` with the system in place of the one registered
/// before. `false` when that cannot be done from here; otherwise the
/// outcome is reported to `desktop`, now or when the window system is up.
pub fn set_hotkey(desktop: &Desktop, hotkey: Option<Hotkey>) -> bool {
    if MainThreadMarker::new().is_none() {
        return false;
    }
    if !READY.load(Ordering::Relaxed) {
        // `install` asks again.
        return true;
    }
    let mut listener = LISTENER.lock().unwrap();
    if listener.registered != 0 {
        // SAFETY: the value is what `RegisterEventHotKey` gave.
        unsafe { UnregisterEventHotKey(listener.registered as *mut c_void) };
        listener.registered = 0;
    }
    let Some(hotkey) = hotkey else {
        return true;
    };
    listener.desktop = Some(desktop.clone());
    if !listener.listening {
        // SAFETY: the handler is a function of the expected type that
        // lives as long as the program; one event type is listed.
        let status = unsafe {
            InstallEventHandler(
                GetApplicationEventTarget(),
                hotkey_pressed,
                1,
                &HOTKEY_PRESSED,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if status != 0 {
            log::warn!("cannot listen for the global shortcut: error {status}");
            return false;
        }
        listener.listening = true;
    }
    let key_code = match hotkey.letter().and_then(key_for_letter) {
        Some(key_code) => key_code,
        None => hotkey.mac_key_code(),
    };
    let mut modifiers = 0;
    for (held, bit) in [
        (hotkey.ctrl, CONTROL_KEY),
        (hotkey.alt, OPTION_KEY),
        (hotkey.shift, SHIFT_KEY),
        (hotkey.logo, CMD_KEY),
    ] {
        if held {
            modifiers |= bit;
        }
    }
    let mut registered = std::ptr::null_mut();
    // SAFETY: `registered` receives the registration.
    let status = unsafe {
        RegisterEventHotKey(
            key_code,
            modifiers,
            HOTKEY_ID,
            GetApplicationEventTarget(),
            0,
            &mut registered,
        )
    };
    let state = if status == 0 {
        listener.registered = registered as usize;
        log::debug!("global shortcut {hotkey}: key {key_code:#x}, modifiers {modifiers:#x}");
        HotkeyState::Active(hotkey)
    } else {
        log::info!("the system refuses the shortcut {hotkey}: error {status}");
        HotkeyState::Taken(hotkey)
    };
    drop(listener);
    desktop.set_hotkey_state(state);
    true
}
