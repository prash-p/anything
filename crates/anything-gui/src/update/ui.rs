//! What the window shows about new versions: a strip above the status bar
//! when there is something to say, and a section of the settings.

use chrono::{Local, TimeZone};
use eframe::egui::{self, RichText, Ui};

use super::feed::Version;
use super::{News, Offer, Phase, Updater, View};
use crate::i18n::{t, tf};
use crate::theme::Palette;

/// Something for the window to do.
pub enum Action {
    /// Open a page in the browser.
    Open(String),
}

/// `received` of `size` bytes as a fraction.
fn fraction(received: u64, size: u64) -> f32 {
    if size == 0 {
        0.0
    } else {
        (received as f64 / size as f64).clamp(0.0, 1.0) as f32
    }
}

/// Is there anything for the strip above the status bar to say?
pub fn notice_wanted(view: &View) -> bool {
    if matches!(view.news, Some(News::NotUpdated(_))) {
        return true;
    }
    match &view.phase {
        Phase::Available(_) => !view.skipped && !view.put_off,
        Phase::InstallFailed(..) => !view.put_off,
        Phase::Fetching(..) | Phase::Installing(..) => true,
        Phase::Unknown | Phase::Newest | Phase::LookFailed(_) => false,
    }
}

/// The strip above the status bar.
pub fn notice(ui: &mut Ui, updater: &Updater, view: &View, palette: &Palette) -> Option<Action> {
    let mut action = None;
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        if let Some(News::NotUpdated(version)) = &view.news {
            ui.label(RichText::new(tf(
                "Anything {} could not be installed; this is still version {}.",
                &[&version.to_string(), &Version::current().to_string()],
            )));
            if ui.button(t("Open the download page")).clicked() {
                action = Some(Action::Open(updater.downloads().to_string()));
            }
            if ui.button(t("OK")).clicked() {
                updater.dismiss_news();
            }
            return;
        }
        match &view.phase {
            Phase::Available(offer) => action = offer_line(ui, updater, offer),
            Phase::Fetching(offer, received) => {
                let size = offer.package.as_ref().map_or(0, |package| package.size);
                ui.spinner();
                ui.label(tf("Downloading Anything {}", &[&offer.version.to_string()]));
                ui.add(
                    egui::ProgressBar::new(fraction(*received, size))
                        .desired_width(160.0)
                        .show_percentage(),
                );
                if ui.button(t("Cancel")).clicked() {
                    updater.cancel();
                }
            }
            Phase::Installing(offer) => {
                ui.spinner();
                ui.label(tf(
                    "Installing Anything {}. It starts again in a moment.",
                    &[&offer.version.to_string()],
                ));
            }
            Phase::InstallFailed(offer, why) => {
                ui.label(
                    RichText::new(tf(
                        "Anything {} could not be installed: {}.",
                        &[&offer.version.to_string(), why],
                    ))
                    .color(palette.warning),
                );
                if ui.button(t("Try again")).clicked() {
                    updater.install();
                }
                if ui.button(t("Open the download page")).clicked() {
                    action = Some(Action::Open(updater.downloads().to_string()));
                }
                if ui.button(t("Not now")).clicked() {
                    updater.later();
                }
            }
            Phase::Unknown | Phase::Newest | Phase::LookFailed(_) => {}
        }
    });
    ui.add_space(2.0);
    action
}

fn offer_line(ui: &mut Ui, updater: &Updater, offer: &Offer) -> Option<Action> {
    let mut action = None;
    ui.label(
        RichText::new(tf(
            "Anything {} is available.",
            &[&offer.version.to_string()],
        ))
        .strong(),
    );
    offer_buttons(ui, updater, offer, &mut action);
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if ui
            .button(t("Later"))
            .on_hover_text(t("Say so again the next time Anything starts."))
            .clicked()
        {
            updater.later();
        }
        if ui
            .button(t("Skip this version"))
            .on_hover_text(t("Say nothing until there is a version after this one."))
            .clicked()
        {
            updater.skip();
        }
    });
    action
}

/// The buttons that get an offered version: installed by the program
/// itself where it can, otherwise fetched by hand.
fn offer_buttons(ui: &mut Ui, updater: &Updater, offer: &Offer, action: &mut Option<Action>) {
    if offer.package.is_some() {
        if ui
            .button(t("Install and restart"))
            .on_hover_text(t(
                "Fetches the new version, checks that it is the one that was released, \
                 and puts it in place. Anything closes and starts again.",
            ))
            .clicked()
        {
            updater.install();
        }
        if ui.button(t("What\u{2019}s new")).clicked() {
            *action = Some(Action::Open(offer.page.clone()));
        }
    } else if ui
        .button(t("Open the download page"))
        .on_hover_text(&offer.page)
        .clicked()
    {
        *action = Some(Action::Open(offer.page.clone()));
    }
}

/// "today at 14:02", "on 2 December 2026".
fn when(seconds: u64) -> String {
    let Some(then) = Local.timestamp_opt(seconds as i64, 0).single() else {
        return t("some time ago").to_string();
    };
    if then.date_naive() == Local::now().date_naive() {
        then.format("today at %H:%M").to_string()
    } else {
        then.format("on %-d %B %Y").to_string()
    }
}

/// The section of the settings.
pub fn settings_section(ui: &mut Ui, updater: &Updater, palette: &Palette) -> Option<Action> {
    let view = updater.view();
    let mut action = None;
    let small = |text: String, color: egui::Color32| RichText::new(text).color(color).size(12.0);

    let mut automatic = view.automatic;
    if ui
        .checkbox(&mut automatic, t("Look for new versions"))
        .on_hover_text(tf(
            "Once a day, Anything asks {} which version is the newest. The request says \
             which version of Anything is asking, and nothing else. It is the only thing \
             Anything ever sends anywhere. A new version is installed only when you say so.",
            &[updater.host()],
        ))
        .changed()
    {
        updater.set_automatic(automatic);
    }
    ui.add_space(2.0);
    // Wrapped: what is said about a version, and the buttons that go with
    // it, can be wider than the dialog.
    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled(
                !view.looking && !matches!(view.phase, Phase::Fetching(..) | Phase::Installing(..)),
                egui::Button::new(t("Look now")),
            )
            .clicked()
        {
            updater.look_now();
        }
        let current = Version::current();
        if view.looking {
            ui.spinner();
            ui.label(small(t("Looking\u{2026}").to_string(), palette.dim));
            return;
        }
        match &view.phase {
            Phase::Unknown => {
                ui.label(small(
                    tf("This is version {}.", &[&current.to_string()]),
                    palette.dim,
                ));
            }
            Phase::Newest => {
                let looked = view.looked_at.map(when).unwrap_or_default();
                ui.label(small(
                    tf(
                        "Version {} is the newest. Looked {}.",
                        &[&current.to_string(), &looked],
                    ),
                    palette.dim,
                ));
            }
            Phase::Available(offer) => {
                ui.label(small(
                    tf(
                        "This is version {}; version {} is available.",
                        &[&current.to_string(), &offer.version.to_string()],
                    ),
                    palette.good,
                ));
                offer_buttons(ui, updater, offer, &mut action);
            }
            Phase::Fetching(offer, _) | Phase::Installing(offer) => {
                ui.spinner();
                ui.label(small(
                    tf(
                        "Version {} is on its way in.",
                        &[&offer.version.to_string()],
                    ),
                    palette.dim,
                ));
            }
            Phase::LookFailed(why) => {
                ui.label(small(
                    tf("Could not look for a new version: {}.", &[why]),
                    palette.warning,
                ));
            }
            Phase::InstallFailed(offer, why) => {
                ui.label(small(
                    tf(
                        "Version {} could not be installed: {}.",
                        &[&offer.version.to_string(), why],
                    ),
                    palette.warning,
                ));
            }
        }
    });
    if !view.signed {
        ui.add_space(2.0);
        ui.label(small(
            t(
                "This build has no key to tell a genuine release by, so it announces new \
               versions and leaves installing them to you.",
            )
            .to_string(),
            palette.faint,
        ));
    } else if updater.installation().kind().is_none() {
        ui.add_space(2.0);
        let why = if crate::appimage::image().is_some() {
            t(
                "This AppImage is a file, or is in a folder, that you may not change, so \
               Anything announces new versions and leaves installing them to you.",
            )
        } else {
            t(
                "This copy of Anything was not installed by its setup program or its \
               install.sh, so it announces new versions and leaves installing them to you.",
            )
        };
        ui.label(small(why.to_string(), palette.faint));
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::feed::{Kind, Package};

    fn view(phase: Phase) -> View {
        View {
            phase,
            looking: false,
            automatic: true,
            looked_at: None,
            skipped: false,
            put_off: false,
            news: None,
            signed: true,
        }
    }

    fn offer(version: Version) -> Offer {
        Offer {
            version,
            page: "https://example.org/notes".to_string(),
            package: Some(Package {
                platform: "linux-x86_64".to_string(),
                kind: Kind::Archive,
                url: "https://example.org/a.tar.gz".to_string(),
                size: 10,
                sha256: [0; 32],
            }),
        }
    }

    #[test]
    fn when_the_strip_is_shown() {
        let new = offer(Version(0, 3, 0));
        // Nothing to say.
        assert!(!notice_wanted(&view(Phase::Unknown)));
        assert!(!notice_wanted(&view(Phase::Newest)));
        assert!(!notice_wanted(&view(Phase::LookFailed(
            "no network".into()
        ))));
        // A new version, and what becomes of it.
        assert!(notice_wanted(&view(Phase::Available(new.clone()))));
        assert!(notice_wanted(&view(Phase::Fetching(new.clone(), 3))));
        assert!(notice_wanted(&view(Phase::Installing(new.clone()))));
        assert!(notice_wanted(&view(Phase::InstallFailed(
            new.clone(),
            "why".into()
        ))));
        // Not one that is passed over,
        let mut skipped = view(Phase::Available(new.clone()));
        skipped.skipped = true;
        assert!(!notice_wanted(&skipped));
        // nor one that was put off;
        let mut later = view(Phase::Available(new.clone()));
        later.put_off = true;
        assert!(!notice_wanted(&later));
        let mut later = view(Phase::InstallFailed(new.clone(), "why".into()));
        later.put_off = true;
        assert!(!notice_wanted(&later));
        // but a download that is on its way is always shown.
        let mut fetching = view(Phase::Fetching(new, 3));
        fetching.put_off = true;
        assert!(notice_wanted(&fetching));
        // An installation that did not go through is said, whatever else.
        let mut failed = view(Phase::Newest);
        failed.news = Some(News::NotUpdated(Version(0, 3, 0)));
        assert!(notice_wanted(&failed));
        let mut done = view(Phase::Newest);
        done.news = Some(News::Updated(Version(0, 3, 0)));
        assert!(!notice_wanted(&done));
    }

    #[test]
    fn fractions_and_times() {
        assert_eq!(fraction(0, 0), 0.0);
        assert_eq!(fraction(5, 10), 0.5);
        assert_eq!(fraction(20, 10), 1.0);
        let now = Local::now();
        let said = when(now.timestamp() as u64);
        assert!(said.starts_with("today at "), "{said}");
        // A day in 2001.
        let said = when(1_000_000_000);
        assert!(said.starts_with("on ") && said.ends_with("2001"), "{said}");
    }
}
