//! Look and feel: fonts, spacing and colours.

use std::sync::Arc;

use eframe::egui::{
    self, Color32, FontData, FontDefinitions, FontFamily, FontId, TextStyle, Theme, ThemePreference,
};
use serde::{Deserialize, Serialize};

use crate::i18n::t;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeChoice {
    pub const ALL: [ThemeChoice; 3] = [ThemeChoice::System, ThemeChoice::Light, ThemeChoice::Dark];

    pub fn label(self) -> &'static str {
        match self {
            ThemeChoice::System => t("Follow system"),
            ThemeChoice::Light => t("Light"),
            ThemeChoice::Dark => t("Dark"),
        }
    }

    pub fn apply(self, ctx: &egui::Context) {
        ctx.set_theme(match self {
            ThemeChoice::System => ThemePreference::System,
            ThemeChoice::Light => ThemePreference::Light,
            ThemeChoice::Dark => ThemePreference::Dark,
        });
    }
}

/// Colours that are not part of egui's own visuals.
#[derive(Clone, Copy)]
pub struct Palette {
    /// Background of a query match in text.
    pub match_bg: Color32,
    /// Background of the match the preview is positioned at.
    pub current_match_bg: Color32,
    /// Text colour on top of either match background.
    pub match_fg: Color32,
    /// Secondary text: paths, sizes, dates.
    pub dim: Color32,
    /// Even dimmer: hints and separators.
    pub faint: Color32,
    pub warning: Color32,
    pub error: Color32,
    pub good: Color32,
    /// The cloud on the icon of a file that is kept online.
    pub online: Color32,
}

impl Palette {
    pub fn of(visuals: &egui::Visuals) -> Palette {
        if visuals.dark_mode {
            Palette {
                match_bg: Color32::from_rgb(110, 84, 16),
                current_match_bg: Color32::from_rgb(196, 122, 20),
                match_fg: Color32::from_rgb(255, 244, 214),
                dim: Color32::from_gray(160),
                faint: Color32::from_gray(110),
                warning: Color32::from_rgb(240, 180, 70),
                error: Color32::from_rgb(240, 110, 100),
                good: Color32::from_rgb(110, 200, 130),
                online: Color32::from_rgb(130, 190, 245),
            }
        } else {
            Palette {
                match_bg: Color32::from_rgb(255, 232, 140),
                current_match_bg: Color32::from_rgb(255, 170, 60),
                match_fg: Color32::from_rgb(30, 25, 10),
                dim: Color32::from_gray(100),
                faint: Color32::from_gray(150),
                warning: Color32::from_rgb(170, 105, 0),
                error: Color32::from_rgb(190, 40, 40),
                good: Color32::from_rgb(30, 130, 60),
                online: Color32::from_rgb(40, 120, 205),
            }
        }
    }
}

/// Fonts that make good interface text, most preferred first. The first one
/// that exists is used; otherwise egui's bundled font stays.
fn system_ui_font_candidates() -> Vec<std::path::PathBuf> {
    let mut list = Vec::new();
    if cfg!(windows) {
        let windir = std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into());
        let fonts = std::path::Path::new(&windir).join("Fonts");
        list.push(fonts.join("segoeui.ttf"));
        list.push(fonts.join("tahoma.ttf"));
        list.push(fonts.join("arial.ttf"));
    } else if cfg!(target_os = "macos") {
        list.push("/System/Library/Fonts/SFNS.ttf".into());
        list.push("/System/Library/Fonts/Helvetica.ttc".into());
    } else {
        for path in [
            "/usr/share/fonts/truetype/inter/Inter-Regular.ttf",
            "/usr/share/fonts/inter/Inter-Regular.ttf",
            "/usr/share/fonts/opentype/inter/Inter-Regular.otf",
            "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/google-noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/truetype/ubuntu/Ubuntu-R.ttf",
            "/usr/share/fonts/ubuntu/Ubuntu-R.ttf",
            "/usr/share/fonts/truetype/open-sans/OpenSans-Regular.ttf",
            "/usr/share/fonts/open-sans/OpenSans-Regular.ttf",
            "/usr/share/fonts/truetype/liberation2/LiberationSans-Regular.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
            "/usr/share/fonts/liberation-sans/LiberationSans-Regular.ttf",
            "/usr/share/fonts/liberation/LiberationSans-Regular.ttf",
            "/usr/share/fonts/TTF/LiberationSans-Regular.ttf",
        ] {
            list.push(path.into());
        }
    }
    list
}

fn system_mono_font_candidates() -> Vec<std::path::PathBuf> {
    let mut list = Vec::new();
    if cfg!(windows) {
        let windir = std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into());
        let fonts = std::path::Path::new(&windir).join("Fonts");
        list.push(fonts.join("consola.ttf"));
    }
    list
}

fn first_readable(candidates: Vec<std::path::PathBuf>) -> Option<Vec<u8>> {
    candidates.into_iter().find_map(|path| {
        // A font file is a few hundred kilobytes; refuse anything absurd.
        let size = std::fs::metadata(&path).ok()?.len();
        if size == 0 || size > 32 << 20 {
            return None;
        }
        let bytes = std::fs::read(&path).ok()?;
        log::debug!("interface font: {}", path.display());
        Some(bytes)
    })
}

/// Install fonts and the base style for both themes.
pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    if let Some(bytes) = first_readable(system_ui_font_candidates()) {
        fonts
            .font_data
            .insert("system-ui".into(), Arc::new(FontData::from_owned(bytes)));
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "system-ui".into());
    }
    if let Some(bytes) = first_readable(system_mono_font_candidates()) {
        fonts
            .font_data
            .insert("system-mono".into(), Arc::new(FontData::from_owned(bytes)));
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, "system-mono".into());
    }
    ctx.set_fonts(fonts);

    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Small, FontId::proportional(11.5)),
            (TextStyle::Body, FontId::proportional(14.0)),
            (TextStyle::Button, FontId::proportional(14.0)),
            (TextStyle::Heading, FontId::proportional(21.0)),
            (TextStyle::Monospace, FontId::monospace(13.0)),
        ]
        .into();
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(9.0, 4.0);
        style.spacing.interact_size.y = 26.0;
        style.spacing.scroll.bar_width = 10.0;
        style.interaction.selectable_labels = true;
    });
    ctx.style_mut_of(Theme::Light, |style| {
        let visuals = &mut style.visuals;
        visuals.panel_fill = Color32::from_rgb(250, 250, 251);
        visuals.window_fill = Color32::from_rgb(252, 252, 253);
        visuals.extreme_bg_color = Color32::WHITE;
        visuals.faint_bg_color = Color32::from_rgb(243, 244, 246);
        visuals.selection.bg_fill = Color32::from_rgb(204, 226, 255);
        visuals.selection.stroke.color = Color32::from_rgb(20, 60, 130);
        visuals.hyperlink_color = Color32::from_rgb(30, 100, 210);
        visuals.widgets.noninteractive.fg_stroke.color = Color32::from_gray(40);
        // Outline fields, buttons and check boxes: white on near-white
        // would otherwise have no visible edge.
        visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, Color32::from_gray(206));
    });
    ctx.style_mut_of(Theme::Dark, |style| {
        let visuals = &mut style.visuals;
        visuals.panel_fill = Color32::from_rgb(30, 31, 34);
        visuals.window_fill = Color32::from_rgb(36, 37, 41);
        visuals.extreme_bg_color = Color32::from_rgb(20, 21, 23);
        visuals.faint_bg_color = Color32::from_rgb(38, 39, 43);
        visuals.selection.bg_fill = Color32::from_rgb(38, 79, 140);
        visuals.selection.stroke.color = Color32::from_rgb(200, 225, 255);
        visuals.hyperlink_color = Color32::from_rgb(96, 165, 250);
        visuals.widgets.noninteractive.fg_stroke.color = Color32::from_gray(215);
    });
}
