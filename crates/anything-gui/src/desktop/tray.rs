//! The tray icon on Linux: a StatusNotifierItem on the session bus, which
//! is what KDE, Xfce, Cinnamon, MATE, LXQt and GNOME's AppIndicator
//! extension show. No toolkit is involved.

use ksni::blocking::TrayMethods as _;

use super::{Activation, Command, Desktop};
use crate::i18n::t;
use crate::icons;

pub type Handle = ksni::blocking::Handle<AnythingTray>;

pub struct AnythingTray {
    desktop: Desktop,
}

impl AnythingTray {
    /// Ask for the window, passing on the permission to take the keyboard
    /// that the tray hands out with a click.
    fn ask(&self, command: Command) {
        let mut token = ksni::current_xdg_activation_token();
        if token.is_none() {
            // Some hosts deliver the token just after the event.
            std::thread::sleep(std::time::Duration::from_millis(2));
            token = ksni::current_xdg_activation_token();
        }
        self.desktop.send_with(
            command,
            Activation {
                x11_time: None,
                token,
            },
        );
    }
}

/// The application icon in the tray's pixel format: ARGB, big endian.
fn pixmap(size: u32) -> ksni::Icon {
    let icon = icons::app_icon(size);
    let mut data = Vec::with_capacity(icon.rgba.len());
    for rgba in icon.rgba.chunks_exact(4) {
        data.extend_from_slice(&[rgba[3], rgba[0], rgba[1], rgba[2]]);
    }
    ksni::Icon {
        width: icon.width as i32,
        height: icon.height as i32,
        data,
    }
}

impl ksni::Tray for AnythingTray {
    fn id(&self) -> String {
        "anything".into()
    }

    fn title(&self) -> String {
        "Anything".into()
    }

    fn category(&self) -> ksni::Category {
        ksni::Category::ApplicationStatus
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![pixmap(22), pixmap(32), pixmap(48)]
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: "Anything".into(),
            description: t("Find files by name and by content").into(),
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.ask(Command::Show { query: None });
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::StandardItem;
        vec![
            StandardItem {
                label: t("Show Anything").into(),
                activate: Box::new(|tray: &mut Self| tray.ask(Command::Show { query: None })),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: t("Settings\u{2026}").into(),
                activate: Box::new(|tray: &mut Self| tray.ask(Command::Settings)),
                ..Default::default()
            }
            .into(),
            ksni::MenuItem::Separator,
            StandardItem {
                label: t("Quit").into(),
                activate: Box::new(|tray: &mut Self| tray.desktop.send(Command::Quit)),
                ..Default::default()
            }
            .into(),
        ]
    }

    fn watcher_online(&self) {
        self.desktop.set_tray_visible(true);
    }

    fn watcher_offline(&self, reason: ksni::OfflineReason) -> bool {
        log::debug!("tray: the host went away ({reason:?})");
        self.desktop.set_tray_visible(false);
        // Stay around: the icon comes back with the host.
        true
    }
}

/// Put the icon in the tray. Where no tray is running (yet) the icon
/// appears when one starts, which matters right after login.
pub fn start(desktop: Desktop) -> Option<Handle> {
    let tray = AnythingTray {
        desktop: desktop.clone(),
    };
    match tray.spawn() {
        Ok(handle) => {
            desktop.set_tray_visible(true);
            return Some(handle);
        }
        Err(ksni::Error::Dbus(e)) => {
            log::info!("no tray icon: cannot reach the session bus ({e})");
            return None;
        }
        Err(e) => log::info!("no tray icon for now: {e}"),
    }
    let tray = AnythingTray { desktop };
    match tray.assume_sni_available(true).spawn() {
        Ok(handle) => Some(handle),
        Err(e) => {
            log::info!("no tray icon: {e}");
            None
        }
    }
}

pub fn stop(handle: Handle) {
    handle.shutdown().wait();
}
