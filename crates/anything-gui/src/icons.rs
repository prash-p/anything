//! Small vector icons painted directly, so they stay crisp at any scale and
//! no image assets are needed.

use anything_core::filetypes::Category;
use eframe::egui::{
    self, pos2, vec2, Color32, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind, Ui,
};

/// Signature colour of a file category.
pub fn category_color(category: Category) -> Color32 {
    match category {
        Category::Folder => Color32::from_rgb(232, 174, 60),
        Category::Document => Color32::from_rgb(43, 124, 211),
        Category::Pdf => Color32::from_rgb(217, 69, 59),
        Category::Spreadsheet => Color32::from_rgb(46, 158, 91),
        Category::Presentation => Color32::from_rgb(224, 123, 57),
        Category::Text => Color32::from_rgb(128, 136, 148),
        Category::Code => Color32::from_rgb(139, 111, 214),
        Category::Image => Color32::from_rgb(36, 163, 163),
        Category::Audio => Color32::from_rgb(214, 91, 160),
        Category::Video => Color32::from_rgb(91, 107, 214),
        Category::Archive => Color32::from_rgb(162, 123, 79),
        Category::Executable => Color32::from_rgb(95, 107, 122),
        Category::Ebook => Color32::from_rgb(150, 130, 40),
        Category::Other => Color32::from_rgb(160, 164, 171),
    }
}

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let lerp = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(lerp(a.r(), b.r()), lerp(a.g(), b.g()), lerp(a.b(), b.b()))
}

/// Paint the icon for a file category inside `rect` (roughly square).
pub fn paint_category(painter: &Painter, rect: Rect, category: Category) {
    let color = category_color(category);
    let size = rect.width().min(rect.height());
    let rect = Rect::from_center_size(rect.center(), vec2(size, size));
    if category == Category::Folder {
        paint_folder(painter, rect, color);
    } else {
        paint_page(painter, rect, color);
    }
}

/// A small cloud over the lower right corner of an icon: the contents of
/// the file are kept online. `behind` is the colour of what the icon is
/// on, for a rim that sets the cloud off from the icon.
pub fn paint_online_badge(painter: &Painter, icon: Rect, color: Color32, behind: Color32) {
    let w = icon.width() * 0.66;
    let h = w * 0.6;
    let left = icon.right() - w * 0.74;
    let bottom = icon.bottom() + h * 0.08;
    let puffs = [
        (pos2(left + w * 0.26, bottom - h * 0.34), h * 0.34),
        (pos2(left + w * 0.52, bottom - h * 0.52), h * 0.46),
        (pos2(left + w * 0.78, bottom - h * 0.32), h * 0.32),
    ];
    let base = Rect::from_min_max(
        pos2(left + w * 0.26, bottom - h * 0.42),
        pos2(left + w * 0.78, bottom),
    );
    for grow in [1.2, 0.0] {
        let paint = if grow > 0.0 { behind } else { color };
        painter.rect_filled(base.expand(grow), 0.0, paint);
        for (centre, radius) in puffs {
            painter.circle_filled(centre, radius + grow, paint);
        }
    }
}

fn paint_folder(painter: &Painter, rect: Rect, color: Color32) {
    let w = rect.width();
    let h = rect.height();
    let left = rect.left() + w * 0.06;
    let right = rect.right() - w * 0.06;
    let top = rect.top() + h * 0.18;
    let bottom = rect.bottom() - h * 0.14;
    let radius = w * 0.09;
    // Tab behind the body.
    let tab = Rect::from_min_max(pos2(left, top), pos2(left + w * 0.42, top + h * 0.3));
    painter.rect_filled(tab, radius, mix(color, Color32::BLACK, 0.18));
    let body = Rect::from_min_max(pos2(left, top + h * 0.14), pos2(right, bottom));
    painter.rect_filled(body, radius, color);
}

fn paint_page(painter: &Painter, rect: Rect, color: Color32) {
    let w = rect.width();
    let h = rect.height();
    let left = rect.left() + w * 0.17;
    let right = rect.right() - w * 0.17;
    let top = rect.top() + h * 0.06;
    let bottom = rect.bottom() - h * 0.06;
    let fold = w * 0.26;
    let outline: Vec<Pos2> = vec![
        pos2(left, top),
        pos2(right - fold, top),
        pos2(right, top + fold),
        pos2(right, bottom),
        pos2(left, bottom),
    ];
    painter.add(Shape::convex_polygon(outline, color, Stroke::NONE));
    // Folded corner.
    let corner: Vec<Pos2> = vec![
        pos2(right - fold, top),
        pos2(right, top + fold),
        pos2(right - fold, top + fold),
    ];
    painter.add(Shape::convex_polygon(
        corner,
        mix(color, Color32::WHITE, 0.55),
        Stroke::NONE,
    ));
    // Two "text" lines.
    let line = mix(color, Color32::WHITE, 0.75);
    let stroke = Stroke::new((h * 0.07).max(1.0), line);
    let inset = w * 0.12;
    for fraction in [0.58, 0.76] {
        let y = top + (bottom - top) * fraction;
        painter.line_segment([pos2(left + inset, y), pos2(right - inset, y)], stroke);
    }
}

/// Interface symbols painted as shapes. Symbol characters are missing from
/// many fonts (and from the bundled ones), so text cannot be relied on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Symbol {
    /// Triangle pointing up.
    Up,
    /// Triangle pointing down.
    Down,
    /// Triangle pointing left.
    Left,
    /// Triangle pointing right.
    Right,
    Plus,
    Minus,
    /// A cross, for "clear" and "close".
    Close,
    /// A cog wheel, for settings.
    Gear,
    /// The outline of a star: something that can be kept.
    Star,
    /// A star: something that is kept.
    StarFilled,
    /// A clock face, for what was before.
    Clock,
}

/// Paint `symbol` centred in `rect`, as large as the smaller side allows.
pub fn paint_symbol(painter: &Painter, rect: Rect, symbol: Symbol, color: Color32) {
    let c = rect.center();
    let r = rect.width().min(rect.height()) / 2.0;
    match symbol {
        Symbol::Up | Symbol::Down => {
            let dir = if symbol == Symbol::Up { -1.0 } else { 1.0 };
            let (w, h) = (r * 0.95, r * 0.55);
            painter.add(Shape::convex_polygon(
                vec![
                    pos2(c.x - w, c.y - dir * h),
                    pos2(c.x + w, c.y - dir * h),
                    pos2(c.x, c.y + dir * h),
                ],
                color,
                Stroke::NONE,
            ));
        }
        Symbol::Left | Symbol::Right => {
            let dir = if symbol == Symbol::Left { -1.0 } else { 1.0 };
            let (w, h) = (r * 0.55, r * 0.95);
            painter.add(Shape::convex_polygon(
                vec![
                    pos2(c.x - dir * w, c.y - h),
                    pos2(c.x - dir * w, c.y + h),
                    pos2(c.x + dir * w, c.y),
                ],
                color,
                Stroke::NONE,
            ));
        }
        Symbol::Plus | Symbol::Minus => {
            let d = r * 0.9;
            let stroke = Stroke::new((r * 0.28).max(1.3), color);
            painter.line_segment([c - vec2(d, 0.0), c + vec2(d, 0.0)], stroke);
            if symbol == Symbol::Plus {
                painter.line_segment([c - vec2(0.0, d), c + vec2(0.0, d)], stroke);
            }
        }
        Symbol::Close => {
            let d = r * 0.8;
            let stroke = Stroke::new((r * 0.28).max(1.3), color);
            painter.line_segment([c - vec2(d, d), c + vec2(d, d)], stroke);
            painter.line_segment([c + vec2(-d, d), c + vec2(d, -d)], stroke);
        }
        Symbol::Gear => {
            let stroke = Stroke::new((r * 0.3).max(1.4), color);
            painter.circle_stroke(c, r * 0.5, stroke);
            for tooth in 0..8 {
                let angle = tooth as f32 * std::f32::consts::TAU / 8.0;
                let dir = vec2(angle.cos(), angle.sin());
                painter.line_segment([c + dir * (r * 0.62), c + dir * r], stroke);
            }
        }
        Symbol::Star | Symbol::StarFilled => {
            // The star with five points whose sides are straight lines from
            // point to point: its ten corners, a point first.
            const INNER: f32 = 0.381_966;
            let r = r * 1.1;
            let corner = |index: usize| {
                let angle =
                    index as f32 * std::f32::consts::TAU / 10.0 - std::f32::consts::FRAC_PI_2;
                let radius = if index.is_multiple_of(2) {
                    r
                } else {
                    r * INNER
                };
                c + vec2(angle.cos(), angle.sin()) * radius
            };
            if symbol == Symbol::StarFilled {
                // Five triangles, each from a point to the two corners
                // across from it. They lie over one another in the middle,
                // so that no seam shows between them.
                for point in (0..10).step_by(2) {
                    painter.add(Shape::convex_polygon(
                        vec![
                            corner(point),
                            corner((point + 3) % 10),
                            corner((point + 7) % 10),
                        ],
                        color,
                        Stroke::NONE,
                    ));
                }
            } else {
                painter.add(Shape::closed_line(
                    (0..10).map(corner).collect(),
                    Stroke::new((r * 0.18).max(1.1), color),
                ));
            }
        }
        Symbol::Clock => {
            let stroke = Stroke::new((r * 0.22).max(1.2), color);
            painter.circle_stroke(c, r * 0.95, stroke);
            // Three o'clock, which reads at any size.
            painter.line_segment([c, c - vec2(0.0, r * 0.55)], stroke);
            painter.line_segment([c, c + vec2(r * 0.45, 0.0)], stroke);
        }
    }
}

/// A square button that shows a painted symbol. Without `frame` the
/// background appears only while the pointer is over it.
pub fn symbol_button(ui: &mut Ui, symbol: Symbol, side: f32, frame: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(side, side), Sense::click());
    if ui.is_rect_visible(rect) {
        let visuals = ui.style().interact(&response);
        if frame || response.hovered() || response.has_focus() {
            ui.painter().rect(
                rect,
                visuals.corner_radius,
                visuals.weak_bg_fill,
                visuals.bg_stroke,
                StrokeKind::Inside,
            );
        }
        let inner = Rect::from_center_size(rect.center(), vec2(side, side) * 0.5);
        paint_symbol(ui.painter(), inner, symbol, visuals.fg_stroke.color);
    }
    response
}

/// A small status light: filled, or hollow for a partial state.
pub fn status_light(ui: &mut Ui, color: Color32, filled: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(9.0, 9.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        if filled {
            ui.painter().circle_filled(rect.center(), 4.0, color);
        } else {
            ui.painter()
                .circle_stroke(rect.center(), 3.3, Stroke::new(1.5, color));
        }
    }
    response
}

/// The side of the picture that the window is given as its icon. (On a Mac
/// this is the picture in the Dock, which shows it large.)
pub const WINDOW_ICON: u32 = if cfg!(target_os = "macos") { 512 } else { 256 };

/// The pictures of the application icon that the program carries, smallest
/// first: PNG files that `examples/make_icons.rs` makes from the drawings
/// `assets/logo.svg` and `assets/logo-small.svg`.
#[cfg(not(target_os = "macos"))]
const PICTURES: &[(u32, &[u8])] = &[
    (22, include_bytes!("../../../assets/app/icon-22.png")),
    (32, include_bytes!("../../../assets/icons/anything-32.png")),
    (48, include_bytes!("../../../assets/icons/anything-48.png")),
    (
        256,
        include_bytes!("../../../assets/icons/anything-256.png"),
    ),
];
/// On a Mac the one for the Dock, where the pictures of programs leave
/// room around their tiles. (The icon in the menu bar is one of the
/// system's.)
#[cfg(target_os = "macos")]
const PICTURES: &[(u32, &[u8])] = &[(512, include_bytes!("../../../assets/app/icon-mac-512.png"))];

/// The application icon as window icon data, `size` dots wide and high.
pub fn app_icon(size: u32) -> egui::IconData {
    // The picture of that size, or else the next larger one made smaller.
    let (_, file) = PICTURES
        .iter()
        .find(|(side, _)| *side >= size)
        .or(PICTURES.last())
        .expect("there are pictures");
    let mut picture = image::load_from_memory_with_format(file, image::ImageFormat::Png)
        .expect("the pictures of the icon are part of the program")
        .into_rgba8();
    if picture.width() != size {
        // With the colours weighted by how solid they are, so that what
        // is behind transparent dots does not shine through at the edges.
        let weigh = |picture: &mut image::RgbaImage, weighted: bool| {
            for pixel in picture.pixels_mut() {
                let alpha = pixel[3] as u32;
                for value in &mut pixel.0[..3] {
                    *value = match (weighted, alpha) {
                        (true, _) => (*value as u32 * alpha / 255) as u8,
                        (false, 0) => 0,
                        (false, _) => (*value as u32 * 255 / alpha).min(255) as u8,
                    };
                }
            }
        };
        weigh(&mut picture, true);
        picture = image::imageops::resize(
            &picture,
            size,
            size,
            image::imageops::FilterType::CatmullRom,
        );
        weigh(&mut picture, false);
    }
    egui::IconData {
        rgba: picture.into_raw(),
        width: size,
        height: size,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pictures_of_the_icon_are_of_the_sizes_they_are_kept_under() {
        for (size, _) in PICTURES {
            let icon = app_icon(*size);
            assert_eq!((icon.width, icon.height), (*size, *size));
            assert_eq!(icon.rgba.len(), (size * size * 4) as usize);
            assert_eq!(icon.rgba[3], 0, "the corner of {size} is transparent");
            let centre = ((size / 2 * size + size / 2) * 4) as usize;
            assert_eq!(icon.rgba[centre + 3], 255, "the middle of {size} is solid");
        }
        assert!(PICTURES.iter().any(|(size, _)| *size == WINDOW_ICON));
        assert!(PICTURES.is_sorted_by_key(|(size, _)| *size));
    }

    #[test]
    fn an_icon_of_a_size_in_between_is_a_larger_one_made_smaller() {
        for size in [64, 40, 1024] {
            let icon = app_icon(size);
            assert_eq!(icon.rgba.len(), (size * size * 4) as usize);
            assert_eq!(icon.rgba[3], 0, "the corner of {size} is transparent");
            let centre = ((size / 2 * size + size / 2) * 4) as usize;
            assert_eq!(icon.rgba[centre + 3], 255, "the middle of {size} is solid");
            // Not a dark rim where the tile ends: coming from above, the
            // first solid dot is of the tile's blue.
            let first = (0..size)
                .map(|y| &icon.rgba[((y * size + size / 2) * 4) as usize..][..4])
                .find(|pixel| pixel[3] > 200)
                .expect("a solid dot");
            assert!(
                first[2] > 200 && first[2] > first[0],
                "{first:?} in the icon of {size}"
            );
        }
    }
}
