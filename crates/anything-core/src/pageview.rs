//! Pages as they look: a page of a PDF, or a picture, drawn for the
//! preview, and the places on it where something searched for is written.
//!
//! Drawing happens in a worker process like everything else that reads
//! arbitrary documents (see [`crate::worker`]); [`PageViewer`] is the way
//! in. Where the words are comes from two sources: a page that was typed
//! knows its words and their places itself ([`PageView::words`]); a page
//! that is a picture of text had them recognised (see [`crate::ocr`] and
//! [`crate::engine::Engine::recognized_page`]). [`locate`] finds what a
//! search matched among either.

use std::path::{Path, PathBuf};
use std::time::Duration;

use image::imageops::FilterType;
use pdf_oxide::geometry::Rect;
use pdf_oxide::rendering::{render_page, RenderOptions};

use crate::extract::{panic_message, ExtractError};
use crate::ocr::picture::{self, OpenPdf};
use crate::ocr::{PageText, Word, UNITS};
use crate::worker::WorkerClient;

/// No page is drawn larger than this, whatever is asked for.
pub const MAX_SIDE: u32 = 4096;
const MAX_PIXELS: u64 = 12_000_000;
/// Bounds of the resolution pages are drawn at.
const MIN_DPI: f32 = 18.0;
const MAX_DPI: f32 = 600.0;
/// Letters further apart than this part of their height are two words,
/// space between them or not.
const WORD_GAP: f32 = 0.2;
/// More words than this on one page are not worth their places.
const MAX_WORDS: usize = 50_000;
/// More places than this are not shown on one page.
const MAX_SPOTS: usize = 2_000;
/// Time allowed for drawing one page.
const DRAW_TIMEOUT: Duration = Duration::from_secs(30);

/// A page, drawn.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageView {
    /// How many pages the document has.
    pub pages: u32,
    pub width: u32,
    pub height: u32,
    /// Red, green and blue of each pixel, rows from the top.
    pub rgb: Vec<u8>,
    /// The words written on the page and where they are. Not those in a
    /// picture of text: only a recogniser can tell them.
    pub words: PageText,
}

impl PageView {
    /// For the worker's answer.
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut words = String::new();
        self.words.encode(&mut words);
        let mut out = Vec::with_capacity(16 + words.len() + self.rgb.len());
        for number in [self.pages, self.width, self.height, words.len() as u32] {
            out.extend_from_slice(&number.to_le_bytes());
        }
        out.extend_from_slice(words.as_bytes());
        out.extend_from_slice(&self.rgb);
        out
    }

    pub(crate) fn decode(body: &[u8]) -> Option<PageView> {
        let number = |at: usize| -> Option<u32> {
            Some(u32::from_le_bytes(body.get(at..at + 4)?.try_into().ok()?))
        };
        let (pages, width, height, words_len) = (number(0)?, number(4)?, number(8)?, number(12)?);
        let words_end = 16usize.checked_add(words_len as usize)?;
        let words = std::str::from_utf8(body.get(16..words_end)?).ok()?;
        let rgb = body.get(words_end..)?;
        if rgb.len() as u64 != width as u64 * height as u64 * 3 {
            return None;
        }
        Some(PageView {
            pages,
            width,
            height,
            rgb: rgb.to_vec(),
            words: PageText::decode(words)?,
        })
    }
}

/// Draw page `page` (counted from 0) of a PDF or of a picture file, no
/// wider and no higher than `fit` and no larger than it is.
///
/// In this process: for the worker, and for where there is none.
pub fn draw(path: &Path, page: u32, fit: (u32, u32)) -> Result<PageView, ExtractError> {
    let fit = (fit.0.clamp(16, MAX_SIDE), fit.1.clamp(16, MAX_SIDE));
    if picture::is_pdf(path)? {
        return picture::with_pdf(path, |open| {
            if page >= open.pages {
                return Err(no_such_page(page));
            }
            draw_pdf_page(open, page, fit)
        });
    }
    picture::forget_pdf();
    let ext =
        crate::filetypes::extension_of(path.file_name().and_then(|n| n.to_str()).unwrap_or(""))
            .unwrap_or("")
            .to_ascii_lowercase();
    if let Some(previewer) = crate::preview_data::previewer_for_ext(&ext) {
        if let Some(result) = previewer.cover(path) {
            let Some((bytes, _name)) = result.map_err(ExtractError::Parse)? else {
                return Err(ExtractError::Parse("no preview image found".into()));
            };
            return draw_embedded_image(bytes, fit);
        }
    }
    draw_picture(path, page, fit)
}

fn draw_embedded_image(bytes: Vec<u8>, fit: (u32, u32)) -> Result<PageView, ExtractError> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes));
    reader = reader.with_guessed_format().map_err(ExtractError::Io)?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_PIXELS * 4);
    reader.limits(limits);
    let image = reader.decode().map_err(image_error)?;
    let image = if image.color().has_alpha() {
        let mut rgba = image.into_rgba8();
        for p in rgba.pixels_mut() {
            let alpha = p.0[3] as u32;
            for c in &mut p.0[..3] {
                *c = ((*c as u32 * alpha + 255 * (255 - alpha)) / 255) as u8;
            }
        }
        image::DynamicImage::ImageRgba8(rgba).into_rgb8()
    } else {
        image.into_rgb8()
    };
    let (width, height) = image.dimensions();
    let scale = (fit.0 as f64 / width as f64)
        .min(fit.1 as f64 / height as f64)
        .min((MAX_PIXELS as f64 / (width as f64 * height as f64)).sqrt())
        .min(1.0);
    let image = if scale < 1.0 {
        image::imageops::resize(
            &image,
            ((width as f64 * scale).round() as u32).max(1),
            ((height as f64 * scale).round() as u32).max(1),
            FilterType::Triangle,
        )
    } else {
        image
    };
    Ok(PageView {
        pages: 1,
        width: image.width(),
        height: image.height(),
        rgb: image.into_raw(),
        words: PageText::default(),
    })
}

fn image_error(e: image::ImageError) -> ExtractError {
    match e {
        image::ImageError::IoError(e) => ExtractError::Io(e),
        other => ExtractError::Parse(other.to_string()),
    }
}

/// [`draw`], with a panic of a decoder or the renderer turned into an error.
pub(crate) fn draw_guarded(
    path: &Path,
    page: u32,
    fit: (u32, u32),
) -> Result<PageView, ExtractError> {
    let result = std::panic::catch_unwind(|| draw(path, page, fit));
    result.unwrap_or_else(|payload| {
        // Whatever was open may be in no state to be used again.
        picture::forget_pdf();
        Err(ExtractError::Panic(panic_message(payload)))
    })
}

fn no_such_page(page: u32) -> ExtractError {
    ExtractError::Parse(format!("there is no page {}", page + 1))
}

// ---------------------------------------------------------------------------
// PDF pages
// ---------------------------------------------------------------------------

/// How a page's own coordinates (points, upwards from the bottom left) lie
/// on the page as it is drawn.
#[derive(Clone, Copy, Debug)]
struct Frame {
    /// The part of the sheet that is shown.
    shown: Rect,
    /// Quarter turns clockwise the page is shown with: 0, 90, 180 or 270.
    rotation: i32,
}

impl Frame {
    /// As the renderer has it: the crop box where it lies on the sheet,
    /// otherwise the sheet.
    fn new(sheet: Rect, crop: Option<Rect>, rotation: i32) -> Frame {
        let mut shown = sheet;
        if let Some(crop) = crop {
            let left = crop.x.max(sheet.x);
            let bottom = crop.y.max(sheet.y);
            let right = (crop.x + crop.width).min(sheet.x + sheet.width);
            let top = (crop.y + crop.height).min(sheet.y + sheet.height);
            if right > left && top > bottom {
                shown = Rect {
                    x: left,
                    y: bottom,
                    width: right - left,
                    height: top - bottom,
                };
            }
        }
        Frame {
            shown,
            rotation: rotation.rem_euclid(360),
        }
    }

    /// Width and height of the page as drawn, in points.
    fn extent(&self) -> (f32, f32) {
        if self.rotation == 90 || self.rotation == 270 {
            (self.shown.height, self.shown.width)
        } else {
            (self.shown.width, self.shown.height)
        }
    }

    /// Where a box of the page's own coordinates is on the drawn page:
    /// left, top, width and height in [`UNITS`]. `None` for a box that is
    /// not on the page.
    fn place(&self, r: &Rect) -> Option<[u16; 4]> {
        let across = |x: f32| (x - self.shown.x) / self.shown.width;
        let up = |y: f32| (y - self.shown.y) / self.shown.height;
        let (u0, u1) = ordered(across(r.x), across(r.x + r.width));
        let (v0, v1) = ordered(up(r.y), up(r.y + r.height));
        // The turns are those of the renderer's page transform.
        let (left, top, right, bottom) = match self.rotation {
            90 => (v0, u0, v1, u1),
            180 => (1.0 - u1, v0, 1.0 - u0, v1),
            270 => (1.0 - v1, 1.0 - u1, 1.0 - v0, 1.0 - u0),
            _ => (u0, 1.0 - v1, u1, 1.0 - v0),
        };
        if ![left, top, right, bottom].iter().all(|v| v.is_finite()) {
            return None;
        }
        let (left, right) = (left.clamp(0.0, 1.0), right.clamp(0.0, 1.0));
        let (top, bottom) = (top.clamp(0.0, 1.0), bottom.clamp(0.0, 1.0));
        if right <= left || bottom <= top {
            return None;
        }
        let units = |v: f32| (v * UNITS as f32).round() as u16;
        Some([
            units(left),
            units(top),
            units(right - left).max(1),
            units(bottom - top).max(1),
        ])
    }
}

fn ordered(a: f32, b: f32) -> (f32, f32) {
    if a <= b {
        (a, b)
    } else {
        (b, a)
    }
}

fn parse_error(e: pdf_oxide::Error) -> ExtractError {
    ExtractError::Parse(e.to_string())
}

fn draw_pdf_page(open: &OpenPdf, page: u32, fit: (u32, u32)) -> Result<PageView, ExtractError> {
    let document = &open.document;
    let index = page as usize;
    let info = document.get_page_info(index).map_err(parse_error)?;
    let frame = Frame::new(info.media_box, info.crop_box, info.rotation);
    let (page_width, page_height) = frame.extent();
    if !(page_width > 0.0 && page_height > 0.0) {
        return Err(ExtractError::Parse(format!(
            "page {} has no size",
            page + 1
        )));
    }
    // The renderer counts in whole dots per inch and rounds the size up.
    let scale = (fit.0 as f32 / page_width).min(fit.1 as f32 / page_height);
    let dpi = (scale * 72.0).floor().clamp(MIN_DPI, MAX_DPI);
    let mut options = RenderOptions::with_dpi(dpi as u32).as_raw();
    options.max_output_pixels = MAX_PIXELS;
    let drawn = render_page(document, index, &options)
        .map_err(|e| ExtractError::Parse(format!("cannot draw page {}: {e}", page + 1)))?;
    let pixels = drawn.width as usize * drawn.height as usize;
    if drawn.data.len() < pixels * 4 || pixels == 0 {
        return Err(ExtractError::Parse(format!(
            "page {} was not drawn completely",
            page + 1
        )));
    }
    // Colour with the transparency already applied, on white paper.
    let mut rgb = Vec::with_capacity(pixels * 3);
    for p in drawn.data[..pixels * 4].chunks_exact(4) {
        let rest = 255 - p[3];
        rgb.extend_from_slice(&[
            p[0].saturating_add(rest),
            p[1].saturating_add(rest),
            p[2].saturating_add(rest),
        ]);
    }
    Ok(PageView {
        pages: open.pages,
        width: drawn.width,
        height: drawn.height,
        rgb,
        // A page whose words cannot be told is still worth looking at.
        words: typed_words(open, index, &frame).unwrap_or_default(),
    })
}

/// A letter's place, as far as dividing words and lines goes.
#[derive(Clone, Copy, Debug)]
struct Letter {
    /// Where it begins and ends along its line,
    along: (f32, f32),
    /// and across it.
    across: (f32, f32),
    /// Written up or down the sheet.
    sideways: bool,
}

impl Letter {
    fn at(bbox: &Rect, rotation_degrees: f32) -> Option<Letter> {
        let edges = [bbox.x, bbox.y, bbox.x + bbox.width, bbox.y + bbox.height];
        if !(edges.iter().all(|v| v.is_finite()) && rotation_degrees.is_finite()) {
            return None;
        }
        let sideways = (45.0..135.0).contains(&rotation_degrees.rem_euclid(180.0));
        let (x, y) = (ordered(edges[0], edges[2]), ordered(edges[1], edges[3]));
        let (along, across) = if sideways { (y, x) } else { (x, y) };
        Some(Letter {
            along,
            across,
            sideways,
        })
    }

    /// How high the line is that it stands on.
    fn size(&self) -> f32 {
        self.across.1 - self.across.0
    }

    /// On the same line as `other`.
    fn beside(&self, other: &Letter) -> bool {
        let shared = self.across.1.min(other.across.1) - self.across.0.max(other.across.0);
        self.sideways == other.sideways && shared >= 0.5 * self.size().min(other.size())
    }

    /// Next to `other` without a space between them.
    fn joined(&self, other: &Letter) -> bool {
        let gap = (self.along.0 - other.along.1).max(other.along.0 - self.along.1);
        gap <= WORD_GAP * self.size().max(other.size())
    }
}

/// A word while its letters come in.
struct Growing {
    text: String,
    /// Left, bottom, right and top on the sheet.
    edges: [f32; 4],
}

impl Growing {
    fn finish(self, frame: &Frame, line: &mut Vec<Word>) {
        let [left, bottom, right, top] = self.edges;
        let place = frame.place(&Rect {
            x: left,
            y: bottom,
            width: right - left,
            height: top - bottom,
        });
        // Not on the part of the sheet that is shown: not there.
        if let Some(rect) = place {
            line.push(Word {
                text: self.text,
                rect,
            });
        }
    }
}

/// The words the page has as text, line by line, and where they are.
///
/// Put together from the single letters, in the order and at the places
/// the page itself gives them: what the library makes of them as words and
/// lines is turned for reading on some pages and not on others.
fn typed_words(open: &OpenPdf, page: usize, frame: &Frame) -> Option<PageText> {
    let letters = open.document.extract_chars(page).ok()?;
    let mut text = PageText::default();
    let mut line: Vec<Word> = Vec::new();
    let mut word: Option<Growing> = None;
    let mut previous: Option<Letter> = None;
    let mut count = 0;
    for letter in &letters {
        if letter.char.is_whitespace() {
            if let Some(word) = word.take() {
                word.finish(frame, &mut line);
            }
            continue;
        }
        if letter.char.is_control() {
            continue;
        }
        let Some(place) = Letter::at(&letter.bbox, letter.rotation_degrees) else {
            continue;
        };
        let same_line = previous.is_none_or(|previous| place.beside(&previous));
        let same_word = same_line && previous.is_some_and(|previous| place.joined(&previous));
        if !same_word {
            if let Some(word) = word.take() {
                word.finish(frame, &mut line);
            }
        }
        if !same_line && !line.is_empty() {
            count += line.len();
            text.lines.push(std::mem::take(&mut line));
            if count >= MAX_WORDS {
                return Some(text);
            }
        }
        let bbox = &letter.bbox;
        let (x, y) = (
            ordered(bbox.x, bbox.x + bbox.width),
            ordered(bbox.y, bbox.y + bbox.height),
        );
        match &mut word {
            Some(word) => {
                word.text.push(letter.char);
                word.edges = [
                    word.edges[0].min(x.0),
                    word.edges[1].min(y.0),
                    word.edges[2].max(x.1),
                    word.edges[3].max(y.1),
                ];
            }
            None => {
                word = Some(Growing {
                    text: letter.char.to_string(),
                    edges: [x.0, y.0, x.1, y.1],
                })
            }
        }
        previous = Some(place);
    }
    if let Some(word) = word.take() {
        word.finish(frame, &mut line);
    }
    if !line.is_empty() {
        text.lines.push(line);
    }
    Some(text)
}

/// The part of `rect` that `length` of `total` letters take, `first`
/// letters in. Letters are taken to be equally wide.
fn share(rect: [u16; 4], first: usize, length: usize, total: usize) -> [u16; 4] {
    if total == 0 || (first == 0 && length >= total) {
        return rect;
    }
    let [left, top, width, height] = rect;
    let start = (width as usize * first / total) as u16;
    let end = (width as usize * (first + length).min(total)).div_ceil(total) as u16;
    [left + start, top, (end - start).max(1), height]
}

// ---------------------------------------------------------------------------
// Pictures
// ---------------------------------------------------------------------------

fn draw_picture(path: &Path, page: u32, fit: (u32, u32)) -> Result<PageView, ExtractError> {
    let (pages, image) = picture::decode_image(path, page, (1, 1))?;
    let image = image.ok_or_else(|| ExtractError::Parse("the picture is empty".into()))?;
    // See-through parts on white paper, as they are read.
    let image = if image.color().has_alpha() {
        let mut rgba = image.into_rgba8();
        for p in rgba.pixels_mut() {
            let alpha = p.0[3] as u32;
            for c in &mut p.0[..3] {
                *c = ((*c as u32 * alpha + 255 * (255 - alpha)) / 255) as u8;
            }
        }
        image::DynamicImage::ImageRgba8(rgba).into_rgb8()
    } else {
        image.into_rgb8()
    };
    let (width, height) = image.dimensions();
    let scale = (fit.0 as f64 / width as f64)
        .min(fit.1 as f64 / height as f64)
        .min((MAX_PIXELS as f64 / (width as f64 * height as f64)).sqrt())
        .min(1.0);
    let image = if scale < 1.0 {
        image::imageops::resize(
            &image,
            ((width as f64 * scale).round() as u32).max(1),
            ((height as f64 * scale).round() as u32).max(1),
            FilterType::Triangle,
        )
    } else {
        image
    };
    Ok(PageView {
        pages,
        width: image.width(),
        height: image.height(),
        rgb: image.into_raw(),
        words: PageText::default(),
    })
}

// ---------------------------------------------------------------------------
// The way in
// ---------------------------------------------------------------------------

/// Draws pages for the preview: in a worker process of its own where there
/// is one, so that a page that cannot be drawn takes nothing else with it
/// and one that takes forever is given up.
pub struct PageViewer {
    client: Option<WorkerClient>,
}

impl PageViewer {
    /// `worker_exe` is the program to start as the worker (see
    /// [`crate::worker::run_if_worker`]); without one, pages are drawn in
    /// this process.
    pub fn new(worker_exe: Option<PathBuf>) -> PageViewer {
        PageViewer {
            client: worker_exe.map(WorkerClient::new),
        }
    }

    /// Page `page` (counted from 0) of the file, no wider and no higher
    /// than `fit`.
    pub fn view(
        &mut self,
        path: &Path,
        page: u32,
        fit: (u32, u32),
    ) -> Result<PageView, ExtractError> {
        // Drawing a file that is kept online would bring it to the
        // computer, to stay.
        if crate::cloud::stays_when_read(path) {
            return Err(std::io::Error::other("the contents are not on this computer").into());
        }
        match &mut self.client {
            Some(client) => client.view(path, page, fit, DRAW_TIMEOUT),
            None => draw_guarded(path, page, fit),
        }
    }
}

// ---------------------------------------------------------------------------
// Finding what was searched for
// ---------------------------------------------------------------------------

/// Something to find on a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Needle<'a> {
    pub text: &'a str,
    /// It is the beginning of a word (and not, say, the middle of one).
    pub starts_word: bool,
    /// It is the end of a word.
    pub ends_word: bool,
}

impl<'a> Needle<'a> {
    /// What a search matched at `range` of `text`: with the letters, whether
    /// a word begins and ends there.
    pub fn at(text: &'a str, range: std::ops::Range<usize>) -> Needle<'a> {
        let letter = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
        Needle {
            text: &text[range.clone()],
            starts_word: !letter(text[..range.start].chars().next_back()),
            ends_word: !letter(text[range.end..].chars().next()),
        }
    }

    /// The letters wherever they are written.
    pub fn anywhere(text: &'a str) -> Needle<'a> {
        Needle {
            text,
            starts_word: false,
            ends_word: false,
        }
    }
}

/// A place on a page where something searched for is written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spot {
    /// Which of the needles is written here.
    pub needle: usize,
    /// One box for each line it runs over: left, top, width and height in
    /// [`UNITS`] of the page's width and height.
    pub boxes: Vec<[u16; 4]>,
}

/// One letter of a page, as it is compared.
struct Glyph {
    letter: char,
    line: u32,
    word: u32,
    /// Which letter of its word it is.
    index: u32,
    /// A hyphen at the end of a line: the word may go on in the next.
    breaks_word: bool,
}

impl Glyph {
    fn same_word(&self, other: &Glyph) -> bool {
        self.line == other.line && self.word == other.word
    }
}

fn is_hyphen(c: char) -> bool {
    matches!(c, '-' | '\u{ad}' | '\u{2010}' | '\u{2011}')
}

fn folded(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
}

fn glyphs(page: &PageText) -> Vec<Glyph> {
    let mut out = Vec::new();
    let last_line = page.lines.len().saturating_sub(1);
    for (l, line) in page.lines.iter().enumerate() {
        for (w, word) in line.iter().enumerate() {
            let letters = word.text.chars().count();
            for (i, c) in word.text.chars().enumerate() {
                let breaks_word =
                    l < last_line && w + 1 == line.len() && i + 1 == letters && is_hyphen(c);
                for letter in c.to_lowercase() {
                    out.push(Glyph {
                        letter,
                        line: l as u32,
                        word: w as u32,
                        index: i as u32,
                        breaks_word,
                    });
                }
            }
        }
    }
    out
}

/// The glyph after the last one of `letters` written from `start` on.
fn written_at(glyphs: &[Glyph], start: usize, letters: &[char]) -> Option<usize> {
    let mut at = start;
    for (n, &letter) in letters.iter().enumerate() {
        loop {
            let glyph = glyphs.get(at)?;
            at += 1;
            if glyph.letter == letter {
                break;
            }
            // Only inside a word, and only the hyphen that divides it.
            if !(glyph.breaks_word && n > 0) {
                return None;
            }
        }
    }
    Some(at)
}

/// Whether a word begins with glyph `at`.
fn word_starts(glyphs: &[Glyph], at: usize) -> bool {
    let Some(before) = at.checked_sub(1).map(|i| &glyphs[i]) else {
        return true;
    };
    !before.same_word(&glyphs[at]) || !before.letter.is_alphanumeric()
}

/// Whether a word ends before glyph `at`.
fn word_ends(glyphs: &[Glyph], at: usize) -> bool {
    match (at.checked_sub(1).map(|i| &glyphs[i]), glyphs.get(at)) {
        (Some(last), Some(next)) => !last.same_word(next) || !next.letter.is_alphanumeric(),
        _ => true,
    }
}

/// The boxes of the glyphs `from..to`, one for each line.
fn boxes(page: &PageText, glyphs: &[Glyph], from: usize, to: usize) -> Vec<[u16; 4]> {
    let mut out: Vec<(u32, [u32; 4])> = Vec::new();
    let mut at = from;
    while at < to {
        let first = &glyphs[at];
        let mut end = at + 1;
        while end < to && glyphs[end].same_word(first) {
            end += 1;
        }
        let last = &glyphs[end - 1];
        let word = &page.lines[first.line as usize][first.word as usize];
        let [left, top, width, height] = share(
            word.rect,
            first.index as usize,
            (last.index - first.index + 1) as usize,
            word.text.chars().count(),
        );
        let edges = [
            left as u32,
            top as u32,
            left as u32 + width as u32,
            top as u32 + height as u32,
        ];
        match out.last_mut() {
            Some((line, all)) if *line == first.line => {
                *all = [
                    all[0].min(edges[0]),
                    all[1].min(edges[1]),
                    all[2].max(edges[2]),
                    all[3].max(edges[3]),
                ];
            }
            _ => out.push((first.line, edges)),
        }
        at = end;
    }
    out.into_iter()
        .map(|(_, [left, top, right, bottom])| {
            [
                left as u16,
                top as u16,
                (right - left) as u16,
                (bottom - top) as u16,
            ]
        })
        .collect()
}

/// Where on the page each of `needles` is written, in the order of the
/// page. Capital letters and spaces do not count (a document's text and the
/// words on its pages are not always divided alike), and neither does the
/// hyphen that divides a word at the end of a line.
pub fn locate(page: &PageText, needles: &[Needle]) -> Vec<Spot> {
    let glyphs = glyphs(page);
    let mut found: Vec<(usize, usize, usize)> = Vec::new();
    for (n, needle) in needles.iter().enumerate() {
        let letters: Vec<char> = folded(needle.text).collect();
        let Some(&first) = letters.first() else {
            continue;
        };
        let mut start = 0;
        while start < glyphs.len() && found.len() < MAX_SPOTS {
            let end = (glyphs[start].letter == first
                && (!needle.starts_word || word_starts(&glyphs, start)))
            .then(|| written_at(&glyphs, start, &letters))
            .flatten()
            .filter(|&end| !needle.ends_word || word_ends(&glyphs, end));
            match end {
                Some(end) => {
                    found.push((start, end, n));
                    start = end;
                }
                None => start += 1,
            }
        }
    }
    found.sort_unstable();
    let mut spots: Vec<Spot> = Vec::with_capacity(found.len());
    for (start, end, needle) in found {
        let boxes = boxes(page, &glyphs, start, end);
        // Bold made by printing a word twice is still one word.
        let twice = spots
            .iter()
            .rev()
            .take(8)
            .any(|spot| spot.needle == needle && same_place(&spot.boxes, &boxes));
        if !twice {
            spots.push(Spot { needle, boxes });
        }
    }
    spots
}

fn same_place(a: &[[u16; 4]], b: &[[u16; 4]]) -> bool {
    const NEAR: u16 = 40;
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(a, b)| a.iter().zip(b).all(|(a, b)| a.abs_diff(*b) <= NEAR))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, left: u16, top: u16, width: u16) -> Word {
        Word {
            text: text.to_string(),
            rect: [left, top, width, 200],
        }
    }

    fn page() -> PageText {
        PageText {
            lines: vec![
                vec![
                    word("The", 1000, 1000, 300),
                    word("Harbour", 1400, 1000, 700),
                    word("ledger", 2200, 1000, 600),
                ],
                vec![
                    word("of", 1000, 1300, 200),
                    word("the", 1300, 1300, 300),
                    word("extra-", 1700, 1300, 600),
                ],
                vec![
                    word("ordinary", 1000, 1600, 800),
                    word("well-known", 1900, 1600, 1000),
                    word("schooner.", 3000, 1600, 900),
                ],
            ],
        }
    }

    /// Where the letters are written, whatever is around them.
    fn find(page: &PageText, needles: &[&str]) -> Vec<Spot> {
        let needles: Vec<Needle> = needles.iter().map(|text| Needle::anywhere(text)).collect();
        locate(page, &needles)
    }

    /// Where they are written as a word of their own.
    fn find_words(page: &PageText, needle: &str) -> Vec<Spot> {
        locate(
            page,
            &[Needle {
                text: needle,
                starts_word: true,
                ends_word: true,
            }],
        )
    }

    #[test]
    fn words_are_found_where_they_are() {
        let spots = find(&page(), &["harbour"]);
        assert_eq!(
            spots,
            [Spot {
                needle: 0,
                boxes: vec![[1400, 1000, 700, 200]]
            }]
        );
        // Both of them, in the order of the page; capitals do not count.
        let spots = find(&page(), &["THE"]);
        assert_eq!(spots.len(), 2);
        assert_eq!(spots[0].boxes, [[1000, 1000, 300, 200]]);
        assert_eq!(spots[1].boxes, [[1300, 1300, 300, 200]]);
        assert!(find(&page(), &["pelican"]).is_empty());
        assert!(find(&page(), &[""]).is_empty());
        assert!(find(&PageText::default(), &["the"]).is_empty());
    }

    #[test]
    fn part_of_a_word_takes_its_share() {
        // "bou" of "Harbour": letters 3 to 5 of 7.
        let spots = find(&page(), &["bou"]);
        assert_eq!(spots.len(), 1);
        let [left, top, width, height] = spots[0].boxes[0];
        assert_eq!((top, height), (1000, 200));
        assert_eq!((left, width), (1700, 300));
        // The full stop is not part of the word searched for.
        let spots = find(&page(), &["schooner"]);
        let [left, _, width, _] = spots[0].boxes[0];
        assert_eq!((left, width), (3000, 800));
    }

    #[test]
    fn phrases_run_over_words_and_lines() {
        let spots = find(&page(), &["harbour ledger"]);
        assert_eq!(spots.len(), 1);
        assert_eq!(spots[0].boxes, [[1400, 1000, 1400, 200]]);
        // Over the end of a line: a box on each.
        let spots = find(&page(), &["ledger of the"]);
        assert_eq!(
            spots[0].boxes,
            [[2200, 1000, 600, 200], [1000, 1300, 600, 200]]
        );
        // However the text was divided into words.
        assert_eq!(find(&page(), &["har bour"]).len(), 1);
        assert_eq!(find(&page(), &["theharbour"]).len(), 1);
    }

    #[test]
    fn a_word_divided_at_the_end_of_a_line_is_one_word() {
        let spots = find(&page(), &["extraordinary"]);
        assert_eq!(spots.len(), 1);
        assert_eq!(
            spots[0].boxes,
            [[1700, 1300, 600, 200], [1000, 1600, 800, 200]]
        );
        assert_eq!(find_words(&page(), "extraordinary").len(), 1);
        // As it is written is found as well,
        assert_eq!(find(&page(), &["extra-ordinary"]).len(), 1);
        assert_eq!(find(&page(), &["extra-"]).len(), 1);
        // but a hyphen inside a line is part of the word,
        assert!(find(&page(), &["wellknown"]).is_empty());
        assert_eq!(find(&page(), &["well-known"]).len(), 1);
        // and no word starts with the hyphen before it.
        let spots = find(&page(), &["ordinary"]);
        assert_eq!(spots[0].boxes, [[1000, 1600, 800, 200]]);
    }

    #[test]
    fn words_begin_and_end_where_the_search_says() {
        let page = PageText {
            lines: vec![vec![
                word("The", 0, 0, 300),
                word("other", 400, 0, 500),
                word("weather", 1000, 0, 700),
                word("(the", 1800, 0, 400),
                word("theatre)", 2300, 0, 800),
            ]],
        };
        // The letters are in all five,
        assert_eq!(find(&page, &["the"]).len(), 5);
        // the word in two: brackets are not letters.
        let words = find_words(&page, "the");
        assert_eq!(words.len(), 2);
        assert_eq!(words[0].boxes, [[0, 0, 300, 200]]);
        assert_eq!(words[1].boxes, [[1900, 0, 300, 200]]);
        // What only begins like a word (as a search for the* finds it):
        let begins = locate(
            &page,
            &[Needle {
                text: "the",
                starts_word: true,
                ends_word: false,
            }],
        );
        assert_eq!(begins.len(), 3);
        assert_eq!(begins[2].boxes, [[2300, 0, 300, 200]]);
        // What only ends like one:
        let ends = locate(
            &page,
            &[Needle {
                text: "ther",
                starts_word: false,
                ends_word: true,
            }],
        );
        assert_eq!(ends.len(), 2);

        // From a search's match in a text.
        let text = "see the weather";
        assert_eq!(
            Needle::at(text, 4..7),
            Needle {
                text: "the",
                starts_word: true,
                ends_word: true
            }
        );
        let inside = Needle::at(text, 11..14);
        assert_eq!(
            (inside.text, inside.starts_word, inside.ends_word),
            ("the", false, false)
        );
        let whole = Needle::at(text, 0..text.len());
        assert!(whole.starts_word && whole.ends_word);
    }

    #[test]
    fn a_word_printed_twice_is_found_once() {
        let page = PageText {
            lines: vec![
                vec![word("Bold", 1000, 1000, 400)],
                vec![word("Bold", 1004, 1002, 400)],
                vec![word("bold", 1000, 3000, 400)],
            ],
        };
        let spots = find(&page, &["bold"]);
        assert_eq!(spots.len(), 2);
        assert_eq!(spots[1].boxes, [[1000, 3000, 400, 200]]);
    }

    #[test]
    fn several_needles_keep_their_numbers() {
        let spots = find(&page(), &["ledger", "the", "nothing"]);
        let needles: Vec<usize> = spots.iter().map(|spot| spot.needle).collect();
        assert_eq!(needles, [1, 0, 1]);
    }

    #[test]
    fn boxes_follow_the_turn_of_the_page() {
        let sheet = Rect {
            x: 0.0,
            y: 0.0,
            width: 600.0,
            height: 800.0,
        };
        // A word near the top left of the sheet as it was typed.
        let word = Rect {
            x: 60.0,
            y: 700.0,
            width: 120.0,
            height: 20.0,
        };
        let place = |rotation| Frame::new(sheet, None, rotation).place(&word).unwrap();
        assert_eq!(place(0), [1000, 1000, 2000, 250]);
        // Turned a quarter clockwise it stands at the top right, upright.
        assert_eq!(place(90), [8750, 1000, 250, 2000]);
        assert_eq!(place(180), [7000, 8750, 2000, 250]);
        assert_eq!(place(270), [1000, 7000, 250, 2000]);
        assert_eq!(place(-90), place(270));

        // Only what the crop box leaves is drawn.
        let crop = Rect {
            x: 0.0,
            y: 400.0,
            width: 300.0,
            height: 400.0,
        };
        let cropped = Frame::new(sheet, Some(crop), 0);
        assert_eq!(cropped.extent(), (300.0, 400.0));
        assert_eq!(cropped.place(&word).unwrap(), [2000, 2000, 4000, 500]);
        // What lies outside is nowhere.
        let outside = Rect {
            x: 400.0,
            y: 100.0,
            width: 50.0,
            height: 20.0,
        };
        assert_eq!(cropped.place(&outside), None);
        assert_eq!(Frame::new(sheet, None, 90).extent(), (800.0, 600.0));
    }

    #[test]
    fn letters_know_their_neighbours() {
        let letter = |x: f32, y: f32, rotation: f32| {
            let (width, height) = if rotation == 0.0 {
                (6.0, 12.0)
            } else {
                (12.0, 6.0)
            };
            Letter::at(
                &Rect {
                    x,
                    y,
                    width,
                    height,
                },
                rotation,
            )
            .unwrap()
        };
        let first = letter(100.0, 500.0, 0.0);
        // The next letter of the word, a little kerned.
        let next = letter(106.5, 500.0, 0.0);
        assert!(next.beside(&first) && next.joined(&first));
        // After a space.
        let after_space = letter(110.0, 500.0, 0.0);
        assert!(after_space.beside(&first) && !after_space.joined(&first));
        // Raised a little, as a footnote mark is: the same line still.
        let raised = letter(106.0, 504.0, 0.0);
        assert!(raised.beside(&first));
        // The line below.
        let below = letter(100.0, 486.0, 0.0);
        assert!(!below.beside(&first));
        // Written right to left, the letter before is as near.
        let before = letter(93.5, 500.0, 0.0);
        assert!(before.joined(&first));
        // Up the side of the sheet: its line runs the other way.
        let up = letter(100.0, 500.0, 90.0);
        let up_next = letter(100.0, 506.5, 90.0);
        assert!(!up.beside(&first));
        assert!(up_next.beside(&up) && up_next.joined(&up));
        assert!(Letter::at(
            &Rect {
                x: f32::NAN,
                y: 0.0,
                width: 1.0,
                height: 1.0
            },
            0.0
        )
        .is_none());
    }

    #[test]
    fn a_drawn_page_survives_the_way_to_the_parent() {
        let view = PageView {
            pages: 7,
            width: 2,
            height: 1,
            rgb: vec![1, 2, 3, 4, 5, 6],
            words: page(),
        };
        assert_eq!(PageView::decode(&view.encode()), Some(view.clone()));
        let mut cut = view.encode();
        cut.pop();
        assert_eq!(PageView::decode(&cut), None);
        assert_eq!(PageView::decode(&[]), None);
    }
}
