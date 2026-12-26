//! Files that were cut, on the clipboard of macOS (the pasteboard).
//!
//! The pasteboard holds one item for each file, with its address, as the
//! Finder puts files there. There is no saying on it that files were cut:
//! the Finder moves what is on the pasteboard when it is pasted with
//! Option+Command+V, and copies it with Command+V.
//!
//! The first item also holds the paths of all of them as text. Whoever
//! pastes text gets that; so does the window toolkit, which reads the text
//! of the first item when the key for pasting is pressed.
//!
//! The pasteboard counts its changes. The count after ours tells whether
//! it still holds what was put there.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{
    NSPasteboard, NSPasteboardItem, NSPasteboardTypeFileURL, NSPasteboardTypeString,
    NSPasteboardWriting,
};
use objc2_foundation::{NSArray, NSString, NSURL};

pub struct Held {
    /// How often the pasteboard had changed when the files were on it.
    changes: isize,
}

pub fn offer(paths: &[&str], text: &str) -> Result<Held, String> {
    let failed = || "Cannot put the files on the clipboard".to_string();
    // SAFETY: the names of the kinds of things on a pasteboard, which the
    // system has for as long as the program runs.
    let (address_kind, text_kind) = unsafe { (NSPasteboardTypeFileURL, NSPasteboardTypeString) };
    let mut items: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> =
        Vec::with_capacity(paths.len());
    for (index, path) in paths.iter().enumerate() {
        let address = NSURL::fileURLWithPath(&NSString::from_str(path))
            .absoluteString()
            .ok_or_else(failed)?;
        let item = NSPasteboardItem::new();
        if !item.setString_forType(&address, address_kind) {
            return Err(failed());
        }
        if index == 0 && !item.setString_forType(&NSString::from_str(text), text_kind) {
            return Err(failed());
        }
        items.push(ProtocolObject::from_retained(item));
    }
    let pasteboard = NSPasteboard::generalPasteboard();
    pasteboard.clearContents();
    if !pasteboard.writeObjects(&NSArray::from_retained_slice(&items)) {
        log::warn!("the pasteboard did not take the files");
        return Err(failed());
    }
    Ok(Held {
        changes: pasteboard.changeCount(),
    })
}

impl Held {
    pub fn still(&self) -> bool {
        NSPasteboard::generalPasteboard().changeCount() == self.changes
    }

    pub fn withdraw(self) {
        if self.still() {
            NSPasteboard::generalPasteboard().clearContents();
        }
    }
}
