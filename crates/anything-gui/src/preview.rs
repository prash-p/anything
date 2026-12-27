//! The preview pane: details of the selected file and what is in it.
//!
//! A PDF or a picture is shown as it looks, a page at a time, with every
//! match of the query marked where it is written. Everything else, and
//! those too on request, is shown as the text that was indexed, with the
//! matches highlighted.

use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anything_core::content::ContentPlan;
use anything_core::engine::Engine;
use anything_core::filetypes::{self, Category, ContentKind};
use anything_core::ocr::{PageText, UNITS};
use anything_core::pageview::{self, Needle, PageViewer, Spot};
use anything_core::query::SearchOptions;
use anything_core::search::Preview;
use anything_core::table::ContentState;
use eframe::egui::{
    self, text::CCursor, text::LayoutJob, Align, Color32, FontId, Rect, RichText, ScrollArea,
    Sense, Stroke, StrokeKind, TextFormat, TextureHandle, TextureOptions, Ui,
};

use crate::icons::{self, Symbol};
use crate::platform;
use crate::results::{ResultSet, RowInfo};
use crate::theme::Palette;
use crate::workers::Latest;

/// Upper bound of text loaded for one preview.
const MAX_TEXT_BYTES: usize = 8 << 20;
/// Upper bound of matches located in one document.
const MAX_MATCHES: usize = 10_000;
/// Text shown at once; longer documents are shown in parts.
const PART_BYTES: usize = 96 << 10;
/// Larger files are not drawn as pages.
const MAX_PAGED_BYTES: u64 = 1 << 30;
/// Different things found on one page that are looked for on its picture.
const MAX_NEEDLES: usize = 64;
/// A page is drawn anew for a pane this much wider or narrower,
const REDRAW_AT: f32 = 0.12;
/// once the pane has kept its width for this long.
const SETTLE: Duration = Duration::from_millis(220);
const MAX_ZOOM: f32 = 6.0;
const ZOOM_STEP: f32 = 1.25;
/// Marks on a page: see-through, so that what is written stays readable,
/// dark on light or light on dark.
const MARK: Color32 = Color32::from_rgba_premultiplied(97, 86, 0, 97);
const CURRENT_MARK: Color32 = Color32::from_rgba_premultiplied(82, 48, 0, 82);
const CURRENT_EDGE: Color32 = Color32::from_rgb(232, 98, 0);
const KEPT_ONLINE: &str = "This file is kept online, and its contents have not been read. \
                           Anything can read such files without keeping them on this \
                           computer: see Settings, Indexing.";
const WAITING_FOR_RECOGNITION: &str =
    "A scan: its text has not been read yet. Text recognition works through \
     scanned documents and pictures in the background, the newest first.";

/// What the preview shows: a file as matched by a particular query.
#[derive(Clone, PartialEq)]
struct Key {
    id: u64,
    mtime: i64,
    size: u64,
    /// What is known of its contents: a file that has been read since is
    /// shown anew.
    content: ContentState,
    query: String,
    /// The filter that narrowed the search down: its words are marked too.
    filter: String,
    options: SearchOptions,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TextSource {
    Indexed,
    Extra(String),
}

struct Job {
    key: Key,
    plan: Arc<ContentPlan>,
    path: PathBuf,
    source: TextSource,
}

struct Done {
    key: Key,
    preview: Option<Preview>,
    note: Option<&'static str>,
}

struct Loaded {
    preview: Preview,
    /// Byte ranges of the parts the text is shown in, in order.
    parts: Vec<(usize, usize)>,
}

enum Body {
    /// Nothing to show but a remark.
    Note(&'static str),
    Loading,
    Text(Box<Loaded>),
}

/// A page to draw.
struct PageJob {
    key: Key,
    path: PathBuf,
    /// Counted from 0.
    page: u32,
    /// In pixels.
    width: u32,
    max_side: u32,
}

struct PageDone {
    key: Key,
    page: u32,
    width: u32,
    drawn: Result<Drawn, String>,
}

struct Drawn {
    texture: TextureHandle,
    size: [usize; 2],
    /// Pages in the document.
    pages: u32,
    /// The words on the page, typed or recognised, and where they are.
    words: PageText,
}

/// The page on screen.
struct Shown {
    page: u32,
    /// The width it was asked for at (it may have come out smaller).
    width: u32,
    drawn: Drawn,
    /// Where the matches are; `None` until the text is there to tell.
    marks: Option<Marks>,
}

/// Where the matches of the query are on a page.
struct Marks {
    spots: Vec<Spot>,
    /// For every match of the text that is on the page, in the order of
    /// the text: its number among all matches, and which needle it is.
    matches: Vec<(usize, usize)>,
}

/// The selected file as pages: a PDF, or a picture.
struct Paged {
    path: PathBuf,
    picture: bool,
    /// The page to show, counted from 0.
    page: u32,
    /// Pages in the document, once one has been drawn.
    count: Option<u32>,
    shown: Option<Shown>,
    /// What the drawing thread was last asked for: page and width.
    asked: Option<(u32, u32)>,
    /// The width the pane wants, and since when.
    wanted: (u32, Instant),
    /// The page that could not be drawn, and why.
    failed: Option<(u32, String)>,
    zoom: f32,
    scroll_to_spot: bool,
}

impl Paged {
    fn new(path: PathBuf, picture: bool) -> Paged {
        Paged {
            path,
            picture,
            page: 0,
            count: None,
            shown: None,
            asked: None,
            wanted: (0, Instant::now()),
            failed: None,
            zoom: 1.0,
            scroll_to_spot: false,
        }
    }

    fn go_to(&mut self, page: u32) {
        let last = self.count.map_or(u32::MAX, |count| count.saturating_sub(1));
        self.page = page.min(last);
    }
}

/// What the user asked for in the pane.
pub enum PreviewAction {
    Open,
    Reveal,
    CopyPath,
}

pub struct PreviewPane {
    worker: Latest<Job>,
    done: mpsc::Receiver<Done>,
    painter: Latest<PageJob>,
    painted: mpsc::Receiver<PageDone>,
    key: Option<Key>,
    row: Option<Arc<RowInfo>>,
    body: Body,
    /// Which part of a long text is shown.
    part: usize,
    current_match: usize,
    scroll_to_match: bool,
    paged: Option<Paged>,
    /// Show PDFs and pictures as pages (and not as their text).
    pub as_pages: bool,
}

impl PreviewPane {
    pub fn new(engine: Arc<Engine>, ctx: &egui::Context) -> PreviewPane {
        let (tx, done) = mpsc::channel();
        let worker = {
            let (engine, ctx) = (engine.clone(), ctx.clone());
            Latest::spawn("preview", move |job: Job| {
                let (preview, note) = match &job.source {
                    TextSource::Indexed => (
                        engine.preview(&job.plan, job.key.id, MAX_TEXT_BYTES, MAX_MATCHES),
                        None,
                    ),
                    TextSource::Extra(ext) => {
                        let result = anything_core::preview_data::previewer_for_ext(ext)
                            .and_then(|p| p.text(&job.path));
                        match result {
                            Some(Ok(text)) => (
                                Some(Preview {
                                    text,
                                    highlights: Vec::new(),
                                    truncated: false,
                                    page_starts: Vec::new(),
                                }),
                                None,
                            ),
                            Some(Err(_)) => (None, Some("Could not read preview data.")),
                            None => (None, Some("No preview available for this file type.")),
                        }
                    }
                };
                let _ = tx.send(Done {
                    key: job.key,
                    preview,
                    note,
                });
                ctx.request_repaint();
            })
        };
        let (tx, painted) = mpsc::channel();
        let painter = {
            let ctx = ctx.clone();
            let mut viewer = PageViewer::new(std::env::current_exe().ok());
            Latest::spawn("preview-page", move |job: PageJob| {
                let drawn = draw_page(&mut viewer, &engine, &ctx, &job);
                let _ = tx.send(PageDone {
                    key: job.key,
                    page: job.page,
                    width: job.width,
                    drawn,
                });
                ctx.request_repaint();
            })
        };
        PreviewPane {
            worker,
            done,
            painter,
            painted,
            key: None,
            row: None,
            body: Body::Note(""),
            part: 0,
            current_match: 0,
            scroll_to_match: false,
            paged: None,
            as_pages: true,
        }
    }

    /// Point the preview at a row of the current results (or at nothing).
    pub fn show(&mut self, set: Option<&Arc<ResultSet>>, row: Option<Arc<RowInfo>>) {
        let (Some(set), Some(row)) = (set, row) else {
            self.key = None;
            self.row = None;
            self.body = Body::Note("");
            self.paged = None;
            return;
        };
        let key = Key {
            id: row.info.id,
            mtime: row.info.mtime,
            size: row.info.size,
            content: row.info.content,
            query: set.request.text.clone(),
            filter: set.request.filter.clone(),
            options: set.request.options,
        };
        if self.key.as_ref() == Some(&key) {
            self.row = Some(row);
            return;
        }
        // The same file under another query, or read in the meantime: its
        // page stays on screen while the new matches are looked up.
        let same_file = self
            .key
            .as_ref()
            .is_some_and(|old| (old.id, old.mtime, old.size) == (key.id, key.mtime, key.size));
        self.part = 0;
        self.current_match = 0;
        self.scroll_to_match = false;
        let ext = row
            .info
            .name
            .rsplit('.')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let extra = anything_core::preview_data::previewer_for_ext(&ext).filter(|p| p.has_text());
        self.body = if row.info.is_dir {
            Body::Note("Folder")
        } else if extra.is_some() {
            self.worker.submit(Job {
                key: key.clone(),
                plan: set.results.plan.clone(),
                path: PathBuf::from(&row.path),
                source: TextSource::Extra(ext.clone()),
            });
            Body::Loading
        } else {
            let picture = row.info.kind == Some(ContentKind::Image);
            match row.info.content {
                // A document with scanned pages may have typed ones too.
                ContentState::Indexed | ContentState::Scanned => {
                    self.worker.submit(Job {
                        key: key.clone(),
                        plan: set.results.plan.clone(),
                        path: PathBuf::from(&row.path),
                        source: TextSource::Indexed,
                    });
                    Body::Loading
                }
                ContentState::Pending if row.info.online => Body::Note(KEPT_ONLINE),
                ContentState::Pending if picture => Body::Note(WAITING_FOR_RECOGNITION),
                ContentState::Pending => Body::Note("Waiting to be indexed…"),
                ContentState::Failed if picture => {
                    Body::Note("No writing was found in this picture.")
                }
                ContentState::Failed => Body::Note(
                    "No text could be read from this file. It may be encrypted, damaged, \
                     not a text document, or a scan without legible writing.",
                ),
                ContentState::None => archive_note(&ext).map(Body::Note).unwrap_or(Body::Note(
                    "The contents of this file type are not indexed.",
                )),
            }
        };
        match (&mut self.paged, paged_kind(&row)) {
            (Some(paged), Some(_)) if same_file => {
                if let Some(shown) = &mut paged.shown {
                    shown.marks = None;
                }
            }
            (paged, kind) => {
                *paged = kind.map(|picture| Paged::new(PathBuf::from(&row.path), picture));
            }
        }
        self.key = Some(key);
        self.row = Some(row);
    }

    fn take_finished(&mut self) {
        while let Ok(done) = self.done.try_recv() {
            if self.key.as_ref() != Some(&done.key) {
                continue;
            }
            let scan = self
                .row
                .as_ref()
                .is_some_and(|row| row.info.content == ContentState::Scanned);
            self.body = match done.preview {
                None if scan => Body::Note(WAITING_FOR_RECOGNITION),
                None => Body::Note(
                    done.note
                        .unwrap_or("The text of this file is not available."),
                ),
                Some(preview) => {
                    let parts = paginate(&preview.text, PART_BYTES);
                    let loaded = Loaded { preview, parts };
                    self.current_match = 0;
                    let first = loaded.preview.highlights.first().copied();
                    self.part = first.map_or(0, |m| part_of(&loaded.parts, m.0));
                    self.scroll_to_match = first.is_some();
                    if let (Some(paged), Some((start, _))) = (&mut self.paged, first) {
                        paged.go_to(loaded.preview.page_at(start) as u32 - 1);
                        paged.scroll_to_spot = true;
                    }
                    Body::Text(Box::new(loaded))
                }
            };
            self.mark();
        }
        while let Ok(done) = self.painted.try_recv() {
            let Some(paged) = &mut self.paged else {
                continue;
            };
            if self.key.as_ref() != Some(&done.key) || paged.asked != Some((done.page, done.width))
            {
                continue;
            }
            paged.asked = None;
            match done.drawn {
                Ok(drawn) => {
                    paged.count = Some(drawn.pages);
                    paged.failed = None;
                    paged.shown = Some(Shown {
                        page: done.page,
                        width: done.width,
                        drawn,
                        marks: None,
                    });
                }
                Err(reason) => paged.failed = Some((done.page, reason)),
            }
            self.mark();
        }
    }

    /// Find the matches on the page that is shown, once both the page and
    /// the text are there.
    fn mark(&mut self) {
        let (Some(paged), Body::Text(loaded)) = (&mut self.paged, &self.body) else {
            return;
        };
        if let Some(shown) = &mut paged.shown {
            if shown.marks.is_none() {
                shown.marks = Some(marks(&loaded.preview, shown.page, &shown.drawn.words));
            }
        }
    }

    /// Jump to the next (`forward`) or previous match.
    pub fn step_match(&mut self, forward: bool) {
        let Body::Text(loaded) = &self.body else {
            return;
        };
        let matches = &loaded.preview.highlights;
        let count = matches.len();
        if count == 0 {
            return;
        }
        self.current_match = if forward {
            (self.current_match + 1) % count
        } else {
            (self.current_match + count - 1) % count
        };
        let start = matches[self.current_match].0;
        self.part = part_of(&loaded.parts, start);
        self.scroll_to_match = true;
        if let Some(paged) = &mut self.paged {
            paged.go_to(loaded.preview.page_at(start) as u32 - 1);
            paged.scroll_to_spot = true;
        }
    }

    /// The page (counted from 1) to open the previewed file `id` at: the
    /// one that is shown, or the one the current match is on. `None` when
    /// that is simply the beginning, or the file has no pages to open at.
    pub fn page_to_open(&self, id: u64) -> Option<u32> {
        let (key, row) = (self.key.as_ref()?, self.row.as_ref()?);
        if key.id != id
            || filetypes::content_kind_for_name(&row.info.name) != Some(ContentKind::Pdf)
        {
            return None;
        }
        let page = match (&self.paged, &self.body) {
            (Some(paged), _) if self.as_pages => paged.page + 1,
            (_, Body::Text(loaded)) => {
                let (start, _) = *loaded.preview.highlights.get(self.current_match)?;
                loaded.preview.page_at(start) as u32
            }
            _ => return None,
        };
        (page > 1).then_some(page)
    }

    pub fn ui(&mut self, ui: &mut Ui, palette: &Palette) -> Option<PreviewAction> {
        self.take_finished();
        let mut action = None;
        let Some(row) = self.row.clone() else {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new("Select a result to preview it").color(palette.faint));
            });
            return None;
        };

        // Header: what file this is.
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let (icon_rect, _) = ui.allocate_exact_size(egui::vec2(22.0, 22.0), Sense::hover());
            icons::paint_category(ui.painter(), icon_rect, row.info.category);
            ui.add(
                egui::Label::new(RichText::new(&row.info.name).size(16.0).strong())
                    .truncate()
                    .selectable(true),
            );
        });
        ui.add(
            egui::Label::new(RichText::new(&row.path).color(palette.dim).size(12.5))
                .wrap()
                .selectable(true),
        );
        let mut facts: Vec<String> = Vec::new();
        if !row.info.is_dir {
            facts.push(row.size_text.clone());
        }
        if !row.modified_text.is_empty() {
            facts.push(format!("Modified {}", row.modified_text));
        }
        facts.push(describe(&row).to_string());
        ui.label(
            RichText::new(facts.join("  ·  "))
                .color(palette.dim)
                .size(12.5),
        );
        ui.add_space(2.0);
        let open_at = self.page_to_open(row.info.id);
        ui.horizontal(|ui| {
            let open_hint = match open_at {
                Some(page) => format!("Enter · at page {page}, if the PDF viewer can be told"),
                None => "Enter".to_string(),
            };
            if ui.button("Open").on_hover_text(open_hint).clicked() {
                action = Some(PreviewAction::Open);
            }
            if ui
                .button(platform::SHOW_IN_FOLDER)
                .on_hover_text(format!("{}+Enter", platform::CMD))
                .clicked()
            {
                action = Some(PreviewAction::Reveal);
            }
            if ui
                .button("Copy path")
                .on_hover_text(format!("{}+Shift+C", platform::CMD))
                .clicked()
            {
                action = Some(PreviewAction::CopyPath);
            }
        });
        ui.add_space(2.0);
        ui.separator();

        let as_pages = self.as_pages && self.paged.is_some();
        self.bar(ui, palette, as_pages);
        ui.add_space(2.0);
        if as_pages {
            self.page_body(ui, palette);
        } else {
            self.text_body(ui, palette, &row);
        }
        action
    }

    /// The line above the contents: matches, pages, and how to look at them.
    fn bar(&mut self, ui: &mut Ui, palette: &Palette, as_pages: bool) {
        let mut step: Option<bool> = None;
        let mut turn: Option<u32> = None;
        let mut zoom: Option<f32> = None;
        let small = |text: String| RichText::new(text).color(palette.dim).size(12.5);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if let Body::Text(loaded) = &self.body {
                let count = loaded.preview.highlights.len();
                if count == 0 {
                    ui.label(small("No matches in the text (matched by name)".into()));
                } else {
                    if icons::symbol_button(ui, Symbol::Up, 22.0, true)
                        .on_hover_text("Previous match (Shift+F3)")
                        .clicked()
                    {
                        step = Some(false);
                    }
                    if icons::symbol_button(ui, Symbol::Down, 22.0, true)
                        .on_hover_text("Next match (F3)")
                        .clicked()
                    {
                        step = Some(true);
                    }
                    let more = if count >= MAX_MATCHES { "+" } else { "" };
                    ui.label(small(format!(
                        "Match {} of {}{more}",
                        self.current_match + 1,
                        anything_core::text::format_count(count as u64),
                    )));
                }
                if !as_pages && loaded.parts.len() > 1 {
                    ui.label(small(format!(
                        "·  part {} of {}",
                        self.part + 1,
                        loaded.parts.len()
                    )));
                }
            }
            let Some(paged) = &self.paged else {
                return;
            };
            if as_pages {
                if let Some(count) = paged.count.filter(|&count| count > 1) {
                    ui.add_space(6.0);
                    let back = icons::symbol_button(ui, Symbol::Left, 22.0, true)
                        .on_hover_text("Previous page");
                    if back.clicked() && paged.page > 0 {
                        turn = Some(paged.page - 1);
                    }
                    ui.label(small(format!("Page {} of {count}", paged.page + 1)));
                    let on = icons::symbol_button(ui, Symbol::Right, 22.0, true)
                        .on_hover_text("Next page");
                    if on.clicked() && paged.page + 1 < count {
                        turn = Some(paged.page + 1);
                    }
                }
                ui.add_space(6.0);
                if icons::symbol_button(ui, Symbol::Minus, 22.0, true)
                    .on_hover_text("Smaller")
                    .clicked()
                {
                    zoom = Some(paged.zoom / ZOOM_STEP);
                }
                if icons::symbol_button(ui, Symbol::Plus, 22.0, true)
                    .on_hover_text(format!("Larger (or {} and the mouse wheel)", platform::CMD))
                    .clicked()
                {
                    zoom = Some(paged.zoom * ZOOM_STEP);
                }
            }
            ui.add_space(6.0);
            let label = if paged.picture { "Picture" } else { "Page" };
            ui.selectable_value(&mut self.as_pages, true, label)
                .on_hover_text("Show the file as it looks");
            ui.selectable_value(&mut self.as_pages, false, "Text")
                .on_hover_text("Show the text that was found in the file");
        });
        if let Some(forward) = step {
            self.step_match(forward);
        }
        if let Some(paged) = &mut self.paged {
            if let Some(page) = turn {
                paged.go_to(page);
                paged.scroll_to_spot = false;
            }
            if let Some(zoom) = zoom {
                paged.zoom = zoom.clamp(1.0, MAX_ZOOM);
            }
        }
    }

    /// The file as it looks: the page, and the matches marked on it.
    fn page_body(&mut self, ui: &mut Ui, palette: &Palette) {
        let waits_for_text = matches!(self.body, Body::Loading);
        if let Body::Note(note) = self.body {
            if !note.is_empty() {
                ui.label(RichText::new(note).color(palette.dim).size(12.5));
                ui.add_space(2.0);
            }
        }
        let Some(paged) = &mut self.paged else {
            return;
        };

        // How wide the page is to be, on screen and in pixels.
        let room = ui.available_rect_before_wrap();
        let bar = ui.spacing().scroll.bar_width + ui.spacing().scroll.bar_outer_margin + 6.0;
        let fit = (room.width() - bar).max(80.0);
        if ui.rect_contains_pointer(room) {
            let pinch = ui.input(|i| i.zoom_delta());
            if pinch != 1.0 {
                paged.zoom = (paged.zoom * pinch).clamp(1.0, MAX_ZOOM);
            }
        }
        let scale = ui.ctx().pixels_per_point();
        let max_side = ui
            .input(|i| i.max_texture_side)
            .min(pageview::MAX_SIDE as usize) as u32;
        let width = ((fit * paged.zoom * scale).round() as u32).clamp(64, max_side);
        if !near(paged.wanted.0, width) {
            paged.wanted = (width, Instant::now());
        }

        // Ask for the page, or for the page at another size.
        let have = paged
            .shown
            .as_ref()
            .is_some_and(|shown| shown.page == paged.page && near(shown.width, width));
        let asked = paged
            .asked
            .is_some_and(|(page, asked)| page == paged.page && near(asked, width));
        let failed = paged
            .failed
            .as_ref()
            .is_some_and(|(page, _)| *page == paged.page);
        if !(have || asked || failed || waits_for_text) {
            let same_page = paged
                .shown
                .as_ref()
                .is_some_and(|shown| shown.page == paged.page);
            if same_page && paged.wanted.1.elapsed() < SETTLE {
                // Still being resized: one drawing at the end is enough.
                ui.ctx().request_repaint_after(SETTLE);
            } else if let Some(key) = &self.key {
                self.painter.submit(PageJob {
                    key: key.clone(),
                    path: paged.path.clone(),
                    page: paged.page,
                    width,
                    max_side,
                });
                paged.asked = Some((paged.page, width));
            }
        }

        if let Some((page, reason)) = paged
            .failed
            .as_ref()
            .filter(|(page, _)| *page == paged.page)
        {
            ui.add_space(8.0);
            ui.label(
                RichText::new(format!("Page {} cannot be shown: {reason}.", page + 1))
                    .color(palette.dim),
            );
            if matches!(self.body, Body::Text(_)) && ui.link("Show its text").clicked() {
                self.as_pages = false;
            }
            return;
        }
        let Some(shown) = &paged.shown else {
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("Loading…").color(palette.dim));
            });
            return;
        };

        // A picture smaller than the pane is not blown up to fill it.
        let [pixels_wide, pixels_high] = shown.drawn.size;
        let natural = pixels_wide as f32 / scale;
        let small_picture = paged.picture && (pixels_wide as u32) < shown.width;
        let page_width = if small_picture {
            natural.min(fit) * paged.zoom
        } else {
            fit * paged.zoom
        };
        let page_size = egui::vec2(
            page_width,
            page_width * pixels_high as f32 / pixels_wide.max(1) as f32,
        );
        let current = shown.page == paged.page;
        let current_spot = shown
            .marks
            .as_ref()
            .filter(|_| current)
            .and_then(|marks| current_spot(marks, self.current_match));
        let scroll_to_spot = current && std::mem::take(&mut paged.scroll_to_spot);
        if !current {
            // The page asked for is on its way; the old one stays meanwhile.
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }

        // No shade where the page goes on beyond the pane: on white paper
        // it looks like a fault of the page.
        ui.spacing_mut().scroll.fade.strength = 0.0;
        ScrollArea::both()
            .id_salt(("preview-page", shown.page))
            .auto_shrink(false)
            .show(ui, |ui| {
                let margin = 6.0;
                let space = egui::vec2(
                    (page_size.x + 2.0 * margin).max(ui.available_width()),
                    page_size.y + 2.0 * margin,
                );
                let (area, _) = ui.allocate_exact_size(space, Sense::hover());
                let left = area.left() + ((area.width() - page_size.x) / 2.0).max(margin);
                let page = Rect::from_min_size(egui::pos2(left, area.top() + margin), page_size);
                let painter = ui.painter();
                painter.image(
                    shown.drawn.texture.id(),
                    page,
                    Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    if current {
                        Color32::WHITE
                    } else {
                        Color32::from_gray(190)
                    },
                );
                painter.rect_stroke(
                    page,
                    0.0,
                    Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color),
                    StrokeKind::Outside,
                );
                let Some(marks) = shown.marks.as_ref().filter(|_| current) else {
                    return;
                };
                let place = |rect: [u16; 4]| {
                    let at = |units: u16, side: f32| units as f32 / UNITS as f32 * side;
                    Rect::from_min_size(
                        page.min
                            + egui::vec2(at(rect[0], page.width()), at(rect[1], page.height())),
                        egui::vec2(at(rect[2], page.width()), at(rect[3], page.height())),
                    )
                    .expand(1.5)
                };
                for (index, spot) in marks.spots.iter().enumerate() {
                    let is_current = Some(index) == current_spot;
                    for (line, rect) in spot.boxes.iter().enumerate() {
                        let rect = place(*rect);
                        if is_current {
                            painter.rect_filled(rect, 2.0, CURRENT_MARK);
                            painter.rect_stroke(
                                rect,
                                2.0,
                                Stroke::new(1.5, CURRENT_EDGE),
                                StrokeKind::Outside,
                            );
                            if scroll_to_spot && line == 0 {
                                ui.scroll_to_rect(rect.expand(60.0), Some(Align::Center));
                            }
                        } else {
                            painter.rect_filled(rect, 2.0, MARK);
                        }
                    }
                }
            });
    }

    /// The text that was indexed, with the matches highlighted.
    fn text_body(&mut self, ui: &mut Ui, palette: &Palette, row: &RowInfo) {
        let mut turn_part: Option<usize> = None;
        match &self.body {
            Body::Note(text) => {
                ui.add_space(6.0);
                ui.label(RichText::new(*text).color(palette.dim));
            }
            Body::Loading => {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Loading…").color(palette.dim));
                });
            }
            Body::Text(loaded) => {
                let (text, matches) = (&loaded.preview.text, &loaded.preview.highlights);
                let part = self.part.min(loaded.parts.len().saturating_sub(1));
                let (start, end) = loaded.parts.get(part).copied().unwrap_or((0, 0));
                let monospace = row.info.kind == Some(ContentKind::Text)
                    && matches!(row.info.category, Category::Code | Category::Text);
                let font = if monospace {
                    FontId::monospace(12.5)
                } else {
                    FontId::proportional(14.0)
                };
                let text_color = ui.visuals().text_color();
                let current = matches.get(self.current_match).copied();
                let scroll_to_match = std::mem::take(&mut self.scroll_to_match);
                ScrollArea::vertical()
                    .id_salt(("preview-text", part))
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        if part > 0
                            && ui
                                .link(RichText::new("« Earlier text").size(12.5))
                                .clicked()
                        {
                            turn_part = Some(part - 1);
                        }
                        let mut job = part_job(
                            &text[start..end],
                            start,
                            matches,
                            current,
                            &font,
                            text_color,
                            palette,
                        );
                        let width = ui.available_width();
                        job.wrap.max_width = width;
                        let response =
                            ui.add(egui::Label::new(job.clone()).wrap().selectable(true));
                        if scroll_to_match {
                            if let Some((match_start, _)) = current {
                                if (start..end).contains(&match_start) {
                                    let chars = text[start..match_start].chars().count();
                                    let galley = ui.painter().layout_job(job);
                                    let spot = galley
                                        .pos_from_cursor(CCursor::new(chars))
                                        .translate(response.rect.min.to_vec2());
                                    ui.scroll_to_rect(
                                        spot.expand2(egui::vec2(0.0, 40.0)),
                                        Some(Align::Center),
                                    );
                                }
                            }
                        }
                        if part + 1 < loaded.parts.len() {
                            if ui.link(RichText::new("More text »").size(12.5)).clicked() {
                                turn_part = Some(part + 1);
                            }
                        } else if loaded.preview.truncated {
                            ui.label(
                                RichText::new("The preview ends here; the file is longer.")
                                    .color(palette.faint)
                                    .size(12.5),
                            );
                        }
                    });
            }
        }
        if let Some(part) = turn_part {
            self.part = part;
        }
    }
}

/// Whether a file is shown as pages, and if so, whether it is a picture.
fn paged_kind(row: &RowInfo) -> Option<bool> {
    if row.info.is_dir || row.info.size == 0 || row.info.size > MAX_PAGED_BYTES {
        return None;
    }
    // Drawing its pages would fetch a file that is kept online, to stay:
    // of such a file, the text that was read is shown.
    if row.info.online {
        return None;
    }
    let name = &row.info.name;
    if filetypes::content_kind_for_name(name) == Some(ContentKind::Pdf) {
        return Some(false);
    }
    if filetypes::is_ocr_image_name(name) {
        return Some(true);
    }
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    anything_core::preview_data::previewer_for_ext(&ext).and_then(|p| p.has_cover().then_some(true))
}

/// Two widths in pixels that one drawing serves.
fn near(a: u32, b: u32) -> bool {
    a.abs_diff(b) as f32 <= REDRAW_AT * a.max(b) as f32
}

/// On the drawing thread: draw the page and hand it to the graphics card.
fn draw_page(
    viewer: &mut PageViewer,
    engine: &Engine,
    ctx: &egui::Context,
    job: &PageJob,
) -> Result<Drawn, String> {
    // Long pages (a receipt, a web page printed whole) may be higher than
    // wide by more than a sheet of paper is.
    let fit = (job.width, job.width.saturating_mul(4).min(job.max_side));
    let view = viewer
        .view(&job.path, job.page, fit)
        .map_err(|e| e.to_string())?;
    let size = [view.width as usize, view.height as usize];
    if size[0] == 0 || size[1] == 0 || size[0].max(size[1]) > job.max_side as usize {
        return Err("it has no size that can be shown".into());
    }
    let mut words = view.words;
    // What was recognised on the page comes after what was typed on it, as
    // in the text of the document.
    if let Some(read) = engine.recognized_page(&job.path, job.page) {
        words.lines.extend(read.lines);
    }
    let image = egui::ColorImage::from_rgb(size, &view.rgb);
    Ok(Drawn {
        texture: ctx.load_texture("preview-page", image, TextureOptions::LINEAR),
        size,
        pages: view.pages,
        words,
    })
}

/// The letters of a match as they are compared.
fn fold(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Where the matches that the text has on `page` (counted from 0) are
/// written on it.
fn marks(preview: &Preview, page: u32, words: &PageText) -> Marks {
    let text = &preview.text;
    let range = preview.page_range(page as usize + 1);
    let first = preview
        .highlights
        .partition_point(|&(_, end)| end <= range.start);
    let mut needles: Vec<Needle> = Vec::new();
    let mut folded: Vec<String> = Vec::new();
    let mut matches = Vec::new();
    for (number, &(start, end)) in preview.highlights.iter().enumerate().skip(first) {
        if start >= range.end {
            break;
        }
        let (start, end) = (start.max(range.start), end.min(range.end));
        if start >= end || !text.is_char_boundary(start) || !text.is_char_boundary(end) {
            continue;
        }
        let needle = Needle::at(text, start..end);
        let letters = fold(needle.text);
        let known = needles
            .iter()
            .zip(&folded)
            .position(|(known, known_letters)| {
                (known.starts_word, known.ends_word) == (needle.starts_word, needle.ends_word)
                    && *known_letters == letters
            });
        let index = match known {
            Some(index) => index,
            None if needles.len() < MAX_NEEDLES => {
                needles.push(needle);
                folded.push(letters);
                needles.len() - 1
            }
            None => continue,
        };
        matches.push((number, index));
    }
    Marks {
        spots: pageview::locate(words, &needles),
        matches,
    }
}

/// The place that shows match number `current` of the text, if it is on
/// this page: the first match of a word is its first place, and so on.
fn current_spot(marks: &Marks, current: usize) -> Option<usize> {
    let at = marks
        .matches
        .iter()
        .position(|&(number, _)| number == current)?;
    let needle = marks.matches[at].1;
    let nth = marks.matches[..at]
        .iter()
        .filter(|&&(_, n)| n == needle)
        .count();
    let places: Vec<usize> = marks
        .spots
        .iter()
        .enumerate()
        .filter(|(_, spot)| spot.needle == needle)
        .map(|(index, _)| index)
        .collect();
    places.get(nth).or(places.last()).copied()
}

fn archive_note(ext: &str) -> Option<&'static str> {
    match ext {
        "cbz" => Some("Comic book archive (CBZ). The cover is shown when available."),
        "cbr" => Some(
            "Comic book archive (CBR/RAR) is not previewed yet (no safe in-process RAR reader).",
        ),
        "rar" => Some("RAR archives are not previewed yet (no safe in-process RAR reader)."),
        "7z" => Some("7z archives are not previewed yet."),
        _ => None,
    }
}

fn describe(row: &RowInfo) -> &'static str {
    if row.info.is_dir {
        return "Folder";
    }
    match row.info.kind {
        Some(ContentKind::Pdf) => "PDF document",
        Some(ContentKind::Docx | ContentKind::Doc) => "Word document",
        Some(ContentKind::Xlsx | ContentKind::Xls) => "Excel workbook",
        Some(ContentKind::Pptx | ContentKind::Ppt) => "PowerPoint presentation",
        Some(ContentKind::Odf) => "OpenDocument file",
        Some(ContentKind::Epub) => "E-book",
        Some(ContentKind::Rtf) => "Rich text document",
        Some(ContentKind::Html) => "Web page",
        // Pictures are named by their category, read or not.
        Some(ContentKind::Text | ContentKind::Image) | None => row.info.category.label(),
    }
}

/// Split `text` into parts of at most `part_bytes` bytes, preferably at
/// line ends.
fn paginate(text: &str, part_bytes: usize) -> Vec<(usize, usize)> {
    let mut parts = Vec::new();
    let mut start = 0;
    while start < text.len() {
        let mut end = (start + part_bytes).min(text.len());
        if end < text.len() {
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            if let Some(newline) = text[start..end].rfind('\n') {
                if newline > part_bytes / 2 {
                    end = start + newline + 1;
                }
            }
            if end == start {
                // A single character wider than the part: cannot happen with
                // sane sizes, but never loop forever.
                end = text.len();
            }
        }
        parts.push((start, end));
        start = end;
    }
    if parts.is_empty() {
        parts.push((0, 0));
    }
    parts
}

/// Index of the part containing byte `offset`.
fn part_of(parts: &[(usize, usize)], offset: usize) -> usize {
    parts
        .partition_point(|&(_, end)| end <= offset)
        .min(parts.len().saturating_sub(1))
}

/// Lay out one part of the text with its matches highlighted. `offset` is
/// the position of `part` in the whole text, which `matches` refer to.
fn part_job(
    part: &str,
    offset: usize,
    matches: &[(usize, usize)],
    current: Option<(usize, usize)>,
    font: &FontId,
    color: Color32,
    palette: &Palette,
) -> LayoutJob {
    let normal = TextFormat::simple(font.clone(), color);
    let marked = TextFormat {
        background: palette.match_bg,
        ..TextFormat::simple(font.clone(), palette.match_fg)
    };
    let current_format = TextFormat {
        background: palette.current_match_bg,
        ..TextFormat::simple(font.clone(), palette.match_fg)
    };
    let mut job = LayoutJob::default();
    let part_end = offset + part.len();
    let first = matches.partition_point(|&(_, end)| end <= offset);
    let mut pos = 0;
    for &(start, end) in &matches[first..] {
        if start >= part_end {
            break;
        }
        // Clamp to the part; matches never straddle parts by much.
        let local_start = start.saturating_sub(offset).max(pos);
        let local_end = (end - offset).min(part.len());
        if local_start >= local_end
            || !part.is_char_boundary(local_start)
            || !part.is_char_boundary(local_end)
        {
            continue;
        }
        if local_start > pos {
            job.append(&part[pos..local_start], 0.0, normal.clone());
        }
        let format = if Some((start, end)) == current {
            current_format.clone()
        } else {
            marked.clone()
        };
        job.append(&part[local_start..local_end], 0.0, format);
        pos = local_end;
    }
    if pos < part.len() {
        job.append(&part[pos..], 0.0, normal);
    }
    job
}

#[cfg(test)]
mod tests {
    use super::*;
    use anything_core::ocr::Word;

    #[test]
    fn parts_cover_the_text_and_break_at_lines() {
        let text = "alpha\nbeta\ngamma\ndelta\nepsilon\n";
        let parts = paginate(text, 12);
        assert_eq!(parts.first().unwrap().0, 0);
        assert_eq!(parts.last().unwrap().1, text.len());
        for pair in parts.windows(2) {
            assert_eq!(pair[0].1, pair[1].0);
        }
        for &(start, end) in &parts {
            assert!(end - start <= 12);
            assert!(text[start..end].ends_with('\n'));
        }
        assert_eq!(paginate("", 10), [(0, 0)]);
        // Multi-byte characters are never split.
        let wide = "ééééééééé";
        for &(start, end) in &paginate(wide, 5) {
            assert!(wide.is_char_boundary(start) && wide.is_char_boundary(end));
        }
    }

    #[test]
    fn finds_the_part_of_an_offset() {
        let parts = [(0, 10), (10, 20), (20, 25)];
        assert_eq!(part_of(&parts, 0), 0);
        assert_eq!(part_of(&parts, 9), 0);
        assert_eq!(part_of(&parts, 10), 1);
        assert_eq!(part_of(&parts, 24), 2);
        assert_eq!(part_of(&parts, 99), 2);
    }

    #[test]
    fn part_job_marks_matches_relative_to_the_part() {
        let text = "one two three four";
        let palette = Palette::of(&egui::Visuals::light());
        let font = FontId::proportional(14.0);
        // Part covering "three four", matches on "two" and "four".
        let job = part_job(
            &text[8..],
            8,
            &[(4, 7), (14, 18)],
            Some((14, 18)),
            &font,
            Color32::BLACK,
            &palette,
        );
        assert_eq!(job.text, "three four");
        assert_eq!(job.sections.len(), 2);
        assert_eq!(job.sections[1].format.background, palette.current_match_bg);
    }

    /// A page of words, each 500 wide, one line each `per_line` words.
    fn words(text: &str, per_line: usize) -> PageText {
        let all: Vec<&str> = text.split_whitespace().collect();
        PageText {
            lines: all
                .chunks(per_line)
                .enumerate()
                .map(|(line, words)| {
                    words
                        .iter()
                        .enumerate()
                        .map(|(i, word)| Word {
                            text: word.to_string(),
                            rect: [i as u16 * 600, line as u16 * 300, 500, 200],
                        })
                        .collect()
                })
                .collect(),
        }
    }

    /// The text of a document of two pages and the matches of `needle` in
    /// it, as a search for the word would report them.
    fn preview(needle: &str) -> Preview {
        let first = "The otter ledger lists every otter of the river";
        let second = "No other Otter was seen; the otters left";
        let text = format!("{first}\n{second}");
        let lower = text.to_lowercase();
        let mut highlights = Vec::new();
        let mut from = 0;
        while let Some(at) = lower[from..].find(needle) {
            let (start, end) = (from + at, from + at + needle.len());
            let bounded = |c: Option<char>| !c.is_some_and(char::is_alphanumeric);
            if bounded(lower[..start].chars().next_back()) && bounded(lower[end..].chars().next()) {
                highlights.push((start, end));
            }
            from = end;
        }
        Preview {
            text,
            highlights,
            truncated: false,
            page_starts: vec![first.len() + 1],
        }
    }

    #[test]
    fn matches_are_marked_on_the_page_they_are_on() {
        let preview = preview("otter");
        // "otter" twice on the first page, once on the second ("otters" and
        // "other" are other words).
        assert_eq!(preview.highlights.len(), 3);
        let first = words("The otter ledger lists every otter of the river", 4);
        let on_first = marks(&preview, 0, &first);
        assert_eq!(on_first.matches, [(0, 0), (1, 0)]);
        assert_eq!(on_first.spots.len(), 2);
        assert_eq!(on_first.spots[0].boxes, [[600, 0, 500, 200]]);
        assert_eq!(on_first.spots[1].boxes, [[600, 300, 500, 200]]);
        // The current match is the place with the same number on its page.
        assert_eq!(current_spot(&on_first, 0), Some(0));
        assert_eq!(current_spot(&on_first, 1), Some(1));
        assert_eq!(current_spot(&on_first, 2), None);

        let second = words("No other Otter was seen; the otters left", 4);
        let on_second = marks(&preview, 1, &second);
        assert_eq!(on_second.matches, [(2, 0)]);
        assert_eq!(on_second.spots.len(), 1);
        assert_eq!(on_second.spots[0].boxes, [[1200, 0, 500, 200]]);
        assert_eq!(current_spot(&on_second, 2), Some(0));
        assert_eq!(current_spot(&on_second, 0), None);

        // A page beyond the text has nothing to mark, and neither has a
        // page without words.
        assert!(marks(&preview, 7, &first).spots.is_empty());
        let blank = marks(&preview, 0, &PageText::default());
        assert!(blank.spots.is_empty());
        assert_eq!(current_spot(&blank, 0), None);
    }

    #[test]
    fn a_place_missing_on_the_page_does_not_shift_the_others() {
        // The text knows two matches on the page, its picture only one
        // (say, the other is in a part that was not recognised).
        let preview = preview("otter");
        let page = words("The otter ledger lists every beaver of the river", 4);
        let marks = marks(&preview, 0, &page);
        assert_eq!(marks.spots.len(), 1);
        assert_eq!(current_spot(&marks, 0), Some(0));
        // The second match is shown at the last place there is.
        assert_eq!(current_spot(&marks, 1), Some(0));
    }

    #[test]
    fn one_drawing_serves_nearly_the_same_width() {
        assert!(near(1000, 1000));
        assert!(near(1000, 1100));
        assert!(near(1100, 1000));
        assert!(!near(1000, 1300));
        assert!(!near(640, 0));
    }

    #[test]
    fn special_sources_cover_requested_formats() {
        assert!(anything_core::preview_data::previewer_for_ext("zip").is_some_and(|p| p.has_text()));
        assert!(anything_core::preview_data::previewer_for_ext("epub")
            .is_some_and(|p| p.has_text() && p.has_cover()));
        assert!(anything_core::preview_data::previewer_for_ext("mp4").is_some_and(|p| p.has_text()));
        assert!(anything_core::preview_data::previewer_for_ext("m4a").is_some_and(|p| p.has_text()));
        assert!(anything_core::preview_data::previewer_for_ext("png").is_none());
        assert!(archive_note("cbr").is_some());
        assert!(archive_note("7z").is_some());
    }
}
