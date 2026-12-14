//! Dragging under Wayland.
//!
//! There the compositor runs a drag, and a program may only ask for one
//! while a button is down on its window: it names the press by the number
//! the compositor gave it. The window toolkit hears of presses and keeps
//! their numbers to itself. So this listens on the toolkit's connection
//! with a pointer of its own (a program may have several; each is told the
//! same), from the time the window is made, and remembers the last press.
//!
//! What is dragged is a "data source": a list of forms, and the promise to
//! write the files' names in one of them into a pipe when asked.
//!
//! The listener is made with the first window and kept until the program
//! ends, also while the program waits in the background without a window
//! (under Wayland a window that goes to the background is closed, and the
//! next one is a new window on the same connection). It is not given up
//! with each window because it cannot be given up safely: the compositor
//! tells every data device of a program what is on the clipboard, each time
//! in an object that the compositor numbers. Told to a device that this
//! side has already let go of, that object is never made here, the two
//! sides no longer agree on the numbers, and the connection — the
//! toolkit's, with the window on it — ends with "not a valid new object
//! id" at one of the next windows.

use std::io::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use wayland_client::backend::Backend;
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_data_device, wl_data_offer, wl_data_source,
    wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{event_created_child, Connection, Dispatch, Proxy as _, QueueHandle, WEnum};

use super::{Ended, Progress};
use crate::fileclip;
use crate::i18n::t;

/// The left button, as the kernel numbers it.
const BTN_LEFT: u32 = 0x110;

/// A window's use of the listener, once the window is there and is a
/// Wayland window.
#[derive(Default)]
pub struct Listener {
    link: Option<Arc<Link>>,
    looked: bool,
}

/// The listener of the program, and the connection it listens on (the
/// address of its `wl_display`). `None` for the listener where there
/// cannot be one on that connection, which is then not tried again.
static LISTENING: Mutex<Option<(usize, Option<Arc<Link>>)>> = Mutex::new(None);

fn listening() -> MutexGuard<'static, Option<(usize, Option<Arc<Link>>)>> {
    LISTENING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Stop listening. To be called when the program ends, before the window
/// toolkit lets go of its connection.
pub fn shutdown() {
    let kept = listening().take();
    if let Some((_, Some(link))) = kept {
        link.stop();
    }
}

/// What the listening thread and the window share.
#[derive(Default)]
struct Shared {
    /// The surface the pointer is over.
    over: Option<wl_surface::WlSurface>,
    /// The press of the left button that is still down: its number, and
    /// the surface it was on.
    press: Option<(u32, wl_surface::WlSurface)>,
    /// What was dragged last. Taken back if the drag is called off, or if
    /// the compositor never took it up: then the button's release is told
    /// to this program after all.
    dragged: Option<wl_data_source::WlDataSource>,
}

impl Shared {
    /// The drag, if one is on its way, does not go on.
    fn call_off(&mut self) {
        if let Some(source) = self.dragged.take() {
            if let Some(dragged) = source.data::<Dragged>() {
                dragged.end(&source, Ended::Cancelled);
            }
        }
    }
}

struct Link {
    connection: Connection,
    queue: QueueHandle<State>,
    manager: WlDataDeviceManager,
    device: wl_data_device::WlDataDevice,
    /// What a picture under the pointer is made with; `None` where the
    /// compositor is too old for one.
    painter: Option<(wl_compositor::WlCompositor, wl_shm::WlShm)>,
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

/// What is being dragged: the forms it comes in, and who hears the end.
struct Dragged {
    forms: Vec<(&'static str, Arc<Vec<u8>>)>,
    progress: Arc<Progress>,
    picture: Option<Picture>,
}

/// The picture that goes along under the pointer.
struct Picture {
    surface: wl_surface::WlSurface,
    buffer: wl_buffer::WlBuffer,
}

impl Dragged {
    /// The drag is over, one way or the other.
    fn end(&self, source: &wl_data_source::WlDataSource, ended: Ended) {
        // Once: a compositor may say that the files were taken and then,
        // of the same drag, that it was called off.
        if !self.progress.end(ended) {
            return;
        }
        source.destroy();
        if let Some(picture) = &self.picture {
            picture.surface.destroy();
            picture.buffer.destroy();
        }
    }
}

impl Listener {
    pub fn attach(&mut self, frame: &eframe::Frame) {
        use raw_window_handle::{HasDisplayHandle as _, RawDisplayHandle};
        if self.looked {
            return;
        }
        let Ok(display) = frame.display_handle() else {
            return;
        };
        self.looked = true;
        let RawDisplayHandle::Wayland(display) = display.as_raw() else {
            return;
        };
        let display = display.display.as_ptr();
        let mut kept = listening();
        if let Some((whose, link)) = &*kept {
            if *whose == display as usize {
                // The window before this one was on the same connection,
                // as every window of the program is.
                self.link = link.clone();
                return;
            }
        }
        // SAFETY: the display is the toolkit's and lives as long as its
        // event loop, which lives until the program ends. The listener is
        // stopped before that (`shutdown`).
        let link = match unsafe { Link::new(display.cast()) } {
            Ok(link) => Some(Arc::new(link)),
            Err(e) => {
                log::warn!("files cannot be dragged out of the window: {e}");
                None
            }
        };
        self.link = link.clone();
        if let Some((_, Some(other))) = kept.replace((display as usize, link)) {
            // The toolkit has never been seen to change its connection.
            other.stop();
        }
    }

    /// The window goes. The listener stays (see the top of this file), and
    /// forgets what it knows of the window.
    pub fn detach(&mut self) {
        if let Some(link) = self.link.take() {
            link.window_gone();
        }
    }

    pub fn drag(
        &mut self,
        frame: &eframe::Frame,
        paths: &[&str],
        progress: Arc<Progress>,
    ) -> Result<(), String> {
        let unable = || t("Files cannot be dragged out of the window here").to_string();
        let link = self.link.as_ref().ok_or_else(unable)?;
        let window = surface_of(frame);
        // Held until the compositor has been asked: if the button comes up
        // in between, the listener hears of it after what is dragged is
        // known here, and takes it back.
        let mut shared = link.shared.lock().unwrap_or_else(|e| e.into_inner());
        // A press on this window, and on no other: one on a window that is
        // gone since names a surface that is no longer there.
        let press = shared
            .press
            .clone()
            .filter(|(_, surface)| window == Some(surface.id().as_ptr() as usize));
        let Some((serial, surface)) = press else {
            // Let go of already: there is nothing to carry.
            drop(shared);
            progress.end(Ended::Cancelled);
            return Ok(());
        };
        let forms: Vec<(&'static str, Arc<Vec<u8>>)> = fileclip::drag_forms(paths)
            .into_iter()
            // X11's own names mean nothing here.
            .filter(|(name, _)| name.contains('/'))
            .map(|(name, bytes)| (name, Arc::new(bytes)))
            .collect();
        let names: Vec<&'static str> = forms.iter().map(|(name, _)| *name).collect();
        let picture = link.picture(paths.len() > 1);
        let shown = picture.as_ref().map(|picture| picture.surface.clone());
        let source = link.manager.create_data_source(
            &link.queue,
            Dragged {
                forms,
                progress,
                picture,
            },
        );
        for name in names {
            source.offer(name.to_string());
        }
        source.set_actions(DndAction::Copy);
        link.device
            .start_drag(Some(&source), &surface, shown.as_ref(), serial);
        shared.dragged = Some(source);
        drop(shared);
        if let Some(shown) = &shown {
            // Shown from now on: a surface has to be told so after it was
            // given its part.
            shown.commit();
        }
        link.connection.flush().map_err(|e| {
            log::warn!("cannot drag: {e}");
            unable()
        })
    }
}

impl Listener {
    /// Call the drag off, if one is on its way: what is dragged is taken
    /// back, which ends it. (Whether a key reaches the window during a
    /// drag is the compositor's affair; many call a drag off on Escape
    /// themselves.)
    pub fn cancel(&mut self) {
        let Some(link) = self.link.as_ref() else {
            return;
        };
        link.shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .call_off();
        if let Err(e) = link.connection.flush() {
            log::debug!("calling a drag off: {e}");
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.detach();
    }
}

/// The address of the window's `wl_surface`, if it is a Wayland window.
fn surface_of(frame: &eframe::Frame) -> Option<usize> {
    use raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
    match frame.window_handle().ok()?.as_raw() {
        RawWindowHandle::Wayland(window) => Some(window.surface.as_ptr() as usize),
        _ => None,
    }
}

type WaylandResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

impl Link {
    /// # Safety
    /// `display` is a live `wl_display` and stays so until `stop`.
    unsafe fn new(display: *mut std::ffi::c_void) -> WaylandResult<Link> {
        let backend = unsafe { Backend::from_foreign_display(display.cast()) };
        let connection = Connection::from_backend(backend);
        let (globals, mut events) = registry_queue_init::<State>(&connection)?;
        let queue = events.handle();
        // Version 3 is the first in which a source hears how a drag ended.
        let manager: WlDataDeviceManager = globals.bind(&queue, 3..=3, ())?;
        let seat: wl_seat::WlSeat = globals.bind(&queue, 1..=5, ())?;
        let device = manager.get_data_device(&seat, &queue, ());
        // (Version 3 of the compositor is the first that takes a picture
        // made for sharp screens; up to 4, a picture can be put beside the
        // pointer when it is attached.)
        let painter = globals
            .bind::<wl_compositor::WlCompositor, _, _>(&queue, 3..=4, ())
            .ok()
            .zip(globals.bind::<wl_shm::WlShm, _, _>(&queue, 1..=1, ()).ok());
        let shared = Arc::new(Mutex::new(Shared::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let mut state = State {
            shared: shared.clone(),
            pointer: None,
            selection: None,
            dragged_in: None,
        };
        let stopped = stop.clone();
        let thread = std::thread::Builder::new()
            .name("drag".into())
            .spawn(move || {
                while !stopped.load(Ordering::Relaxed) {
                    if let Err(e) = events.blocking_dispatch(&mut state) {
                        if !stopped.load(Ordering::Relaxed) {
                            log::warn!("no longer listening for drags: {e}");
                        }
                        break;
                    }
                }
            })?;
        Ok(Link {
            connection,
            queue,
            manager,
            device,
            painter,
            shared,
            stop,
            thread: Mutex::new(Some(thread)),
        })
    }

    /// The window that was listened for is gone, and its surface with it:
    /// nothing is over it, pressed on it or dragged from it any more.
    fn window_gone(&self) {
        let mut shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        shared.over = None;
        shared.press = None;
        shared.call_off();
        drop(shared);
        if let Err(e) = self.connection.flush() {
            log::debug!("letting go of a window: {e}");
        }
    }

    /// A picture of a sheet of paper, or of several, to go along under the
    /// pointer. `None` if it cannot be made: then nothing goes along.
    fn picture(&self, several: bool) -> Option<Picture> {
        let (compositor, shm) = self.painter.as_ref()?;
        let pixels = picture::pixels(several);
        let pipe = picture::shared_memory(&pixels)?;
        let (side, bytes) = (picture::SIDE as i32, pixels.len() as i32);
        let pool = {
            use std::os::fd::AsFd as _;
            shm.create_pool(pipe.as_fd(), bytes, &self.queue, ())
        };
        let buffer = pool.create_buffer(
            0,
            side,
            side,
            side * 4,
            wl_shm::Format::Argb8888,
            &self.queue,
            (),
        );
        pool.destroy();
        let surface = compositor.create_surface(&self.queue, ());
        // Drawn at twice the size it is shown at, for sharp screens.
        surface.set_buffer_scale(2);
        // Below and to the right of the pointer's tip, not under it.
        surface.attach(Some(&buffer), 10, 10);
        surface.damage(0, 0, side, side);
        Some(Picture { surface, buffer })
    }

    /// End the listening thread. What was asked of the compositor is not
    /// taken back (see the top of this file): the connection is about to
    /// end, and everything on it with it.
    fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        // The thread sleeps until it is told something: ask the compositor
        // for an answer, which is something.
        self.connection.display().sync(&self.queue, ());
        let _ = self.connection.flush();
        let thread = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(thread) = thread else {
            return;
        };
        let asked = Instant::now();
        while !thread.is_finished() && asked.elapsed() < Duration::from_millis(500) {
            std::thread::sleep(Duration::from_millis(5));
        }
        if thread.is_finished() {
            let _ = thread.join();
        }
    }
}

/// What the listening thread knows.
struct State {
    shared: Arc<Mutex<Shared>>,
    pointer: Option<wl_pointer::WlPointer>,
    /// What the compositor last offered of the clipboard, and of a drag
    /// into the window. Neither is wanted; both have to be let go of.
    selection: Option<wl_data_offer::WlDataOffer>,
    dragged_in: Option<wl_data_offer::WlDataOffer>,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut State,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(
        state: &mut State,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<State>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
        {
            let has_pointer = capabilities.contains(wl_seat::Capability::Pointer);
            if has_pointer && state.pointer.is_none() {
                state.pointer = Some(seat.get_pointer(queue, ()));
            } else if !has_pointer {
                if let Some(pointer) = state.pointer.take() {
                    if pointer.version() >= 3 {
                        pointer.release();
                    }
                }
            }
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for State {
    fn event(
        state: &mut State,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        let shared = || state.shared.lock().unwrap_or_else(|e| e.into_inner());
        match event {
            wl_pointer::Event::Enter { surface, .. } => shared().over = Some(surface),
            wl_pointer::Event::Leave { .. } => shared().over = None,
            wl_pointer::Event::Button {
                serial,
                button: BTN_LEFT,
                state: pressed,
                ..
            } => {
                let pressed = pressed == WEnum::Value(wl_pointer::ButtonState::Pressed);
                let mut shared = shared();
                shared.press = shared
                    .over
                    .clone()
                    .filter(|_| pressed)
                    .map(|surface| (serial, surface));
                if !pressed {
                    // While a drag is on its way the compositor keeps the
                    // button to itself. Told of its release, this program
                    // knows that the drag never began: it was let go of
                    // before the compositor was asked.
                    shared.call_off();
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlDataDeviceManager, ()> for State {
    fn event(
        _: &mut State,
        _: &WlDataDeviceManager,
        _: <WlDataDeviceManager as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
    }
}

impl Dispatch<wl_data_device::WlDataDevice, ()> for State {
    fn event(
        state: &mut State,
        _: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        // Every device of a program is told what is on the clipboard and
        // what is dragged over its windows. This one is here to drag out;
        // what it is told, it lets go of again.
        let let_go = |offer: Option<wl_data_offer::WlDataOffer>| {
            if let Some(offer) = offer {
                offer.destroy();
            }
        };
        match event {
            wl_data_device::Event::Selection { id } => {
                let_go(std::mem::replace(&mut state.selection, id));
            }
            wl_data_device::Event::Enter { id, .. } => {
                let_go(std::mem::replace(&mut state.dragged_in, id));
            }
            wl_data_device::Event::Leave | wl_data_device::Event::Drop => {
                let_go(state.dragged_in.take());
            }
            _ => {}
        }
    }

    event_created_child!(State, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, ()),
    ]);
}

impl Dispatch<wl_data_offer::WlDataOffer, ()> for State {
    fn event(
        _: &mut State,
        _: &wl_data_offer::WlDataOffer,
        _: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(
        _: &mut State,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
    }
}

impl Dispatch<wl_data_source::WlDataSource, Dragged> for State {
    fn event(
        _: &mut State,
        source: &wl_data_source::WlDataSource,
        event: wl_data_source::Event,
        dragged: &Dragged,
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        match event {
            wl_data_source::Event::Send { mime_type, fd } => {
                let Some((_, bytes)) = dragged.forms.iter().find(|(name, _)| *name == mime_type)
                else {
                    return;
                };
                // Whoever reads at the other end takes their time: not on
                // this thread, which has others to listen to.
                let bytes = bytes.clone();
                let written =
                    std::thread::Builder::new()
                        .name("drag-data".into())
                        .spawn(move || {
                            let mut pipe = std::fs::File::from(fd);
                            if let Err(e) = pipe.write_all(&bytes) {
                                log::debug!("the dragged files were not read to the end: {e}");
                            }
                        });
                if let Err(e) = written {
                    log::warn!("cannot start a thread: {e}");
                }
            }
            wl_data_source::Event::DndFinished => dragged.end(source, Ended::Dropped),
            wl_data_source::Event::Cancelled => dragged.end(source, Ended::Cancelled),
            _ => {}
        }
    }
}

/// Things that are made and then only spoken of: they say nothing that
/// matters here.
macro_rules! silent {
    ($($kind:ty),* $(,)?) => {$(
        impl Dispatch<$kind, ()> for State {
            fn event(
                _: &mut State,
                _: &$kind,
                _: <$kind as wayland_client::Proxy>::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<State>,
            ) {
            }
        }
    )*};
}

silent!(
    wl_compositor::WlCompositor,
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_buffer::WlBuffer,
    wl_surface::WlSurface,
);

/// The picture under the pointer, painted by hand: there is no toolkit
/// here to paint with.
mod picture {
    /// The picture is a square of this many pixels a side (shown at half
    /// that).
    pub const SIDE: usize = 64;

    /// A sheet of paper with its corner folded, or two of them: as `SIDE`
    /// rows of `SIDE` pixels, each blue, green, red, opacity.
    pub fn pixels(several: bool) -> Vec<u8> {
        let mut pixels = vec![0u8; SIDE * SIDE * 4];
        if several {
            sheet(&mut pixels, 20, 4);
            sheet(&mut pixels, 10, 12);
        } else {
            sheet(&mut pixels, 14, 8);
        }
        pixels
    }

    const WIDTH: usize = 34;
    const HEIGHT: usize = 44;
    const FOLD: usize = 12;

    fn sheet(pixels: &mut [u8], left: usize, top: usize) {
        const PAPER: [u8; 4] = [0xF4, 0xF2, 0xF0, 0xFF];
        const EDGE: [u8; 4] = [0x6E, 0x66, 0x60, 0xFF];
        const LINE: [u8; 4] = [0xC4, 0xBE, 0xB8, 0xFF];
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                // The corner that is folded over is cut off slantwise.
                let over = (x + FOLD).saturating_sub(WIDTH - 1);
                if over > y {
                    continue;
                }
                let on_edge = x < 2
                    || y < 2
                    || x >= WIDTH - 2
                    || y >= HEIGHT - 2
                    || over + 2 > y
                    // The fold itself.
                    || (x + FOLD >= WIDTH && y < FOLD && (x + FOLD == WIDTH || y + 1 == FOLD));
                let on_line =
                    (8..WIDTH - 8).contains(&x) && (18..HEIGHT - 8).contains(&y) && y % 7 < 2;
                let color = match (on_edge, on_line) {
                    (true, _) => EDGE,
                    (false, true) => LINE,
                    (false, false) => PAPER,
                };
                let at = ((top + y) * SIDE + left + x) * 4;
                pixels[at..at + 4].copy_from_slice(&color);
            }
        }
    }

    /// Memory that the compositor can read, holding `bytes`.
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd"))]
    pub fn shared_memory(bytes: &[u8]) -> Option<std::fs::File> {
        use std::io::Write as _;
        use std::os::fd::FromRawFd as _;
        // SAFETY: the name is a string that ends; what comes back is ours
        // alone, or an error.
        let descriptor =
            unsafe { libc::memfd_create(c"anything-drag".as_ptr(), libc::MFD_CLOEXEC) };
        if descriptor < 0 {
            return None;
        }
        // SAFETY: just made, and owned by nobody else.
        let mut memory = unsafe { std::fs::File::from_raw_fd(descriptor) };
        memory.write_all(bytes).ok()?;
        Some(memory)
    }

    #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "freebsd")))]
    pub fn shared_memory(_bytes: &[u8]) -> Option<std::fs::File> {
        None
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_picture_is_a_sheet_on_nothing() {
            for several in [false, true] {
                let pixels = pixels(several);
                assert_eq!(pixels.len(), SIDE * SIDE * 4);
                let opaque = pixels.chunks(4).filter(|pixel| pixel[3] == 0xFF).count();
                let clear = pixels.chunks(4).filter(|pixel| pixel[3] == 0).count();
                // Nothing in between, which would have to be reckoned
                // into the colours; and a good part of each.
                assert_eq!(opaque + clear, SIDE * SIDE);
                assert!(opaque > SIDE * SIDE / 4 && clear > SIDE * SIDE / 4);
                // The corners of the square are clear: also the folded
                // corner of the sheet.
                assert_eq!(pixels[3], 0);
                assert_eq!(pixels[pixels.len() - 1], 0);
            }
            // Two sheets cover more than one.
            let covered = |several| {
                pixels(several)
                    .chunks(4)
                    .filter(|pixel| pixel[3] != 0)
                    .count()
            };
            assert!(covered(true) > covered(false));
        }
    }
}
