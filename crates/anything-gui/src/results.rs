//! The results list: a virtualised table that stays fast with millions of
//! rows. Entry details are looked up only for visible rows, and content
//! snippets are loaded on background threads.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use anything_core::content::ContentPlan;
use anything_core::engine::Engine;
use anything_core::filetypes::extension_of;
use anything_core::search::{highlight_name, Hit, SearchRequest, SearchResults, SortKey};
use anything_core::table::{split_path, EntryInfo};
use anything_core::text::format_size;
use anything_core::textmatch::Snippet;
use eframe::egui::{
    self, pos2, text::LayoutJob, Align, Color32, FontId, Layout, Rect, Sense, TextFormat, Ui,
};
use egui_extras::{Column, TableBuilder};

use crate::icons::{self, Symbol};
use crate::openwith::{self, Program};
use crate::platform;
use crate::selection::{Pick, Selection};
use crate::theme::Palette;
use crate::workers::Stack;

/// The outcome of one search, shared between the list and the preview.
pub struct ResultSet {
    /// Increases with every completed search.
    pub generation: u64,
    pub request: SearchRequest,
    pub results: SearchResults,
}

/// Details of one visible row.
pub struct RowInfo {
    pub info: EntryInfo,
    pub path: String,
    /// The containing folder as shown in the list (home folder shortened).
    pub folder_text: String,
    /// What kind of file it is, as the list is sorted by it: the extension.
    pub type_text: String,
    pub size_text: String,
    pub modified_text: String,
}

impl RowInfo {
    fn new(info: EntryInfo) -> RowInfo {
        RowInfo {
            path: info.path(),
            folder_text: shorten_home(&info.dir),
            type_text: type_text(&info.name, info.is_dir),
            size_text: if info.is_dir {
                String::new()
            } else {
                format_size(info.size)
            },
            modified_text: format_time(info.mtime),
            info,
        }
    }
}

/// What the Type column says of an entry: its extension in small letters,
/// which is what the column sorts by (see [`SortKey::Type`]). A folder is
/// a folder, and a file without an extension says nothing.
fn type_text(name: &str, is_dir: bool) -> String {
    if is_dir {
        return "Folder".to_string();
    }
    extension_of(name)
        .map(str::to_lowercase)
        .unwrap_or_default()
}

/// Replace the user's home folder at the start of `path` with `~`.
pub fn shorten_home(path: &str) -> String {
    static HOME: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let home = HOME.get_or_init(|| {
        if cfg!(windows) {
            return None;
        }
        directories::UserDirs::new()
            .and_then(|dirs| dirs.home_dir().to_str().map(str::to_string))
            .filter(|home| home.len() > 1)
    });
    if let Some(home) = home {
        if let Some(rest) = path.strip_prefix(home.as_str()) {
            if rest.is_empty() || rest.starts_with('/') {
                return format!("~{rest}");
            }
        }
    }
    path.to_string()
}

/// Local date and time of a file timestamp (nanoseconds since the epoch).
pub fn format_time(ns: i64) -> String {
    if ns == 0 {
        return String::new();
    }
    let secs = ns.div_euclid(1_000_000_000);
    let nanos = ns.rem_euclid(1_000_000_000) as u32;
    chrono::DateTime::from_timestamp(secs, nanos)
        .map(|utc| {
            utc.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

enum SnippetSlot {
    Loading,
    Ready(Option<Snippet>),
}

struct SnippetJob {
    generation: u64,
    id: u64,
    plan: Arc<ContentPlan>,
}

struct SnippetDone {
    generation: u64,
    id: u64,
    snippet: Option<Snippet>,
}

/// What the user asked for in the list this frame. Where no row is named,
/// it is about the rows that are selected.
pub enum RowAction {
    Open,
    /// Open the one selected file with this program.
    OpenWith(Program),
    /// Ask the system which program to open the one selected file with.
    ChooseProgram,
    /// Show this row's file where it is kept.
    Reveal(usize),
    /// Search in this folder.
    SearchIn(String),
    /// Open a terminal where this row's file is.
    Terminal(usize),
    /// Give the one selected file another name.
    Rename,
    /// Mark the files to be moved to where they are pasted.
    Cut,
    /// Put the files themselves on the clipboard.
    CopyFiles,
    CopyPaths,
    CopyNames,
    /// Move what was cut into this folder.
    Paste(String),
    /// Take the last move back.
    TakeBack,
    Trash,
    /// Leave this folder out of the index.
    Exclude(String),
    /// The selected files are being dragged out of the window.
    DragOut,
    Sort(SortKey),
}

/// How far the pointer has to go with the button down before the files
/// under it are taken along: farther than a hand trembles in a click.
const DRAG_DISTANCE: f32 = 8.0;
/// How much is left of the colours of a row that was cut: it is on its way
/// out of its folder, and looks it, as in a file manager.
const CUT_OPACITY: f32 = 0.42;
/// A list that a finger let go of goes on if it was moving at least this
/// fast, and never faster than that: points a second.
const SLOWEST_FLICK: f32 = 80.0;
const FASTEST_FLICK: f32 = 6000.0;
/// How quickly a list that goes on by itself slows down: points a second,
/// every second.
const FRICTION: f32 = 1500.0;

/// A list moving by itself at `speed` (points a second, either way), a
/// moment of `passed` seconds later: how far it went in that moment, and
/// how fast it still is. It ends at a speed of nothing.
fn coast(speed: f32, passed: f32) -> (f32, f32) {
    let slower = (speed.abs() - FRICTION * passed).max(0.0).copysign(speed);
    ((speed + slower) / 2.0 * passed, slower)
}

/// The programs that the file of the menu on screen can be opened with.
/// They are looked for on a thread of their own, once for each file.
#[derive(Default)]
struct ProgramList {
    path: Option<String>,
    programs: Option<Vec<Program>>,
    found: Arc<Mutex<Option<Found>>>,
}

/// A file, and the programs that were found for it.
type Found = (String, Vec<Program>);

impl ProgramList {
    /// The programs for the file at `path`; `None` while they are being
    /// looked for.
    fn for_path(&mut self, path: &str, ctx: &egui::Context) -> Option<&[Program]> {
        if self.path.as_deref() != Some(path) {
            self.path = Some(path.to_string());
            self.programs = None;
            let (found, ctx, path) = (self.found.clone(), ctx.clone(), path.to_string());
            let spawned = std::thread::Builder::new()
                .name("programs".into())
                .spawn(move || {
                    let programs = openwith::programs_for(&path);
                    *found.lock().unwrap() = Some((path, programs));
                    ctx.request_repaint();
                });
            if spawned.is_err() {
                self.programs = Some(Vec::new());
            }
        }
        let mut found = self.found.lock().unwrap();
        if found
            .as_ref()
            .is_some_and(|(path, _)| Some(path) == self.path.as_ref())
        {
            self.programs = found.take().map(|(_, programs)| programs);
        }
        drop(found);
        self.programs.as_deref()
    }
}

/// A selection of more rows than this is not followed through a list that
/// changes under it: only its main row stays selected.
const FOLLOW_AT_MOST: usize = 20_000;

pub struct ResultsView {
    engine: Arc<Engine>,
    set: Option<Arc<ResultSet>>,
    selection: Selection,
    /// The entries that were cut and wait to be pasted.
    cut: HashSet<u64>,
    /// There is a move that can be taken back.
    offers_undo: bool,
    /// The row whose menu was opened, and the entry that was there then.
    menu_of: Option<(usize, u64)>,
    /// A drag out of the window was begun with the button that is down.
    drag_begun: bool,
    /// How far a finger has moved the list since the last frame.
    finger_scroll: f32,
    /// A finger is on the list and moving it.
    finger_on: bool,
    /// How fast the list moves: under the finger, and by itself after the
    /// finger let go, in points a second.
    finger_speed: f32,
    programs: ProgramList,
    scroll_to: Option<usize>,
    rows: HashMap<u64, Option<Arc<RowInfo>>>,
    snippets: HashMap<u64, SnippetSlot>,
    pool: Stack<SnippetJob>,
    done: mpsc::Receiver<SnippetDone>,
}

const SNIPPET_BYTES: usize = 240;
const HEADER_HEIGHT: f32 = 26.0;
const ONE_LINE: f32 = 26.0;
const TWO_LINES: f32 = 46.0;
const ICON: f32 = 16.0;

impl ResultsView {
    pub fn new(engine: Arc<Engine>, ctx: &egui::Context) -> ResultsView {
        let (tx, done) = mpsc::channel();
        let ctx = ctx.clone();
        let worker_engine = engine.clone();
        let tx = std::sync::Mutex::new(tx);
        let pool = Stack::spawn("snippets", 2, 256, move |job: SnippetJob| {
            let snippet = worker_engine.snippet(&job.plan, job.id, SNIPPET_BYTES);
            let _ = tx.lock().unwrap().send(SnippetDone {
                generation: job.generation,
                id: job.id,
                snippet,
            });
            ctx.request_repaint();
        });
        ResultsView {
            engine,
            set: None,
            selection: Selection::default(),
            cut: HashSet::new(),
            offers_undo: false,
            menu_of: None,
            drag_begun: false,
            finger_scroll: 0.0,
            finger_on: false,
            finger_speed: 0.0,
            programs: ProgramList::default(),
            scroll_to: None,
            rows: HashMap::new(),
            snippets: HashMap::new(),
            pool,
            done,
        }
    }

    pub fn set(&self) -> Option<&Arc<ResultSet>> {
        self.set.as_ref()
    }

    pub fn len(&self) -> usize {
        self.set.as_ref().map_or(0, |set| set.results.hits.len())
    }

    /// The main selected row: the one the preview shows.
    pub fn selected(&self) -> Option<usize> {
        self.selection.main()
    }

    /// All selected rows, from the top.
    pub fn selected_rows(&self) -> Vec<usize> {
        self.selection.rows().collect()
    }

    pub fn selected_count(&self) -> usize {
        self.selection.len()
    }

    /// Id of the main selected entry.
    pub fn selected_id(&self) -> Option<u64> {
        let set = self.set.as_ref()?;
        set.results.hits.get(self.selected()?).map(|hit| hit.id)
    }

    pub fn id_at(&self, row: usize) -> Option<u64> {
        self.set.as_ref()?.results.hits.get(row).map(|hit| hit.id)
    }

    /// Replace the results. With `keep_selection` (a refresh of the same
    /// query) the selected entry stays selected if it is still listed.
    pub fn show(&mut self, set: Arc<ResultSet>, keep_selection: bool) {
        self.selection = match &self.set {
            Some(old) if keep_selection && !self.selection.is_empty() => {
                follow(&self.selection, &old.results.hits, &set.results.hits)
            }
            _ => Selection::default(),
        };
        if !keep_selection {
            self.scroll_to = Some(0);
        }
        self.set = Some(set);
        self.rows.clear();
        self.snippets.clear();
        self.pool.clear();
    }

    /// These entries were cut, and no others: they are shown as such, and
    /// the menu of a row offers to paste them.
    pub fn set_cut(&mut self, ids: HashSet<u64>) {
        self.cut = ids;
    }

    /// Whether there is a move that can be taken back: the menu of a row
    /// offers it then.
    pub fn set_offers_undo(&mut self, offered: bool) {
        self.offers_undo = offered;
    }

    /// Forget cached row details (the index changed).
    pub fn invalidate_rows(&mut self) {
        self.rows.clear();
    }

    /// Go to `row` with the keyboard: select it alone, or with `extend`
    /// (Shift) everything from where the selection began up to it.
    fn go_to(&mut self, row: usize, extend: bool) {
        if row >= self.len() {
            return;
        }
        let pick = if extend { Pick::Range } else { Pick::Only };
        self.selection.pick(row, pick);
        self.scroll_to = Some(row);
    }

    /// Move the selection by `delta` rows (keyboard navigation).
    pub fn move_selection(&mut self, delta: isize, extend: bool) {
        if let Some(next) = self.selection.step(delta, self.len()) {
            self.go_to(next, extend);
        }
    }

    /// Go to the first row, or to the last.
    pub fn jump(&mut self, to_first: bool, extend: bool) {
        match (to_first, self.len()) {
            (_, 0) => {}
            (true, _) => self.go_to(0, extend),
            (false, len) => self.go_to(len - 1, extend),
        }
    }

    pub fn select_all(&mut self) {
        self.selection.select_all(self.len());
    }

    pub fn row_info(&mut self, id: u64) -> Option<Arc<RowInfo>> {
        let engine = &self.engine;
        self.rows
            .entry(id)
            .or_insert_with(|| engine.entry(id).map(|info| Arc::new(RowInfo::new(info))))
            .clone()
    }

    fn take_finished_snippets(&mut self) {
        let generation = self.set.as_ref().map_or(0, |set| set.generation);
        while let Ok(done) = self.done.try_recv() {
            if done.generation == generation {
                self.snippets
                    .insert(done.id, SnippetSlot::Ready(done.snippet));
            }
        }
    }

    fn snippet(&mut self, id: u64) -> Option<&Snippet> {
        let set = self.set.as_ref()?;
        if let std::collections::hash_map::Entry::Vacant(slot) = self.snippets.entry(id) {
            slot.insert(SnippetSlot::Loading);
            let dropped = self.pool.push(SnippetJob {
                generation: set.generation,
                id,
                plan: set.results.plan.clone(),
            });
            if let Some(job) = dropped {
                // It scrolled out of view long ago; ask again if it returns.
                self.snippets.remove(&job.id);
            }
        }
        match self.snippets.get(&id) {
            Some(SnippetSlot::Ready(Some(snippet))) => Some(snippet),
            _ => None,
        }
    }

    /// Draw the table. Returns what the user did.
    pub fn ui(&mut self, ui: &mut Ui, palette: &Palette) -> Vec<RowAction> {
        self.take_finished_snippets();
        let mut actions = Vec::new();
        let Some(set) = self.set.clone() else {
            return actions;
        };
        let total = set.results.hits.len();
        let two_lines = set.results.content_hits > 0;
        let row_height = if two_lines { TWO_LINES } else { ONE_LINE };
        let sort = set.request.sort;
        let reverse = set.request.reverse;
        let match_case = set.request.options.match_case;

        let body_font = FontId::proportional(14.0);
        let small_font = FontId::proportional(12.5);
        let text_color = ui.visuals().text_color();
        let strong_color = ui.visuals().strong_text_color();
        // Snippets may run under the other columns up to the scroll bar.
        let full_right = ui.available_rect_before_wrap().right() - 14.0;
        let modifiers = ui.input(|input| input.modifiers);
        // A row that is dragged with the mouse is on its way out of the
        // window; one that is dragged with a finger moves the list, as
        // everything under a finger does.
        let (button_down, far, finger) = ui.input(|input| {
            let far = input
                .pointer
                .press_origin()
                .zip(input.pointer.latest_pos())
                .is_some_and(|(from, to)| from.distance(to) >= DRAG_DISTANCE);
            (input.pointer.any_down(), far, input.any_touches())
        });
        if !button_down {
            self.drag_begun = false;
        }
        // A list that was flicked goes on by itself for a while, as lists
        // under a finger do, until it has slowed down or is touched again.
        if button_down {
            if !self.finger_on {
                self.finger_speed = 0.0;
            }
        } else {
            self.finger_on = false;
            if self.finger_speed != 0.0 {
                let passed = ui.input(|input| input.stable_dt).min(0.1);
                let (further, speed) = coast(self.finger_speed, passed);
                self.finger_scroll += further;
                self.finger_speed = speed;
                ui.ctx().request_repaint();
            }
        }
        let finger_scroll = std::mem::take(&mut self.finger_scroll);
        let ctx = ui.ctx().clone();
        // Column separators run through the snippet lines: keep them faint.
        let line = &mut ui.visuals_mut().widgets.noninteractive.bg_stroke.color;
        *line = line.gamma_multiply(0.35);

        let mut table = TableBuilder::new(ui)
            .id_salt("results")
            .striped(false)
            .resizable(true)
            .sense(Sense::click_and_drag())
            .cell_layout(Layout::left_to_right(Align::Center))
            .auto_shrink(false)
            .min_scrolled_height(0.0)
            // The widths the columns begin with fit the window as it first
            // comes up, with the preview beside the list.
            .column(Column::initial(280.0).at_least(140.0).clip(true))
            .column(Column::remainder().at_least(120.0).clip(true))
            .column(Column::initial(60.0).at_least(44.0).clip(true))
            .column(Column::initial(84.0).at_least(56.0).clip(true))
            .column(Column::initial(132.0).at_least(80.0).clip(true));
        if let Some(row) = self.scroll_to.take() {
            if row < total {
                table = table.scroll_to_row(row, None);
            }
        }

        table
            .header(HEADER_HEIGHT, |mut header| {
                for (label, key) in [
                    ("Name", SortKey::Name),
                    ("Folder", SortKey::Path),
                    ("Type", SortKey::Type),
                    ("Size", SortKey::Size),
                    ("Modified", SortKey::Modified),
                ] {
                    header.col(|ui| {
                        // The whole cell is the button.
                        let rect = ui.max_rect();
                        let response = ui
                            .interact(rect, ui.scope_id().with(("sort", label)), Sense::click())
                            .on_hover_text(format!("Sort by {}", label.to_lowercase()));
                        let color = if sort == key {
                            strong_color
                        } else if response.hovered() {
                            text_color
                        } else {
                            palette.dim
                        };
                        let text = ui.painter().text(
                            pos2(rect.left() + 4.0, rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            label,
                            FontId::proportional(12.5),
                            color,
                        );
                        if sort == key {
                            let arrow = Rect::from_center_size(
                                pos2(text.right() + 10.0, rect.center().y),
                                egui::vec2(8.0, 8.0),
                            );
                            let symbol = if reverse { Symbol::Down } else { Symbol::Up };
                            icons::paint_symbol(ui.painter(), arrow, symbol, color);
                        }
                        if response.clicked() {
                            actions.push(RowAction::Sort(key));
                        }
                    });
                }
            })
            .body(|mut body| {
                if finger_scroll != 0.0 {
                    body.ui_mut().scroll_with_delta_animation(
                        egui::vec2(0.0, finger_scroll),
                        egui::style::ScrollAnimation::none(),
                    );
                }
                body.rows(row_height, total, |mut row| {
                    let index = row.index();
                    let hit = set.results.hits[index];
                    let info = self.row_info(hit.id);
                    row.set_selected(self.selection.contains(index));
                    let cut = self.cut.contains(&hit.id);
                    // Where the snippet goes; it is painted after all cells
                    // so that it can run underneath the other columns.
                    let mut snippet_at: Option<egui::Pos2> = None;

                    // Name, with the snippet underneath.
                    row.col(|ui| {
                        if cut {
                            ui.set_opacity(CUT_OPACITY);
                        }
                        let cell = ui.max_rect();
                        let line_y = if two_lines {
                            cell.top() + 5.0
                        } else {
                            cell.center().y - 9.0
                        };
                        let Some(info) = &info else {
                            paint_line(
                                ui,
                                cell.left() + 4.0,
                                line_y,
                                cell.width() - 4.0,
                                plain_job("(no longer in the index)", &body_font, palette.faint),
                            );
                            return;
                        };
                        let icon_rect = Rect::from_min_size(
                            pos2(cell.left() + 4.0, line_y + 1.0),
                            egui::vec2(ICON, ICON),
                        );
                        icons::paint_category(ui.painter(), icon_rect, info.info.category);
                        if info.info.online {
                            // Its contents are kept online.
                            icons::paint_online_badge(
                                ui.painter(),
                                icon_rect,
                                palette.online,
                                ui.visuals().panel_fill,
                            );
                        }
                        let text_left = icon_rect.right() + 7.0;
                        let marks = if hit.name_match() {
                            highlight_name(
                                &info.info.name,
                                &set.results.name_terms,
                                &set.results.name_globs,
                                match_case,
                            )
                        } else {
                            Vec::new()
                        };
                        paint_line(
                            ui,
                            text_left,
                            line_y,
                            cell.right() - text_left,
                            highlighted_job(
                                &info.info.name,
                                &marks,
                                &body_font,
                                strong_color,
                                palette,
                            ),
                        );
                        if two_lines && hit.content_match() {
                            snippet_at = Some(pos2(text_left, line_y + 21.0));
                        }
                    });
                    // Folder.
                    row.col(|ui| {
                        if cut {
                            ui.set_opacity(CUT_OPACITY);
                        }
                        if let Some(info) = &info {
                            let cell = ui.max_rect();
                            let line_y = if two_lines {
                                cell.top() + 6.0
                            } else {
                                cell.center().y - 8.0
                            };
                            paint_path(
                                ui,
                                cell.left() + 2.0,
                                line_y,
                                cell.width() - 6.0,
                                &info.folder_text,
                                &small_font,
                                palette.dim,
                            );
                        }
                    });
                    // Type.
                    row.col(|ui| {
                        if cut {
                            ui.set_opacity(CUT_OPACITY);
                        }
                        if let Some(info) = &info {
                            let cell = ui.max_rect();
                            let line_y = if two_lines {
                                cell.top() + 6.0
                            } else {
                                cell.center().y - 8.0
                            };
                            paint_line(
                                ui,
                                cell.left() + 2.0,
                                line_y,
                                cell.width() - 4.0,
                                plain_job(&info.type_text, &small_font, palette.dim),
                            );
                        }
                    });
                    // Size.
                    row.col(|ui| {
                        if cut {
                            ui.set_opacity(CUT_OPACITY);
                        }
                        if let Some(info) = &info {
                            let cell = ui.max_rect();
                            let line_y = if two_lines {
                                cell.top() + 6.0
                            } else {
                                cell.center().y - 8.0
                            };
                            let job = plain_job(&info.size_text, &small_font, palette.dim);
                            let galley = ui.painter().layout_job(job);
                            let x = (cell.right() - 8.0 - galley.size().x).max(cell.left());
                            ui.painter().galley(pos2(x, line_y), galley, text_color);
                        }
                    });
                    // Modified.
                    row.col(|ui| {
                        if cut {
                            ui.set_opacity(CUT_OPACITY);
                        }
                        if let Some(info) = &info {
                            let cell = ui.max_rect();
                            let line_y = if two_lines {
                                cell.top() + 6.0
                            } else {
                                cell.center().y - 8.0
                            };
                            paint_line(
                                ui,
                                cell.left() + 2.0,
                                line_y,
                                cell.width() - 4.0,
                                plain_job(&info.modified_text, &small_font, palette.dim),
                            );
                        }
                        if let Some(origin) = snippet_at {
                            if let Some(snippet) = self.snippet(hit.id) {
                                let mut job = highlighted_job(
                                    &snippet.text,
                                    &snippet.highlights,
                                    &small_font,
                                    palette.dim,
                                    palette,
                                );
                                let wide = Rect::from_x_y_ranges(
                                    origin.x..=full_right.max(origin.x + 40.0),
                                    ui.clip_rect().y_range(),
                                );
                                job.wrap =
                                    egui::text::TextWrapping::truncate_at_width(wide.width());
                                let mut painter =
                                    egui::Painter::new(ui.ctx().clone(), ui.layer_id(), wide);
                                painter.set_opacity(ui.opacity());
                                let galley = painter.layout_job(job);
                                painter.galley(origin, galley, palette.dim);
                            }
                        }
                    });

                    let mut response = row.response();
                    if let Some(info) = &info {
                        response = response.on_hover_text(&info.path);
                    }
                    if response.double_clicked() {
                        self.selection.pick(index, Pick::Only);
                        actions.push(RowAction::Open);
                    } else if response.clicked() {
                        let pick = Pick::of_click(modifiers.command, modifiers.shift);
                        self.selection.pick(index, pick);
                    } else if response.secondary_clicked() {
                        self.selection.pick(index, Pick::Menu);
                        self.menu_of = Some((index, hit.id));
                    }
                    if response.dragged_by(egui::PointerButton::Primary) {
                        if finger {
                            self.finger_scroll += response.drag_delta().y;
                            self.finger_on = true;
                            let speed = ctx.input(|input| input.pointer.velocity().y);
                            self.finger_speed = if speed.abs() < SLOWEST_FLICK {
                                0.0
                            } else {
                                speed.clamp(-FASTEST_FLICK, FASTEST_FLICK)
                            };
                        } else if far && !self.drag_begun {
                            self.drag_begun = true;
                            // What is dragged is what is selected, if the
                            // row is part of it, and the row alone if not:
                            // as a right click has it.
                            self.selection.pick(index, Pick::Menu);
                            actions.push(RowAction::DragOut);
                        }
                    }
                    response.context_menu(|ui| {
                        // The list may have changed under the open menu,
                        // which stays with the place and not with the
                        // entry. A menu about something else than it was
                        // opened for is put away rather than obeyed.
                        if self.menu_of == Some((index, hit.id)) && self.selection.contains(index) {
                            self.row_menu(ui, &ctx, index, info.as_deref(), &mut actions);
                        } else {
                            ui.close();
                        }
                    });
                });
            });
        actions
    }

    /// The menu of a row. It is about everything that is selected, which
    /// the row is part of: the right click saw to that, and the caller that
    /// it is still so.
    fn row_menu(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        index: usize,
        info: Option<&RowInfo>,
        actions: &mut Vec<RowAction>,
    ) {
        ui.set_min_width(230.0);
        let count = self.selection.len().max(1);
        let many = count > 1;
        let item = |ui: &mut Ui,
                    actions: &mut Vec<RowAction>,
                    label: &str,
                    shortcut: Option<String>,
                    action: RowAction| {
            let mut button = egui::Button::new(label);
            if let Some(shortcut) = shortcut {
                button = button.shortcut_text(shortcut);
            }
            if ui.add(button).clicked() {
                actions.push(action);
                ui.close();
            }
        };
        let command = |key: &str| Some(format!("{}+{key}", platform::CMD));
        let counted = |one: &str| {
            if many {
                format!("{one} {count} items")
            } else {
                one.to_string()
            }
        };
        item(
            ui,
            actions,
            &counted("Open"),
            Some("Enter".into()),
            RowAction::Open,
        );
        if let (false, Some(info)) = (many, info) {
            if openwith::LISTS_PROGRAMS {
                ui.menu_button("Open with", |ui| {
                    ui.set_min_width(180.0);
                    match self.programs.for_path(&info.path, ctx) {
                        None => {
                            ui.weak("Looking for programs\u{2026}");
                        }
                        Some([]) => {
                            ui.weak("No program is known for this kind of file");
                        }
                        Some(programs) => {
                            for program in programs {
                                if ui.button(&program.name).clicked() {
                                    actions.push(RowAction::OpenWith(program.clone()));
                                    ui.close();
                                }
                            }
                        }
                    }
                });
            } else if !info.info.is_dir {
                item(
                    ui,
                    actions,
                    "Open with\u{2026}",
                    None,
                    RowAction::ChooseProgram,
                );
            }
        }
        item(
            ui,
            actions,
            platform::SHOW_IN_FOLDER,
            command("Enter"),
            RowAction::Reveal(index),
        );
        // What one result alone is asked: where it is, and its name.
        if let (false, Some(info)) = (many, info) {
            let (folder, label) = if info.info.is_dir {
                (Some(info.path.as_str()), "Search in this folder")
            } else {
                (
                    split_path(&info.path).map(|(folder, _)| folder),
                    "Search in its folder",
                )
            };
            if let Some(folder) = folder {
                item(
                    ui,
                    actions,
                    label,
                    None,
                    RowAction::SearchIn(folder.to_string()),
                );
            }
            item(
                ui,
                actions,
                platform::OPEN_TERMINAL,
                None,
                RowAction::Terminal(index),
            );
        }
        ui.separator();
        item(ui, actions, &counted("Cut"), command("X"), RowAction::Cut);
        item(
            ui,
            actions,
            &counted("Copy"),
            command("C"),
            RowAction::CopyFiles,
        );
        item(
            ui,
            actions,
            if many {
                "Copy full paths"
            } else {
                "Copy full path"
            },
            command("Shift+C"),
            RowAction::CopyPaths,
        );
        item(
            ui,
            actions,
            if many { "Copy names" } else { "Copy name" },
            None,
            RowAction::CopyNames,
        );
        // Where what was cut is to go: into the one folder that is asked,
        // or into the folder of the one file. It is always there to be
        // seen, and can be chosen once something was cut.
        if let (false, Some(info)) = (many, info) {
            let (folder, label) = if info.info.is_dir {
                (Some(info.path.as_str()), "Paste into this folder")
            } else {
                (
                    split_path(&info.path).map(|(folder, _)| folder),
                    "Paste into its folder",
                )
            };
            if let Some(folder) = folder {
                let button = egui::Button::new(label).shortcut_text(format!("{}+V", platform::CMD));
                let waiting = self.cut.len();
                let asked = ui.add_enabled(waiting > 0, button).on_disabled_hover_text(
                    "Cut files or folders first: they are moved to where they are pasted",
                );
                if asked.clicked() {
                    actions.push(RowAction::Paste(folder.to_string()));
                    ui.close();
                }
            }
        }
        // The last move, while it can be taken back: whatever the menu
        // was asked for on, it is about the files that were moved.
        if self.offers_undo {
            item(ui, actions, "Undo move", command("Z"), RowAction::TakeBack);
        }
        ui.separator();
        if !many {
            item(
                ui,
                actions,
                "Rename\u{2026}",
                Some("F2".into()),
                RowAction::Rename,
            );
        }
        let trash = if many {
            format!("{} ({count} items)", platform::MOVE_TO_TRASH)
        } else {
            platform::MOVE_TO_TRASH.to_string()
        };
        item(ui, actions, &trash, None, RowAction::Trash);
        // For a result that should not be one: its folder, out of the
        // index. Offered where it can be done.
        if let (false, Some(info)) = (many, info) {
            let (folder, label) = if info.info.is_dir {
                (Some(info.path.as_str()), "Exclude this folder\u{2026}")
            } else {
                (
                    split_path(&info.path).map(|(folder, _)| folder),
                    "Exclude the folder it is in\u{2026}",
                )
            };
            let can = folder.filter(|folder| {
                !self.engine.is_read_only()
                    && self.engine.config().why_not_excluded(folder).is_none()
            });
            if let Some(folder) = can {
                ui.separator();
                item(
                    ui,
                    actions,
                    label,
                    None,
                    RowAction::Exclude(folder.to_string()),
                );
            }
        }
    }
}

/// The selection `old` of the list `before` in the list `after`: the same
/// entries, where they are now.
fn follow(old: &Selection, before: &[Hit], after: &[Hit]) -> Selection {
    // Nothing moved, as when a file was indexed that the search does not
    // find: the common case while the index is being built.
    if before.len() == after.len() && before.iter().zip(after).all(|(a, b)| a.id == b.id) {
        return old.clone();
    }
    let id_of = |row: usize| before.get(row).map(|hit| hit.id);
    if old.len() > FOLLOW_AT_MOST {
        let main = old.main().and_then(id_of);
        let mut one = Selection::default();
        one.set(main.and_then(|id| after.iter().position(|hit| hit.id == id)));
        return one;
    }
    let wanted: HashSet<u64> = old.rows().filter_map(id_of).collect();
    let mut now: HashMap<u64, usize> = HashMap::with_capacity(wanted.len());
    for (row, hit) in after.iter().enumerate() {
        if wanted.contains(&hit.id) {
            now.insert(hit.id, row);
            if now.len() == wanted.len() {
                break;
            }
        }
    }
    old.moved(|row| id_of(row).and_then(|id| now.get(&id).copied()))
}

fn plain_job(text: &str, font: &FontId, color: Color32) -> LayoutJob {
    LayoutJob::simple_singleline(text.to_string(), font.clone(), color)
}

/// A single-line job with the given byte ranges marked as matches.
pub fn highlighted_job(
    text: &str,
    marks: &[(usize, usize)],
    font: &FontId,
    color: Color32,
    palette: &Palette,
) -> LayoutJob {
    let normal = TextFormat::simple(font.clone(), color);
    let marked = TextFormat {
        background: palette.match_bg,
        ..TextFormat::simple(font.clone(), palette.match_fg)
    };
    let mut job = LayoutJob {
        break_on_newline: false,
        ..Default::default()
    };
    let mut pos = 0;
    for &(start, end) in marks {
        if start < pos || end > text.len() || start >= end {
            continue;
        }
        if !text.is_char_boundary(start) || !text.is_char_boundary(end) {
            continue;
        }
        if start > pos {
            job.append(&text[pos..start], 0.0, normal.clone());
        }
        job.append(&text[start..end], 0.0, marked.clone());
        pos = end;
    }
    if pos < text.len() {
        job.append(&text[pos..], 0.0, normal);
    }
    job
}

/// Paint a path on one line. When it does not fit, the beginning is cut
/// (at a separator where possible) because the end says more.
fn paint_path(ui: &Ui, x: f32, y: f32, width: f32, path: &str, font: &FontId, color: Color32) {
    if width <= 4.0 {
        return;
    }
    let painter = ui.painter();
    let full = painter.layout_job(plain_job(path, font, color));
    if full.size().x <= width {
        painter.galley(pos2(x, y), full, color);
        return;
    }
    // Estimate how many characters fit, then cut at the next separator.
    let chars = path.chars().count();
    let keep = ((width / full.size().x) * chars as f32).floor() as usize;
    let mut keep = keep.saturating_sub(2).max(1);
    loop {
        let skip = chars - keep.min(chars);
        let mut start = path.char_indices().nth(skip).map_or(path.len(), |(i, _)| i);
        if let Some(separator) = path[start..].find(['/', '\\']) {
            // Prefer a clean component boundary when it costs little.
            if separator <= 12 {
                start += separator;
            }
        }
        let text = format!("…{}", &path[start..]);
        let galley = painter.layout_job(plain_job(&text, font, color));
        if galley.size().x <= width || keep <= 1 {
            painter.galley(pos2(x, y), galley, color);
            return;
        }
        keep = keep * 9 / 10;
    }
}

/// Paint one truncated line of text at (`x`, `y`).
fn paint_line(ui: &Ui, x: f32, y: f32, width: f32, mut job: LayoutJob) {
    if width <= 4.0 {
        return;
    }
    job.wrap = egui::text::TextWrapping::truncate_at_width(width);
    let galley = ui.painter().layout_job(job);
    ui.painter()
        .galley(pos2(x, y), galley, ui.visuals().text_color());
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_flicked_list_slows_down_and_stops() {
        for flick in [900.0_f32, -900.0] {
            let (mut speed, mut went, mut frames) = (flick, 0.0, 0);
            while speed != 0.0 {
                let (further, slower) = coast(speed, 1.0 / 60.0);
                assert!(slower.abs() < speed.abs(), "it slows down");
                assert_eq!(further.signum(), flick.signum(), "and keeps its way");
                went += further;
                speed = slower;
                frames += 1;
                assert!(frames < 600, "it stops");
            }
            // As far as anything goes that slows down evenly.
            let whole = flick * flick.abs() / (2.0 * FRICTION);
            assert!(
                (went - whole).abs() < whole.abs() * 0.05,
                "{went} for {whole}"
            );
        }
        assert_eq!(coast(0.0, 0.016), (0.0, 0.0));
    }

    use super::*;

    #[test]
    fn the_type_of_an_entry_is_its_extension() {
        assert_eq!(type_text("Report Final.DOCX", false), "docx");
        assert_eq!(type_text("archive.tar.gz", false), "gz");
        assert_eq!(type_text("Makefile", false), "");
        assert_eq!(type_text(".bashrc", false), "");
        // A folder has none, whatever its name ends in.
        assert_eq!(type_text("backup.old", true), "Folder");
    }

    fn hits(ids: &[u64]) -> Vec<Hit> {
        ids.iter()
            .map(|&id| Hit {
                id,
                score: 0.0,
                flags: anything_core::search::HIT_NAME,
            })
            .collect()
    }

    fn rows(selection: &Selection) -> Vec<usize> {
        selection.rows().collect()
    }

    #[test]
    fn a_selection_stays_with_its_entries_when_the_list_changes() {
        let before = hits(&[10, 20, 30, 40, 50]);
        let mut selection = Selection::default();
        selection.pick(1, Pick::Only);
        selection.pick(3, Pick::Range);
        assert_eq!(rows(&selection), [1, 2, 3]);

        // The same list again: nothing to do.
        let same = follow(&selection, &before, &hits(&[10, 20, 30, 40, 50]));
        assert_eq!(same, selection);

        // A new entry came first, one of the selected ones is gone, and
        // another moved to the end.
        let after = hits(&[5, 10, 40, 50, 20]);
        let followed = follow(&selection, &before, &after);
        assert_eq!(rows(&followed), [2, 4]);
        // The main row was the entry 40, which is now the third.
        assert_eq!(followed.main(), Some(2));

        // None of them is listed any more.
        let none = follow(&selection, &before, &hits(&[1, 2, 3]));
        assert!(none.is_empty());
        assert_eq!(none.main(), None);
        assert!(follow(&selection, &before, &[]).is_empty());
    }

    #[test]
    fn of_a_very_large_selection_the_main_row_is_kept() {
        let ids: Vec<u64> = (0..FOLLOW_AT_MOST as u64 + 10).collect();
        let before = hits(&ids);
        let mut selection = Selection::default();
        selection.select_all(before.len());
        selection.pick(7, Pick::Toggle);
        selection.pick(7, Pick::Toggle);
        assert_eq!(selection.main(), Some(7));
        let mut reversed = ids.clone();
        reversed.reverse();
        let followed = follow(&selection, &before, &hits(&reversed));
        assert_eq!(rows(&followed), [before.len() - 1 - 7]);
    }
}
