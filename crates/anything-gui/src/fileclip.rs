//! Files on the clipboard of a Linux desktop.
//!
//! There a clipboard holds nothing: whoever copied last *owns* it and is
//! asked for the contents when somebody pastes, in whichever of the offered
//! forms the asker likes best. File managers do not agree on one form for
//! files, so they are offered in each:
//!
//! * `text/uri-list` — GNOME Files, Dolphin, and programs in general;
//! * `x-special/gnome-copied-files` — Nemo, Caja, Thunar, PCManFM and the
//!   older GNOME Files, which read nothing else. Its first line says what
//!   pasting is to do with the files: `copy`, or `cut`, which moves them;
//! * `application/x-kde-cutselection` — where Dolphin and the other
//!   programs of KDE read whether the files were cut;
//! * as text, the paths, one to a line — so that pasting into a letter or
//!   a terminal gives something too, and so that the program knows its own
//!   cut again when the key for pasting is pressed in its window (see
//!   `app.rs`).
//!
//! The owner is a thread of this program, so what was copied can be pasted
//! for as long as the program runs (in the background counts) and nobody
//! else has copied. Whether that is still so can be asked (`Held`), and
//! the files can be taken off the clipboard again: files that are no
//! longer cut must not be moved by the next paste in a file manager.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::protocol::xproto::{
    self, Atom, AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode,
    SelectionNotifyEvent, SelectionRequestEvent, Window, WindowClass,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::platform::file_uri;

/// One form of the contents: its name, and the bytes.
pub(crate) type Form = (&'static str, Vec<u8>);

pub(crate) const URI_LIST: &str = "text/uri-list";
const COPIED_FILES: &str = "x-special/gnome-copied-files";
const KDE_CUT_SELECTION: &str = "application/x-kde-cutselection";
/// The names that text goes by, the last being X11's own. (Its older ones,
/// `STRING` and `TEXT`, promise an encoding that the name of a file need
/// not fit into; every asker of the last thirty years knows this one.)
const TEXT: [&str; 3] = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING"];

/// What is offered for these files (absolute paths). `cut` marks them to be
/// moved instead of copied.
fn forms(paths: &[&str], cut: bool) -> Vec<Form> {
    let uris: Vec<String> = paths.iter().map(|path| file_uri(path)).collect();
    // Lines of a URI list end as lines do on the network, the last too.
    let mut uri_list = String::new();
    for uri in &uris {
        uri_list.push_str(uri);
        uri_list.push_str("\r\n");
    }
    // What is to be done with the files on pasting, then the files; no end
    // of line after the last, which older file managers take for a file
    // without a name.
    let verb = if cut { "cut" } else { "copy" };
    let copied = format!("{verb}\n{}", uris.join("\n"));
    let text = paths.join("\n");
    let mut forms = vec![
        (URI_LIST, uri_list.into_bytes()),
        (COPIED_FILES, copied.into_bytes()),
        (KDE_CUT_SELECTION, vec![if cut { b'1' } else { b'0' }]),
    ];
    forms.extend(TEXT.map(|name| (name, text.clone().into_bytes())));
    forms
}

/// What is offered for files that are dragged, without operation markers.
pub(crate) fn drag_forms(paths: &[&str]) -> Vec<Form> {
    let mut forms = forms(paths, false);
    forms.retain(|(name, _)| *name != COPIED_FILES && *name != KDE_CUT_SELECTION);
    forms
}

/// What this program has on the clipboard, for as long as it is there.
pub struct Held {
    /// Until somebody else copies, or the clipboard is emptied.
    ours: Arc<AtomicBool>,
    way: Way,
}

/// Which clipboard it is on.
enum Way {
    Wayland,
    X11 {
        connection: Arc<RustConnection>,
        window: Window,
        clipboard: Atom,
    },
}

impl Held {
    /// Is it still what the clipboard holds?
    pub fn still(&self) -> bool {
        self.ours.load(Ordering::Relaxed)
    }

    /// Take it off the clipboard, which is empty then. What somebody else
    /// has put there since stays.
    pub fn withdraw(self) {
        if !self.still() {
            return;
        }
        let emptied = match &self.way {
            Way::Wayland => {
                use wl_clipboard_rs::copy::{clear, ClipboardType, Seat};
                clear(ClipboardType::Regular, Seat::All).map_err(|e| e.to_string())
            }
            Way::X11 {
                connection,
                window,
                clipboard,
            } => disown(connection, *window, *clipboard).map_err(|e| e.to_string()),
        };
        match emptied {
            // (The thread that hands them out hears of it and ends.)
            Ok(()) => self.ours.store(false, Ordering::Relaxed),
            Err(e) => log::warn!("cannot take the files off the clipboard: {e}"),
        }
    }
}

/// Put these files on the clipboard. `cut` marks them to be moved instead of
/// copied by whoever pastes them. They are the program's to hand out from
/// then on; see the top of this file.
pub fn offer(paths: &[&str], cut: bool) -> Result<Held, String> {
    let forms = forms(paths, cut);
    // A desktop of the newer kind (Wayland), if it lets a program without
    // the keyboard set the clipboard. Not all do; where not, such desktops
    // carry what a program of the older kind (X11) copies over to the
    // others, so that way is next.
    if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|name| !name.is_empty()) {
        match wayland(&forms) {
            Ok(held) => return Ok(held),
            Err(e) => log::debug!("no clipboard over Wayland ({e}): trying X11"),
        }
    }
    x11(forms)
}

fn wayland(forms: &[Form]) -> Result<Held, String> {
    use wl_clipboard_rs::copy::{MimeSource, MimeType, Options, Source};
    // Every form under its own name, X11's name for text among them:
    // programs of the older kind that run on such a desktop ask for it.
    let sources: Vec<MimeSource> = forms
        .iter()
        .map(|(name, bytes)| MimeSource {
            source: Source::Bytes(bytes.clone().into_boxed_slice()),
            mime_type: MimeType::Specific(name.to_string()),
        })
        .collect();
    let mut options = Options::new();
    // The library would offer the first form that is called text under
    // every other name for text as well. The first is the list of
    // addresses, and whoever asks for text is to get the paths.
    options.omit_additional_text_mime_types(true);
    // Handed out by the thread that asks for it, which is one of ours
    // (below): when the library's call returns there, the clipboard is no
    // longer ours.
    options.foreground(true);
    let ours = Arc::new(AtomicBool::new(false));
    let (told, hear) = std::sync::mpsc::channel();
    let handing_out = ours.clone();
    let spawned = std::thread::Builder::new()
        .name("clipboard".into())
        .spawn(move || {
            let prepared = match options.prepare_copy_multi(sources) {
                Ok(prepared) => {
                    handing_out.store(true, Ordering::Relaxed);
                    let _ = told.send(Ok(()));
                    prepared
                }
                Err(e) => {
                    let _ = told.send(Err(e.to_string()));
                    return;
                }
            };
            if let Err(e) = prepared.serve() {
                log::warn!("the files on the clipboard are no longer handed out: {e}");
            }
            handing_out.store(false, Ordering::Relaxed);
        });
    if let Err(e) = spawned {
        log::warn!("cannot start a thread: {e}");
        return Err("Cannot put the files on the clipboard".to_string());
    }
    hear.recv()
        .map_err(|_| "the thread for the clipboard ended".to_string())??;
    Ok(Held {
        ours,
        way: Way::Wayland,
    })
}

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        TARGETS,
        TIMESTAMP,
    }
}

/// What is handed out to those who ask for a selection of an X server (the
/// clipboard is one, what is being dragged another), and since when.
pub(crate) struct Offer {
    pub selection: Atom,
    /// The forms by their names as the server numbers them.
    pub forms: Vec<(Atom, Vec<u8>)>,
    /// When the selection became ours, by the server's clock.
    pub since: u32,
    targets: Atom,
    timestamp: Atom,
}

/// The clipboard of an X server, owned through a window that is never
/// shown.
struct Owner {
    /// Shared with whoever may take the files off the clipboard again.
    connection: Arc<RustConnection>,
    window: Window,
    offer: Offer,
    /// Until the clipboard is somebody else's.
    ours: Arc<AtomicBool>,
}

fn x11(forms: Vec<Form>) -> Result<Held, String> {
    let owner = Owner::take(forms).map_err(|e| {
        log::warn!("cannot put files on the clipboard: {e}");
        "Cannot put the files on the clipboard".to_string()
    })?;
    let held = Held {
        ours: owner.ours.clone(),
        way: Way::X11 {
            connection: owner.connection.clone(),
            window: owner.window,
            clipboard: owner.offer.selection,
        },
    };
    let spawned = std::thread::Builder::new()
        .name("clipboard".into())
        .spawn(move || {
            let ours = owner.ours.clone();
            if let Err(e) = owner.serve() {
                log::warn!("the files on the clipboard are no longer handed out: {e}");
            }
            ours.store(false, Ordering::Relaxed);
        });
    spawned.map(|_| held).map_err(|e| {
        log::warn!("cannot start a thread: {e}");
        "Cannot put the files on the clipboard".to_string()
    })
}

/// Give the clipboard up, if `window` still owns it: then nobody does, and
/// there is nothing to paste.
fn disown(connection: &RustConnection, window: Window, clipboard: Atom) -> X11Result<()> {
    if connection.get_selection_owner(clipboard)?.reply()?.owner == window {
        connection
            .set_selection_owner(x11rb::NONE, clipboard, x11rb::CURRENT_TIME)?
            .check()?;
    }
    Ok(())
}

pub(crate) type X11Result<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// A window that is never shown, to own a selection through.
pub(crate) fn hidden_window(connection: &RustConnection, screen: usize) -> X11Result<Window> {
    let root = connection.setup().roots[screen].root;
    let window = connection.generate_id()?;
    connection
        .create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            window,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )?
        .check()?;
    Ok(window)
}

impl Offer {
    /// Become the owner of `selection` through `window` (one of
    /// `hidden_window`), to hand out `forms`.
    pub fn take(
        connection: &RustConnection,
        window: Window,
        selection: Atom,
        forms: Vec<Form>,
    ) -> X11Result<Offer> {
        let atoms = Atoms::new(connection)?.reply()?;
        // Everything is sent in one piece; a list too long for that is
        // refused here and not when somebody asks for it.
        let room = connection.maximum_request_bytes().saturating_sub(256);
        if forms.iter().any(|(_, bytes)| bytes.len() > room) {
            return Err("too many files for one piece".into());
        }
        let cookies: Vec<_> = forms
            .iter()
            .map(|(name, _)| connection.intern_atom(false, name.as_bytes()))
            .collect::<Result<_, _>>()?;
        let mut numbered = Vec::with_capacity(forms.len());
        for (cookie, (_, bytes)) in cookies.into_iter().zip(forms) {
            numbered.push((cookie.reply()?.atom, bytes));
        }
        // The server's clock is read off a change it reports: owning "since
        // now" would lose against anyone who names a time.
        connection.change_property8(
            PropMode::APPEND,
            window,
            atoms.TIMESTAMP,
            AtomEnum::STRING,
            &[],
        )?;
        connection.flush()?;
        let since = loop {
            if let Event::PropertyNotify(event) = connection.wait_for_event()? {
                break event.time;
            }
        };
        connection.set_selection_owner(window, selection, since)?;
        if connection.get_selection_owner(selection)?.reply()?.owner != window {
            return Err("the selection went to somebody else".into());
        }
        Ok(Offer {
            selection,
            forms: numbered,
            since,
            targets: atoms.TARGETS,
            timestamp: atoms.TIMESTAMP,
        })
    }

    /// Answer one who asks for the selection.
    pub fn answer(
        &self,
        connection: &RustConnection,
        request: SelectionRequestEvent,
    ) -> X11Result<()> {
        // Askers from before 1989 name no property; the target stands in.
        let property = match request.property {
            x11rb::NONE => request.target,
            property => property,
        };
        let written = if request.selection != self.selection {
            false
        } else if request.target == self.targets {
            let mut targets = vec![self.targets, self.timestamp];
            targets.extend(self.forms.iter().map(|(atom, _)| *atom));
            connection
                .change_property32(
                    PropMode::REPLACE,
                    request.requestor,
                    property,
                    AtomEnum::ATOM,
                    &targets,
                )?
                .check()
                .is_ok()
        } else if request.target == self.timestamp {
            connection
                .change_property32(
                    PropMode::REPLACE,
                    request.requestor,
                    property,
                    AtomEnum::INTEGER,
                    &[self.since],
                )?
                .check()
                .is_ok()
        } else if let Some((atom, bytes)) =
            self.forms.iter().find(|(atom, _)| *atom == request.target)
        {
            // (The asker's window may be gone by now: then nothing is
            // written and nothing answered that anyone hears.)
            connection
                .change_property8(PropMode::REPLACE, request.requestor, property, *atom, bytes)?
                .check()
                .is_ok()
        } else {
            false
        };
        let answer = SelectionNotifyEvent {
            response_type: xproto::SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: request.time,
            requestor: request.requestor,
            selection: request.selection,
            target: request.target,
            property: if written { property } else { x11rb::NONE },
        };
        connection.send_event(false, request.requestor, EventMask::NO_EVENT, answer)?;
        Ok(())
    }
}

impl Owner {
    /// Become the owner of the clipboard.
    fn take(forms: Vec<Form>) -> X11Result<Owner> {
        let (connection, screen) = RustConnection::connect(None)?;
        let window = hidden_window(&connection, screen)?;
        let clipboard = connection.intern_atom(false, b"CLIPBOARD")?.reply()?.atom;
        let offer = Offer::take(&connection, window, clipboard, forms)?;
        Ok(Owner {
            connection: Arc::new(connection),
            window,
            offer,
            ours: Arc::new(AtomicBool::new(true)),
        })
    }

    /// Answer those who paste, until somebody else copies or the clipboard
    /// is given up (`disown`).
    fn serve(self) -> X11Result<()> {
        loop {
            match self.connection.wait_for_event()? {
                Event::SelectionClear(event)
                    if event.selection == self.offer.selection && event.owner == self.window =>
                {
                    return Ok(());
                }
                Event::SelectionRequest(event) => {
                    self.offer.answer(&self.connection, event)?;
                    self.connection.flush()?;
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_offered_in_the_forms_that_file_managers_read() {
        let paths = &["/home/me/a b.txt", "/home/me/Fotos/Zürich.jpg"];
        let uri_list = "file:///home/me/a%20b.txt\r\nfile:///home/me/Fotos/Z%C3%BCrich.jpg\r\n";
        let uris = "file:///home/me/a%20b.txt\nfile:///home/me/Fotos/Z%C3%BCrich.jpg";
        let text = "/home/me/a b.txt\n/home/me/Fotos/Zürich.jpg";
        for (cut, verb, kde) in [(false, "copy", b'0'), (true, "cut", b'1')] {
            let forms = forms(paths, cut);
            let of = |name: &str| {
                let (_, bytes) = forms.iter().find(|(form, _)| *form == name).unwrap();
                String::from_utf8(bytes.clone()).unwrap()
            };
            assert_eq!(of(URI_LIST), uri_list);
            assert_eq!(of(COPIED_FILES), format!("{verb}\n{uris}"));
            assert_eq!(
                forms
                    .iter()
                    .find(|(name, _)| *name == KDE_CUT_SELECTION)
                    .unwrap()
                    .1,
                [kde]
            );
            for text_name in TEXT {
                assert_eq!(of(text_name), text);
            }
            assert_eq!(forms.len(), 3 + TEXT.len());
        }
    }

    #[test]
    fn drag_offers_no_operation_form() {
        let forms = drag_forms(&["/home/me/a.txt"]);
        assert!(forms
            .iter()
            .all(|(name, _)| *name != COPIED_FILES && *name != KDE_CUT_SELECTION));
        assert!(forms.iter().any(|(name, _)| *name == URI_LIST));
    }
}
