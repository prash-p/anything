//! Look and feel: fonts, spacing and colours.

use std::sync::Arc;

use eframe::egui::{
    self, Color32, FontData, FontDefinitions, FontFamily, FontId, TextStyle, Theme, ThemePreference,
};
use serde::{Deserialize, Serialize};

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
            ThemeChoice::System => "Follow system",
            ThemeChoice::Light => "Light",
            ThemeChoice::Dark => "Dark",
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
        list.extend(unix_ui_font_candidates(
            std::env::var_os("XDG_DATA_HOME").as_deref(),
            std::env::var_os("HOME").as_deref(),
            std::env::var_os("XDG_DATA_DIRS").as_deref(),
        ));
    }
    list
}

/// Candidate Linux/Unix UI font files resolved through `XDG_DATA_HOME` and
/// `XDG_DATA_DIRS` (defaulting to `/usr/local/share` and `/usr/share` per the
/// XDG Base Directory specification) rather than hardcoded `/usr/share/fonts`
/// paths.
fn unix_ui_font_candidates(
    xdg_data_home: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
    xdg_data_dirs: Option<&std::ffi::OsStr>,
) -> Vec<std::path::PathBuf> {
    let mut bases: Vec<std::path::PathBuf> = Vec::new();
    if let Some(dir) = xdg_data_home.filter(|d| !d.is_empty()) {
        bases.push(std::path::PathBuf::from(dir));
    } else if let Some(home) = home.filter(|h| !h.is_empty()) {
        bases.push(std::path::Path::new(home).join(".local").join("share"));
    }
    let dirs = xdg_data_dirs.filter(|d| !d.is_empty());
    match dirs {
        Some(dirs) => {
            bases.extend(std::env::split_paths(dirs).filter(|p| !p.as_os_str().is_empty()))
        }
        None => bases.extend([
            std::path::PathBuf::from("/usr/local/share"),
            std::path::PathBuf::from("/usr/share"),
        ]),
    }

    let relative = [
        "truetype/inter/Inter-Regular.ttf",
        "inter/Inter-Regular.ttf",
        "opentype/inter/Inter-Regular.otf",
        "truetype/noto/NotoSans-Regular.ttf",
        "noto/NotoSans-Regular.ttf",
        "google-noto/NotoSans-Regular.ttf",
        "truetype/ubuntu/Ubuntu-R.ttf",
        "ubuntu/Ubuntu-R.ttf",
        "truetype/open-sans/OpenSans-Regular.ttf",
        "open-sans/OpenSans-Regular.ttf",
        "truetype/liberation2/LiberationSans-Regular.ttf",
        "truetype/liberation/LiberationSans-Regular.ttf",
        "liberation-sans/LiberationSans-Regular.ttf",
        "liberation/LiberationSans-Regular.ttf",
        "TTF/LiberationSans-Regular.ttf",
    ];
    let mut list = Vec::with_capacity(bases.len() * relative.len());
    for rel in relative {
        for base in &bases {
            list.push(base.join("fonts").join(rel));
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn unix_ui_fonts_follow_xdg_data_dirs_and_default_to_standard_paths() {
        let default_paths = unix_ui_font_candidates(None, Some(OsStr::new("/home/me")), None);
        assert_eq!(
            default_paths[0],
            std::path::PathBuf::from(
                "/home/me/.local/share/fonts/truetype/inter/Inter-Regular.ttf"
            )
        );
        assert_eq!(
            default_paths[1],
            std::path::PathBuf::from("/usr/local/share/fonts/truetype/inter/Inter-Regular.ttf")
        );
        assert_eq!(
            default_paths[2],
            std::path::PathBuf::from("/usr/share/fonts/truetype/inter/Inter-Regular.ttf")
        );

        let custom = unix_ui_font_candidates(
            Some(OsStr::new("/custom/data")),
            Some(OsStr::new("/home/me")),
            Some(OsStr::new("/nix/share:/opt/share")),
        );
        assert_eq!(
            custom[0],
            std::path::PathBuf::from("/custom/data/fonts/truetype/inter/Inter-Regular.ttf")
        );
        assert_eq!(
            custom[1],
            std::path::PathBuf::from("/nix/share/fonts/truetype/inter/Inter-Regular.ttf")
        );
        assert_eq!(
            custom[2],
            std::path::PathBuf::from("/opt/share/fonts/truetype/inter/Inter-Regular.ttf")
        );
    }
}
