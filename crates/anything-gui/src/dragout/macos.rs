//! Dragging on macOS.
//!
//! The view of the window begins a "dragging session" with the files, each
//! as its address and with its icon to go along under the pointer. The
//! system runs the session, and tells its source (an object made here) what
//! may be done with the files, and how it ended.

use std::cell::RefCell;
use std::sync::Arc;

use crate::i18n::t;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{
    define_class, msg_send, AnyThread as _, DefinedClass, MainThreadMarker, MainThreadOnly,
};
use objc2_app_kit::{
    NSApplication, NSDragOperation, NSDraggingContext, NSDraggingItem, NSDraggingSession,
    NSDraggingSource, NSEvent, NSEventModifierFlags, NSEventType, NSPasteboardWriting, NSView,
    NSWindow, NSWorkspace,
};
use objc2_foundation::{NSArray, NSPoint, NSRect, NSSize, NSString, NSURL};

use super::{Ended, Progress};

/// The side of the icon that goes along, in points.
const SIDE: f64 = 32.0;
/// Up to so many files have their own icon looked up, and lie a little
/// apart under the pointer; the rest lie under the last of them.
const SPREAD: usize = 6;

define_class!(
    // SAFETY: `NSObject` asks nothing of its subclasses, and this one has
    // no `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AnythingDragSource"]
    #[ivars = (Arc<Progress>, isize)]
    struct Source;

    unsafe impl NSObjectProtocol for Source {}

    unsafe impl NSDraggingSource for Source {
        /// What may be done with the files, in this program and in others:
        /// they may be copied or pointed to. Nothing is moved away.
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn operations(
            &self,
            _session: &NSDraggingSession,
            _context: NSDraggingContext,
        ) -> NSDragOperation {
            NSDragOperation::Copy | NSDragOperation::Link
        }

        #[unsafe(method(draggingSession:endedAtPoint:operation:))]
        fn ended(&self, _session: &NSDraggingSession, at: NSPoint, operation: NSDragOperation) {
            let (progress, own) = self.ivars();
            // The window toolkit takes files that are dropped on its
            // window, ours among them. Let go of at home, the files went
            // nowhere.
            let over = NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(at, 0, self.mtm());
            progress.end(if operation == NSDragOperation::None || over == *own {
                Ended::Cancelled
            } else {
                Ended::Dropped
            });
        }
    }
);

impl Source {
    /// A source for files dragged out of the window with the number `own`.
    fn new(mtm: MainThreadMarker, progress: Arc<Progress>, own: isize) -> Retained<Source> {
        let this = Self::alloc(mtm).set_ivars((progress, own));
        // SAFETY: `init` of `NSObject` takes no arguments.
        unsafe { msg_send![super(this), init] }
    }
}

thread_local! {
    /// The source of the last session, kept for as long as the system may
    /// still call it.
    static SOURCE: RefCell<Option<Retained<Source>>> = const { RefCell::new(None) };
}

/// Begin to drag these files out of the window. Returns at once;
/// `progress` hears how it ends.
pub fn drag(
    frame: &eframe::Frame,
    paths: &[String],
    progress: Arc<Progress>,
) -> Result<(), String> {
    use raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
    let unable = || t("Files cannot be dragged out of the window").to_string();
    let mtm = MainThreadMarker::new().ok_or_else(unable)?;
    let handle = frame.window_handle().map_err(|_| unable())?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return Err(unable());
    };
    // SAFETY: the handle is the window toolkit's view, which is there for
    // as long as the window is; this is the main thread.
    let view: &NSView = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    let window = view.window().ok_or_else(unable)?;
    // Where the pointer is: in the window, and in the view (whose "up" may
    // be the other way).
    let in_window = window.mouseLocationOutsideOfEventStream();
    let at = view.convertPoint_fromView(in_window, None);

    let workspace = NSWorkspace::sharedWorkspace();
    let mut icon = None;
    let mut items = Vec::with_capacity(paths.len());
    for (index, path) in paths.iter().enumerate() {
        let path = NSString::from_str(path);
        let address = NSURL::fileURLWithPath(&path);
        let writer: &ProtocolObject<dyn NSPasteboardWriting> = ProtocolObject::from_ref(&*address);
        let item = NSDraggingItem::initWithPasteboardWriter(NSDraggingItem::alloc(), writer);
        if index < SPREAD || icon.is_none() {
            let found = workspace.iconForFile(&path);
            found.setSize(NSSize::new(SIDE, SIDE));
            icon = Some(found);
        }
        let apart = index.min(SPREAD - 1) as f64 * 4.0;
        let place = NSRect::new(
            NSPoint::new(at.x - SIDE / 2.0 + apart, at.y - SIDE / 2.0 + apart),
            NSSize::new(SIDE, SIDE),
        );
        let picture: Option<&AnyObject> = icon.as_deref().map(|icon| -> &AnyObject { icon });
        // SAFETY: a picture is what an item shows.
        unsafe { item.setDraggingFrame_contents(place, picture) };
        items.push(item);
    }
    let items = NSArray::from_retained_slice(&items);

    // A session begins with the event that the pointer was dragged by. The
    // toolkit has taken that event and gone on; one like it is made.
    let now = NSApplication::sharedApplication(mtm)
        .currentEvent()
        .map_or(0.0, |event| event.timestamp());
    let dragged = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        NSEventType::LeftMouseDragged,
        in_window,
        NSEventModifierFlags::empty(),
        now,
        window.windowNumber(),
        None,
        0,
        1,
        1.0,
    )
    .ok_or_else(unable)?;

    let source = Source::new(mtm, progress, window.windowNumber());
    let _session = view.beginDraggingSessionWithItems_event_source(
        &items,
        &dragged,
        ProtocolObject::from_ref(&*source),
    );
    SOURCE.with(|kept| kept.replace(Some(source)));
    Ok(())
}
