//! The main window: search box, results, preview and status bar.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use anything_core::engine::{Engine, Status, WatchStatus};
use anything_core::filters::{self, Filter};
use anything_core::fuzzy::Correction;
use anything_core::ocr;
use anything_core::query::{Now, SearchMode, SearchOptions};
use anything_core::search::{SearchError, SearchRequest, SearchResults, SortKey, Suggestion};
use anything_core::table::split_path;
use anything_core::text::format_count;
use eframe::egui::{self, Align, Align2, FontId, Key, Layout, Modifiers, RichText, TextEdit, Ui};
use serde::{Deserialize, Serialize};

use crate::desktop::{Activation, Command, Desktop};
use crate::dragout::{DragOut, Ended, Feedback};
use crate::i18n::{self, t, tf, Language};
use crate::icons::{self, Symbol};
use crate::openwith::{self, Program};
use crate::platform;
use crate::preview::{PreviewAction, PreviewPane};
use crate::recall::{self, Chosen, Search, Searches};
use crate::results::{format_time, ResultSet, ResultsView, RowAction};
use crate::settings::{self, SettingsDialog, Welcome};
use crate::theme::{self, Palette, ThemeChoice};
use crate::update::{self, News, Updater};
use crate::workers::Latest;

/// Interface state remembered between runs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiState {
    pub theme: ThemeChoice,
    /// The language of the interface; by default the one of the system.
    pub language: Language,
    pub show_preview: bool,
    /// 0 = everything, 1 = names, 2 = contents.
    pub mode: u8,
    pub match_case: bool,
    pub whole_word: bool,
    pub regex: bool,
    /// Try similar words when a search finds nothing.
    pub typo_tolerance: bool,
    /// Preview PDFs and pictures as they look (and not as their text).
    pub preview_pages: bool,
    /// List files that were opened before above others that match as
    /// well, and keep the record that takes.
    pub favor_used: bool,
    /// Remember what was searched for, to offer it again.
    pub remember_searches: bool,
    /// The name of the filter that narrows searches down (see
    /// `anything_core::filters`); empty: none does.
    pub filter: String,
}

impl Default for UiState {
    fn default() -> Self {
        UiState {
            theme: ThemeChoice::System,
            language: Language::System,
            show_preview: true,
            mode: 0,
            match_case: false,
            whole_word: false,
            regex: false,
            typo_tolerance: true,
            preview_pages: true,
            favor_used: true,
            remember_searches: true,
            filter: String::new(),
        }
    }
}

impl UiState {
    fn search_mode(&self) -> SearchMode {
        match self.mode {
            1 => SearchMode::Names,
            2 => SearchMode::Contents,
            _ => SearchMode::All,
        }
    }
}

struct SearchJob {
    generation: u64,
    request: SearchRequest,
    cancel: Arc<AtomicBool>,
    keep_selection: bool,
}

struct SearchDone {
    generation: u64,
    request: SearchRequest,
    keep_selection: bool,
    outcome: Result<SearchResults, String>,
}

/// "Did you mean …?" for one search. It is worked out after the results
/// are on screen, so that it never delays them.
struct Hint {
    /// The search it belongs to.
    request: SearchRequest,
    suggestion: Option<Suggestion>,
}

/// Runs searches off the interface thread; a newer query cancels the one in
/// flight.
struct SearchController {
    worker: Latest<SearchJob>,
    output: Arc<Mutex<Option<SearchDone>>>,
    hint: Arc<Mutex<Option<Hint>>>,
    cancel: Arc<AtomicBool>,
    /// Generation of the most recently submitted search.
    submitted: u64,
    /// Generation of the results on screen.
    shown: u64,
    pending_since: Option<Instant>,
}

impl SearchController {
    fn new(engine: Arc<Engine>, ctx: &egui::Context) -> SearchController {
        let output: Arc<Mutex<Option<SearchDone>>> = Arc::new(Mutex::new(None));
        let hint: Arc<Mutex<Option<Hint>>> = Arc::new(Mutex::new(None));
        let slot = output.clone();
        let hint_slot = hint.clone();
        let ctx = ctx.clone();
        let worker = Latest::spawn("search", move |job: SearchJob| {
            let outcome = match engine.search(&job.request, &job.cancel) {
                Ok(results) => Ok(results),
                Err(SearchError::Cancelled) => return,
                Err(e) => Err(e.to_string()),
            };
            // A search that was corrected needs no suggestion.
            let found = match &outcome {
                Ok(results) if results.corrections.is_empty() => Some(results.hits.len()),
                _ => None,
            };
            *slot.lock().unwrap() = Some(SearchDone {
                generation: job.generation,
                request: job.request.clone(),
                keep_selection: job.keep_selection,
                outcome,
            });
            ctx.request_repaint();
            let suggestion =
                found.and_then(|found| engine.suggest(&job.request, found, &job.cancel));
            if !job.cancel.load(Ordering::Relaxed) {
                *hint_slot.lock().unwrap() = Some(Hint {
                    request: job.request,
                    suggestion,
                });
                ctx.request_repaint();
            }
        });
        SearchController {
            worker,
            output,
            hint,
            cancel: Arc::new(AtomicBool::new(false)),
            submitted: 0,
            shown: 0,
            pending_since: None,
        }
    }

    fn submit(&mut self, request: SearchRequest, keep_selection: bool) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.submitted += 1;
        if self.pending_since.is_none() {
            self.pending_since = Some(Instant::now());
        }
        self.worker.submit(SearchJob {
            generation: self.submitted,
            request,
            cancel: self.cancel.clone(),
            keep_selection,
        });
    }

    fn take(&mut self) -> Option<SearchDone> {
        let done = self.output.lock().unwrap().take()?;
        if done.generation <= self.shown {
            return None;
        }
        self.shown = done.generation;
        if done.generation == self.submitted {
            self.pending_since = None;
        }
        Some(done)
    }

    fn take_hint(&mut self) -> Option<Hint> {
        self.hint.lock().unwrap().take()
    }

    fn is_pending(&self) -> bool {
        self.pending_since.is_some()
    }
}

struct Toast {
    text: String,
    error: bool,
    since: Instant,
    /// How long it stays.
    lifetime: Duration,
}

/// One entry of the results that something is to be done with.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Item {
    id: u64,
    path: String,
    name: String,
    is_dir: bool,
}

/// Something that is only done once the user has said yes to it.
enum Confirm {
    /// Opening so many files at once that it may not be meant.
    Open(Vec<Item>),
    Trash(Vec<Item>),
    /// Leaving a folder out of the index (the one item).
    Exclude(Vec<Item>),
}

/// A search that has stood this long with results on screen is taken to be
/// one that was meant.
const SETTLED: Duration = Duration::from_millis(2500);
/// More files than this are opened at once only after asking.
const OPEN_WITHOUT_ASKING: usize = 10;
/// Doing something with more files than this at once says nothing about
/// which of them the user is fond of.
const USES_AT_ONCE: usize = 20;
/// Up to so many files are dragged out of the window at once. Each has to
/// be looked at before it goes, and named to whatever takes it, while the
/// window waits.
const DRAGGED_AT_ONCE: usize = 5_000;

/// How a new window comes up.
#[derive(Clone, Debug, Default)]
pub struct Start {
    /// What to search for.
    pub query: Option<String>,
    /// Open the settings.
    pub settings: bool,
    /// Keep the window off the screen until it is asked for: the program
    /// was started to run in the background, on a system where it needs a
    /// window for that (macOS).
    pub hidden: bool,
}

/// Where the window is, as far as the user is concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Presence {
    Shown,
    /// Hidden; the program runs in the background.
    Hidden,
}

/// How long a window that was asked to the front keeps asking for the
/// keyboard: the window system needs a moment to show it first.
const RAISE_FOR: Duration = Duration::from_millis(900);

pub struct AnythingApp {
    engine: Arc<Engine>,
    state: UiState,
    query: String,
    sort: SortKey,
    reverse: bool,
    focus_search: bool,
    select_all: bool,
    search: SearchController,
    /// The suggestion for the results on screen, if it has been worked out.
    hint: Option<Hint>,
    last_error: Option<String>,
    results: ResultsView,
    preview: PreviewPane,
    settings: SettingsDialog,
    welcome: Welcome,
    status: Status,
    status_at: Instant,
    seen_changes: u64,
    last_refresh: Instant,
    toast: Option<Toast>,
    show_problems: bool,
    stop_reloader: Arc<AtomicBool>,
    ctx: egui::Context,
    /// What actions that ran in the background have to say (see `launch`):
    /// a failure, or that it is done.
    reports: (mpsc::Sender<Report>, mpsc::Receiver<Report>),
    /// A question that is on screen.
    confirm: Option<Confirm>,
    /// Files on their way out of the window.
    dragout: DragOut,
    /// The user began to drag the selected results this frame.
    drag_wanted: bool,
    /// What is being dragged.
    dragged: Vec<Item>,
    /// The recent and the saved searches, and the list of them under the
    /// search box.
    searches: Searches,
    recall: recall::List,
    /// The filters to choose from next to the search box.
    filters: Vec<Filter>,
    /// Where the search box is on screen.
    search_box: Option<egui::Rect>,
    /// When the search was last changed, and whether it has been
    /// remembered since.
    query_changed: Instant,
    query_noted: bool,
    /// The user's attention is on the results (they moved through them or
    /// clicked one) and not on the text of the search, although the
    /// keyboard stays in the search box so that typing goes on searching.
    /// Ctrl+A then means all results, and not all of the text.
    in_list: bool,
    desktop: Desktop,
    presence: Presence,
    /// The window system can hide this window and show it again. If not,
    /// going to the background closes the window instead.
    can_hide: bool,
    /// The window's X11 id, when it is an X11 window.
    x11_window: Option<u32>,
    /// The window was asked to the front and does not have the keyboard yet.
    raise: Option<(Instant, Activation)>,
    /// The window is new and is to go off the screen at once.
    hide_at_start: bool,
    /// The "what should closing do?" question is on screen.
    asking_about_closing: bool,
    /// The answer to "start when I sign in?" in that question.
    closing_start_at_login: bool,
    updater: Updater,
}

const SEARCH_BOX: &str = "anything-search-box";
/// What the list of filters says while no filter is on.
const NO_FILTER: &str = "Everything";
/// So many letters of what a filter lets through are shown in the list.
const FILTER_SHOWN: usize = 30;
/// Minimum time between automatic refreshes of the results while the index
/// is changing.
const REFRESH_INTERVAL: Duration = Duration::from_millis(900);

impl AnythingApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        engine: Arc<Engine>,
        desktop: Desktop,
        updater: Updater,
        start: Start,
    ) -> Self {
        let ctx = &cc.egui_ctx;
        let query = start.query;
        desktop.attach(ctx);
        #[cfg(target_os = "macos")]
        {
            desktop.adopt_window(cc);
            if start.hidden {
                desktop.conceal_window();
            }
        }
        theme::install(ctx);
        let mut state: UiState = cc
            .storage
            .and_then(|storage| eframe::get_value(storage, eframe::APP_KEY))
            .unwrap_or_default();
        state.theme.apply(ctx);
        // Before anything is drawn: every label asks for its language.
        i18n::set(state.language);
        let filters = filters::load(&engine.paths().filters_file());
        // A search that was handed over is a search of everything; so is
        // one under a filter that is no more.
        if query.is_some() || filters::find(&filters, &state.filter).is_none() {
            state.filter.clear();
        }

        let stop_reloader = Arc::new(AtomicBool::new(false));
        if engine.is_read_only() {
            spawn_reloader(engine.clone(), ctx.clone(), stop_reloader.clone());
        }
        let mut app = AnythingApp {
            state,
            query: query.unwrap_or_default(),
            sort: SortKey::Relevance,
            reverse: false,
            focus_search: true,
            select_all: false,
            search: SearchController::new(engine.clone(), ctx),
            hint: None,
            last_error: None,
            results: ResultsView::new(engine.clone(), ctx),
            preview: PreviewPane::new(engine.clone(), ctx),
            settings: SettingsDialog::new(),
            welcome: Welcome::new(),
            status: engine.status(),
            status_at: Instant::now(),
            seen_changes: engine.change_count(),
            last_refresh: Instant::now(),
            toast: None,
            show_problems: false,
            stop_reloader,
            ctx: ctx.clone(),
            reports: mpsc::channel(),
            confirm: None,
            dragout: DragOut::default(),
            drag_wanted: false,
            dragged: Vec::new(),
            searches: Searches::load(&engine.paths().config_file.with_file_name("searches.json")),
            recall: recall::List::default(),
            filters,
            search_box: None,
            query_changed: Instant::now(),
            query_noted: false,
            in_list: false,
            // A new window may need the same help to get the keyboard as
            // one that is shown again.
            raise: (!start.hidden).then(|| (Instant::now() + RAISE_FOR, desktop.take_activation())),
            hide_at_start: start.hidden,
            desktop,
            presence: if start.hidden {
                Presence::Hidden
            } else {
                Presence::Shown
            },
            can_hide: false,
            x11_window: None,
            asking_about_closing: false,
            closing_start_at_login: false,
            updater,
            engine,
        };
        if start.settings {
            app.settings.open(&app.engine, &app.desktop);
        }
        app.submit_search(false);
        app
    }

    /// Learn what kind of window this is. Cheap; done on every pass because
    /// the window does not exist yet when the application is created.
    fn inspect_window(&mut self, frame: &eframe::Frame) {
        // Where a window cannot say whether it is visible it cannot be
        // hidden either (Wayland).
        self.can_hide = frame
            .winit_window()
            .is_some_and(|window| window.is_visible().is_some());
        self.x11_window = x11_window_id(frame);
    }

    /// A window made for a start in the background leaves the screen
    /// before anybody sees it. The toolkit shows every new window once it
    /// has drawn it; this request is carried out right after that.
    fn hide_new_window(&mut self, ctx: &egui::Context) {
        if std::mem::take(&mut self.hide_at_start) && self.presence == Presence::Hidden {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
    }

    /// Bring the window to the front and put the cursor in the search box.
    fn show_window(&mut self, ctx: &egui::Context, query: Option<String>) {
        let was_hidden = self.presence == Presence::Hidden;
        self.presence = Presence::Shown;
        self.hide_at_start = false;
        self.desktop.come_forward();
        if self.can_hide {
            // Not for windows that cannot be hidden: there is nothing to
            // undo, and Wayland has no way to do it.
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        self.raise = Some((Instant::now() + RAISE_FOR, self.desktop.take_activation()));
        self.focus_search = true;
        self.select_all = true;
        match query {
            Some(query) => {
                // Handed over from outside: a search of everything.
                self.query = query;
                self.state.filter.clear();
                self.submit_search(false);
            }
            // The index moved on while nobody was looking.
            None if was_hidden => {
                self.status = self.engine.status();
                self.results.invalidate_rows();
                self.submit_search(true);
            }
            None => {}
        }
        ctx.request_repaint();
    }

    /// Go to the background: the window disappears, the program stays.
    fn hide_window(&mut self, ctx: &egui::Context) {
        self.raise = None;
        if self.can_hide {
            self.presence = Presence::Hidden;
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.desktop.step_back();
        } else {
            // The window closes for real; `main` opens a new one when the
            // window is asked for again.
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// Requests from the tray icon, the shortcut and other instances.
    fn handle_commands(&mut self, ctx: &egui::Context) {
        while let Some(command) = self.desktop.next() {
            match command {
                Command::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                Command::Show { query } => self.show_window(ctx, query),
                Command::Settings => {
                    self.show_window(ctx, None);
                    if !self.settings.is_open() {
                        self.settings.open(&self.engine, &self.desktop);
                    }
                }
                // The shortcut in use, pressed while a new one is asked for.
                Command::Toggle if self.settings.is_recording() => self.settings.keep_shortcut(),
                Command::Toggle => {
                    let focused = ctx.input(|input| input.viewport().focused) == Some(true);
                    if self.presence == Presence::Shown && focused {
                        self.hide_window(ctx);
                    } else {
                        self.show_window(ctx, None);
                    }
                }
            }
        }
    }

    /// The window's close button: quit, or keep running in the background.
    fn handle_close(&mut self, ctx: &egui::Context) {
        if !ctx.input(|input| input.viewport().close_requested()) || self.desktop.quitting() {
            return;
        }
        let prefs = self.desktop.prefs();
        if !prefs.asked_about_closing {
            // Nobody should have to guess where the window went, or why
            // the program is still there: ask once.
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.asking_about_closing = true;
        } else if !prefs.keep_running {
            self.desktop.set_quitting();
        } else if self.can_hide {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.hide_window(ctx);
        }
        // Otherwise the window closes and the program stays.
    }

    /// Keep asking for the keyboard until the window has it.
    fn keep_raising(&mut self, ctx: &egui::Context) {
        let Some((until, activation)) = &self.raise else {
            return;
        };
        let focused = ctx.input(|input| input.viewport().focused) == Some(true);
        if focused || Instant::now() >= *until || self.presence == Presence::Hidden {
            self.raise = None;
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        self.desktop.raise(self.x11_window, activation);
        ctx.request_repaint_after(Duration::from_millis(80));
    }

    fn request(&self) -> SearchRequest {
        // Without a query there is no "best match": list recent files first.
        let (sort, reverse) = if self.sort == SortKey::Relevance && self.query.trim().is_empty() {
            (SortKey::Modified, true)
        } else {
            (self.sort, self.reverse)
        };
        SearchRequest {
            text: self.query.clone(),
            filter: self
                .filter()
                .map(|filter| filter.search.clone())
                .unwrap_or_default(),
            options: SearchOptions {
                mode: self.state.search_mode(),
                match_case: self.state.match_case,
                whole_word: self.state.whole_word,
                regex: self.state.regex,
                no_fuzzy: !self.state.typo_tolerance,
                favor_used: self.state.favor_used,
            },
            sort,
            reverse,
        }
    }

    /// The filter that narrows searches down, if one does.
    fn filter(&self) -> Option<&Filter> {
        filters::find(&self.filters, &self.state.filter)
    }

    /// These are the filters from now on.
    fn set_filters(&mut self, filters: Vec<Filter>) {
        let before = self.request();
        self.filters = filters;
        // By its name as it is written now; none, if it is gone.
        self.state.filter = self
            .filter()
            .map(|filter| filter.name.clone())
            .unwrap_or_default();
        if self.request() != before {
            self.submit_search(false);
        }
    }

    /// Does closing the window leave the program running?
    fn goes_to_background(&self) -> bool {
        let prefs = self.desktop.prefs();
        prefs.asked_about_closing && prefs.keep_running
    }

    fn submit_search(&mut self, keep_selection: bool) {
        self.search.submit(self.request(), keep_selection);
        if !keep_selection {
            // Another search than before.
            self.query_changed = Instant::now();
            self.query_noted = false;
            self.in_list = false;
        }
    }

    /// What is being searched for, and how.
    fn current_search(&self) -> Search {
        Search {
            text: self.query.trim().to_string(),
            mode: self.state.mode,
            match_case: self.state.match_case,
            whole_word: self.state.whole_word,
            regex: self.state.regex,
            filter: self
                .filter()
                .map(|filter| filter.name.clone())
                .unwrap_or_default(),
        }
    }

    /// The search on screen is one to offer again later. `firm`: the user
    /// did something with a result of it.
    fn note_search(&mut self, firm: bool) {
        if self.state.remember_searches {
            self.searches.remember(self.current_search(), firm);
            self.query_noted = true;
        }
    }

    /// A search that has stood for a moment with results on screen is one
    /// that was meant.
    fn note_settled_search(&mut self, ctx: &egui::Context) {
        if !self.state.remember_searches || self.query_noted || self.query.trim().is_empty() {
            return;
        }
        // Whether searches are remembered is being decided right now, and
        // may be taken back with Cancel.
        if self.settings.is_open() {
            return;
        }
        let found = !self.search.is_pending()
            && self
                .results
                .set()
                .is_some_and(|set| !set.results.hits.is_empty());
        if !found {
            return;
        }
        match SETTLED.checked_sub(self.query_changed.elapsed()) {
            None => self.note_search(false),
            Some(left) => ctx.request_repaint_after(left),
        }
    }

    /// Search for one of the remembered searches again.
    fn search_again(&mut self, search: Search) {
        self.query = search.text.clone();
        self.state.mode = search.mode;
        self.state.match_case = search.match_case;
        self.state.whole_word = search.whole_word;
        self.state.regex = search.regex;
        // A filter that is no more narrows nothing down.
        self.state.filter = filters::find(&self.filters, &search.filter)
            .map(|filter| filter.name.clone())
            .unwrap_or_default();
        self.focus_search = true;
        self.submit_search(false);
        // Asked for by name: no need to wait and see whether it is meant.
        self.note_search(true);
    }

    /// Keep the search on screen, or no longer.
    fn toggle_saved(&mut self) {
        let search = self.current_search();
        if search.text.is_empty() {
            return;
        }
        let saved = self
            .searches
            .toggle_saved(&search, self.state.remember_searches);
        self.toast(
            if saved {
                t("Search saved")
            } else {
                t("Search no longer saved")
            },
            false,
        );
    }

    fn chosen(&mut self, chosen: Option<Chosen>) {
        match chosen {
            Some(Chosen::Search(search)) => self.search_again(search),
            Some(Chosen::ForgetRecent) => self.searches.forget_recent(),
            None => {}
        }
    }

    fn toast(&mut self, text: impl Into<String>, error: bool) {
        self.toast = Some(Toast {
            text: text.into(),
            error,
            since: Instant::now(),
            lifetime: Duration::from_millis(if error { 5000 } else { 1600 }),
        });
    }

    /// The strip that tells of a new version, and what was asked for in it.
    fn update_notice(&mut self, ui: &mut Ui, palette: &Palette) {
        let view = self.updater.view();
        if let Some(News::Updated(version)) = &view.news {
            self.toast(
                tf("Anything is now version {}", &[&version.to_string()]),
                false,
            );
            if let Some(toast) = &mut self.toast {
                toast.lifetime = Duration::from_millis(5000);
            }
            self.updater.dismiss_news();
        }
        if !update::ui::notice_wanted(&view) {
            return;
        }
        let action = egui::Panel::bottom("update")
            .show(ui, |ui| {
                update::ui::notice(ui, &self.updater, &view, palette)
            })
            .inner;
        self.follow(action);
    }

    /// Do what the user asked for in a notice about new versions.
    fn follow(&mut self, action: Option<update::ui::Action>) {
        if let Some(update::ui::Action::Open(url)) = action {
            self.launch(move || platform::open_link(&url));
        }
    }

    /// Housekeeping at the start of every frame.
    fn poll(&mut self, ctx: &egui::Context) {
        if self.status_at.elapsed() >= Duration::from_millis(200) {
            self.status = self.engine.status();
            self.status_at = Instant::now();
        }
        while let Ok(report) = self.reports.1.try_recv() {
            match report {
                Ok(done) => self.toast(done, false),
                Err(failure) => self.toast(failure, true),
            }
        }
        if let Some(hint) = self.search.take_hint() {
            self.hint = Some(hint);
        }
        if let Some(done) = self.search.take() {
            match done.outcome {
                Ok(results) => {
                    self.last_error = None;
                    self.results.show(
                        Arc::new(ResultSet {
                            generation: done.generation,
                            request: done.request,
                            results,
                        }),
                        done.keep_selection,
                    );
                }
                Err(message) => self.last_error = Some(message),
            }
        }
        self.note_settled_search(ctx);
        // Keep the list current while files are indexed or change on disk.
        let changes = self.engine.change_count();
        if changes != self.seen_changes
            && !self.search.is_pending()
            && self.last_refresh.elapsed() >= REFRESH_INTERVAL
        {
            self.seen_changes = changes;
            self.last_refresh = Instant::now();
            self.results.invalidate_rows();
            self.submit_search(true);
        }
        // Hours of text recognition need no more than a glance now and then.
        let indexing =
            self.status.busy && (self.status.scanning.is_some() || self.status.content_pending > 0);
        ctx.request_repaint_after(if indexing || changes != self.seen_changes {
            Duration::from_millis(250)
        } else {
            Duration::from_secs(1)
        });
    }

    /// The entry of a row; `None` if it is no longer in the index.
    fn item_of_row(&mut self, row: usize) -> Option<Item> {
        let id = self.results.id_at(row)?;
        let info = self.results.row_info(id)?;
        Some(Item {
            id,
            path: info.path.clone(),
            name: info.info.name.clone(),
            is_dir: info.info.is_dir,
        })
    }

    /// The entries that a command is about: the selected ones, or the top
    /// hit when none is selected.
    fn targets(&mut self) -> Vec<Item> {
        let mut rows = self.results.selected_rows();
        if rows.is_empty() && self.results.len() > 0 {
            rows.push(0);
        }
        rows.into_iter()
            .filter_map(|row| self.item_of_row(row))
            .collect()
    }

    /// Starting another program can take a moment, so it happens off the UI
    /// thread; a failure is shown when it arrives (see `poll`).
    fn launch(&self, action: impl FnOnce() -> Result<(), String> + Send + 'static) {
        self.launch_reporting(move || match action() {
            Ok(()) => None,
            Err(failure) => Some(Err(failure)),
        });
    }

    /// As `launch`, for an action that may also have something to say when
    /// it went well.
    fn launch_reporting(&self, action: impl FnOnce() -> Option<Report> + Send + 'static) {
        let reports = self.reports.0.clone();
        let ctx = self.ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("launch".into())
            .spawn(move || {
                if let Some(report) = action() {
                    let _ = reports.send(report);
                    ctx.request_repaint();
                }
            });
        if let Err(e) = spawned {
            log::warn!("cannot start a thread: {e}");
        }
    }

    /// The user did something with these entries that shows they were the
    /// ones looked for. Remembered for the order of later results, unless
    /// that is switched off.
    fn used(&self, items: &[Item]) {
        if !self.state.favor_used || items.is_empty() || items.len() > USES_AT_ONCE {
            return;
        }
        let ids: Vec<u64> = items.iter().map(|item| item.id).collect();
        let engine = self.engine.clone();
        // Off this thread: the record is written to disk.
        self.launch(move || {
            if let Err(e) = engine.record_use(&ids) {
                log::warn!("cannot remember what was opened: {e}");
            }
            Ok(())
        });
    }

    /// Forget which files were opened.
    fn forget_uses(&self) {
        let engine = self.engine.clone();
        // Off this thread: the index may be busy, and a file is deleted.
        self.launch(move || {
            if let Err(e) = engine.forget_uses() {
                log::warn!("cannot forget what was opened: {e}");
            }
            Ok(())
        });
    }

    /// Open what is selected, after asking if that is a great many files.
    fn open_targets(&mut self) {
        let items = self.targets();
        if items.len() > OPEN_WITHOUT_ASKING {
            self.confirm = Some(Confirm::Open(items));
        } else {
            self.open_items(items);
        }
    }

    fn open_items(&mut self, items: Vec<Item>) {
        if items.is_empty() {
            return;
        }
        self.used(&items);
        self.note_search(true);
        // A document that is being previewed opens where the preview is.
        let page = match items.as_slice() {
            [one] if self.state.show_preview => self.preview.page_to_open(one.id),
            _ => None,
        };
        self.launch(move || {
            let mut failure = None;
            for item in &items {
                let opened = match page {
                    Some(page) => platform::open_at_page(&item.path, page),
                    None => platform::open_path(&item.path),
                };
                if let Err(e) = opened {
                    failure.get_or_insert(e);
                }
            }
            failure.map_or(Ok(()), Err)
        });
    }

    fn open_with(&mut self, program: Program) {
        let Some(item) = self.targets().into_iter().next() else {
            return;
        };
        self.used(std::slice::from_ref(&item));
        self.note_search(true);
        self.launch(move || openwith::open_with(&program, &item.path));
    }

    fn choose_program(&mut self) {
        let Some(item) = self.targets().into_iter().next() else {
            return;
        };
        self.used(std::slice::from_ref(&item));
        self.note_search(true);
        self.launch(move || openwith::choose_program(&item.path));
    }

    fn reveal_row(&mut self, row: usize) {
        if let Some(item) = self.item_of_row(row) {
            self.used(std::slice::from_ref(&item));
            self.note_search(true);
            self.launch(move || platform::reveal_path(&item.path));
        }
    }

    /// The full paths of what is selected, one to a line.
    fn copy_paths(&mut self, ctx: &egui::Context) {
        let items = self.targets();
        if items.is_empty() {
            return;
        }
        let paths: Vec<&str> = items.iter().map(|item| item.path.as_str()).collect();
        ctx.copy_text(paths.join("\n"));
        self.note_search(true);
        self.toast(
            match items.len() {
                1 => t("Path copied").to_string(),
                count => tf("{} paths copied", &[&format_count(count as u64)]),
            },
            false,
        );
    }

    fn copy_names(&mut self, ctx: &egui::Context) {
        let items = self.targets();
        if items.is_empty() {
            return;
        }
        let names: Vec<&str> = items.iter().map(|item| item.name.as_str()).collect();
        ctx.copy_text(names.join("\n"));
        self.note_search(true);
        self.toast(
            match items.len() {
                1 => t("Name copied").to_string(),
                count => tf("{} names copied", &[&format_count(count as u64)]),
            },
            false,
        );
    }

    /// The files themselves, for pasting into a folder, a letter, a chat.
    fn copy_files(&mut self) {
        let items = self.targets();
        if items.is_empty() {
            return;
        }
        self.note_search(true);
        let record =
            (self.state.favor_used && items.len() <= USES_AT_ONCE).then(|| self.engine.clone());
        // Off this thread: each file is looked at, and there may be many.
        self.launch_reporting(move || {
            let paths: Vec<String> = items.iter().map(|item| item.path.clone()).collect();
            let copied = match platform::copy_files(&paths) {
                Ok(copied) => copied,
                Err(failure) => return Some(Err(failure)),
            };
            if let Some(engine) = record {
                let ids: Vec<u64> = items.iter().map(|item| item.id).collect();
                if let Err(e) = engine.record_use(&ids) {
                    log::warn!("cannot remember what was copied: {e}");
                }
            }
            let mut text = match (copied, items.as_slice()) {
                (1, [one]) => tf("{} copied", &[&one.name]),
                _ => tf("{} copied", &[&items_text(copied)]),
            };
            if copied < items.len() {
                text.push_str(&format!(
                    " ({})",
                    tf(
                        "{} no longer exist",
                        &[&format_count((items.len() - copied) as u64)],
                    ),
                ));
            }
            Some(Ok(text))
        });
    }

    /// Files leave the window with the pointer, or are on their way: begin
    /// the drag that was asked for this frame, and show how one that is
    /// under way stands.
    fn drag_out(&mut self, frame: &eframe::Frame, ctx: &egui::Context) {
        if std::mem::take(&mut self.drag_wanted) && !self.dragout.is_dragging() {
            let held = ctx.input(|input| input.pointer.primary_down());
            let chosen = self.results.selected_count();
            if !held {
                // Let go of in the meantime: there is nothing to carry.
            } else if chosen > DRAGGED_AT_ONCE {
                self.toast(
                    tf(
                        "{} are too many to drag at once (up to {})",
                        &[&items_text(chosen), &format_count(DRAGGED_AT_ONCE as u64)],
                    ),
                    true,
                );
            } else {
                // Only what is still there can be dropped anywhere.
                let items: Vec<Item> = self
                    .targets()
                    .into_iter()
                    .filter(|item| std::fs::symlink_metadata(&item.path).is_ok())
                    .collect();
                let paths: Vec<String> = items.iter().map(|item| item.path.clone()).collect();
                if paths.is_empty() {
                    self.toast(t("The file no longer exists"), true);
                } else {
                    match self.dragout.start(frame, ctx, &paths) {
                        Ok(()) => self.dragged = items,
                        Err(failure) => self.toast(failure, true),
                    }
                }
            }
        }
        match self.dragout.feedback() {
            // The pointer is the program's to draw: with a plus over
            // whatever takes the files, barred over what does not, and as
            // a hand that holds something while it is still at home.
            Some(Feedback::Ours { accepted }) => {
                let at_home = ctx
                    .input(|input| input.pointer.latest_pos())
                    .is_some_and(|at| ctx.content_rect().contains(at));
                ctx.set_cursor_icon(match (accepted, at_home) {
                    (true, _) => egui::CursorIcon::Copy,
                    (false, true) => egui::CursorIcon::Grabbing,
                    (false, false) => egui::CursorIcon::NoDrop,
                });
            }
            Some(Feedback::Systems) | None => {}
        }
        if let Some(ended) = self.dragout.poll() {
            let items = std::mem::take(&mut self.dragged);
            if ended == Ended::Dropped {
                // They were what was looked for.
                self.used(&items);
                self.note_search(true);
            }
        }
    }

    /// Ask whether what is selected is to go to the trash.
    fn ask_about_trash(&mut self) {
        let items = self.targets();
        if !items.is_empty() {
            self.confirm = Some(Confirm::Trash(items));
        }
    }

    fn trash_items(&mut self, items: Vec<Item>) {
        self.note_search(true);
        let engine = self.engine.clone();
        self.launch_reporting(move || {
            let paths: Vec<String> = items.iter().map(|item| item.path.clone()).collect();
            let outcome = platform::move_to_trash(&paths);
            // The index hears of it now, and not when the folders are next
            // gone through.
            engine.paths_changed(outcome.moved.iter().map(std::path::PathBuf::from).collect());
            Some(
                match (outcome.moved.len(), outcome.failed, outcome.reason) {
                    (moved, 0, _) => Ok(tf(
                        "{} moved to {}",
                        &[&items_text(moved), t(platform::TRASH)],
                    )),
                    (0, 1, Some(reason)) => Err(reason),
                    (moved, failed, reason) => Err(tf(
                        "{} moved to {}, {} not. {}",
                        &[
                            &items_text(moved),
                            t(platform::TRASH),
                            &format_count(failed as u64),
                            &reason.unwrap_or_default(),
                        ],
                    )),
                },
            )
        });
    }

    fn ask_about_excluding(&mut self, folder: String) {
        let name = split_path(&folder).map_or(folder.as_str(), |(_, name)| name);
        self.confirm = Some(Confirm::Exclude(vec![Item {
            id: 0,
            name: name.to_string(),
            path: folder,
            is_dir: true,
        }]));
    }

    /// Leave a folder out of the index from now on.
    fn exclude_folder(&mut self, folder: String) {
        let engine = self.engine.clone();
        self.launch_reporting(move || {
            Some(match engine.exclude_folder(&folder) {
                Ok(folder) => Ok(tf(
                    "{} is left out of the index",
                    &[&crate::results::shorten_home(&folder)],
                )),
                Err(e) => Err(e.to_string()),
            })
        });
    }

    fn change_sort(&mut self, key: SortKey) {
        // Sizes and dates start with the largest / newest on top.
        let natural_reverse = matches!(key, SortKey::Size | SortKey::Modified);
        if self.sort != key {
            self.sort = key;
            self.reverse = natural_reverse;
        } else if self.reverse == natural_reverse {
            self.reverse = !natural_reverse;
        } else {
            // Third click: back to best matches first.
            self.sort = SortKey::Relevance;
            self.reverse = false;
        }
        self.submit_search(true);
    }

    /// Global keyboard shortcuts. Consumed before any widget sees them.
    fn handle_keys(&mut self, ctx: &egui::Context) {
        if self.settings.is_open() || self.confirm.is_some() {
            return;
        }
        // While files are dragged, the one key that means anything is the
        // one that calls it off.
        if self.dragout.is_dragging() {
            if ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
                self.dragout.cancel();
            }
            return;
        }
        // Another text field (not the search box) is being edited: leave
        // its keys alone.
        let search_box = egui::Id::unique(SEARCH_BOX);
        let focused = ctx.memory(|memory| memory.focused());
        if ctx.text_edit_focused() && focused != Some(search_box) {
            return;
        }
        // A menu that is open has the keys: Escape closes it, and nothing
        // moves or opens behind it.
        if egui::Popup::is_any_open(ctx) {
            return;
        }
        // So has the list of searches; typing puts it away.
        if self.recall.is_open() {
            let chosen = self
                .recall
                .keys(ctx, &mut self.searches, self.state.remember_searches);
            self.chosen(chosen);
            if self.recall.is_open() {
                return;
            }
        }
        // Copying means the text that is marked, if any is: in the preview
        // or, for whoever is not among the results, in the search box.
        // Otherwise it means the files that are selected.
        let query_marked = focused == Some(search_box)
            && TextEdit::load_state(ctx, search_box)
                .and_then(|state| state.cursor.char_range())
                .is_some_and(|range| !range.is_empty());
        let label_marked = ctx
            .plugin_opt::<egui::text_selection::LabelSelectionState>()
            .is_some_and(|labels| labels.lock().has_selection());
        let copies_files = copy_means_files(
            self.results.selected_count(),
            self.in_list,
            query_marked,
            label_marked,
        );
        let command_shift = Modifiers::COMMAND | Modifiers::SHIFT;
        let mut open = false;
        let mut reveal = false;
        let mut copy = false;
        let mut copy_files = false;
        let mut select_all = false;
        let mut escape = false;
        let mut recall = false;
        let mut keep_search = false;
        let mut step_match: Option<bool> = None;
        let mut movement: isize = 0;
        // Shift was held: the selection grows instead of moving.
        let mut extend = false;
        let mut jump: Option<bool> = None;
        ctx.input_mut(|input| {
            // More specific shortcuts first.
            if input.consume_key(command_shift, Key::C) {
                copy = true;
            }
            if copies_files {
                let before = input.events.len();
                input
                    .events
                    .retain(|event| !matches!(event, egui::Event::Copy));
                copy_files = input.events.len() != before;
            }
            // All results, for whoever is among them; all of the text, for
            // whoever is at the text (the search box does that itself).
            if (self.in_list || focused != Some(search_box))
                && input.consume_key(Modifiers::COMMAND, Key::A)
            {
                select_all = true;
            }
            if input.consume_key(Modifiers::COMMAND, Key::Enter) {
                reveal = true;
            } else if input.consume_key(Modifiers::NONE, Key::Enter) {
                open = true;
            }
            if input.consume_key(Modifiers::SHIFT, Key::F3) {
                step_match = Some(false);
            } else if input.consume_key(Modifiers::NONE, Key::F3) {
                step_match = Some(true);
            }
            if input.consume_key(Modifiers::COMMAND, Key::F)
                || input.consume_key(Modifiers::COMMAND, Key::L)
            {
                self.focus_search = true;
                self.select_all = true;
                self.in_list = false;
            }
            if input.consume_key(Modifiers::COMMAND, Key::P) {
                self.state.show_preview = !self.state.show_preview;
            }
            if input.consume_key(Modifiers::COMMAND, Key::Comma) {
                self.settings.open(&self.engine, &self.desktop);
            }
            if input.consume_key(Modifiers::COMMAND, Key::Q) {
                self.desktop.send(Command::Quit);
            }
            if input.consume_key(Modifiers::NONE, Key::F5) {
                self.engine.rescan();
            }
            if input.consume_key(Modifiers::COMMAND, Key::D) {
                keep_search = true;
            }
            // Before the arrow alone, which is taken with Alt held too.
            if input.consume_key(Modifiers::ALT, Key::ArrowDown) {
                recall = true;
            }
            for (key, to_first) in [(Key::Home, true), (Key::End, false)] {
                if input.consume_key(command_shift, key) {
                    jump = Some(to_first);
                    extend = true;
                } else if input.consume_key(Modifiers::COMMAND, key) {
                    jump = Some(to_first);
                }
            }
            for (key, rows) in [
                (Key::ArrowDown, 1),
                (Key::ArrowUp, -1),
                (Key::PageDown, 12),
                (Key::PageUp, -12),
            ] {
                // With Shift first: a key without it is taken whether or
                // not Shift is held.
                let extending = input.count_and_consume_key(Modifiers::SHIFT, key) as isize;
                let moving = input.count_and_consume_key(Modifiers::NONE, key) as isize;
                movement += rows * (extending + moving);
                extend |= extending > 0;
            }
            if input.consume_key(Modifiers::NONE, Key::Escape) {
                escape = true;
            }
        });
        // Up from the search box, as in a terminal: what was searched for
        // before. (If nothing was, up goes to the end of the list.)
        if movement < 0 && !extend && self.results.selected_count() == 0 {
            recall = true;
        }
        if recall
            && self
                .recall
                .open(&self.searches, self.state.remember_searches, ctx)
        {
            movement = 0;
        }
        if keep_search {
            self.toggle_saved();
        }
        if movement != 0 {
            self.results.move_selection(movement, extend);
        }
        if let Some(to_first) = jump {
            self.results.jump(to_first, extend);
        }
        if movement != 0 || jump.is_some() {
            self.in_list = self.results.selected_count() > 0;
        }
        if select_all {
            self.results.select_all();
        }
        if let Some(forward) = step_match {
            self.preview.step_match(forward);
        }
        if open {
            self.open_targets();
        }
        if reveal {
            // One folder window, for the main row.
            if let Some(row) = self
                .results
                .selected()
                .or((self.results.len() > 0).then_some(0))
            {
                self.reveal_row(row);
            }
        }
        if copy {
            self.copy_paths(ctx);
        }
        if copy_files {
            self.copy_files();
        }
        if escape {
            if !self.query.is_empty() {
                self.query.clear();
                self.submit_search(false);
            } else if self.goes_to_background() {
                // Nothing to clear: put the window away, as a launcher does.
                self.hide_window(ctx);
            }
            self.focus_search = true;
        }

        // Typing anywhere goes to the search box.
        if !ctx.text_edit_focused() {
            let typed: String = ctx.input(|input| {
                input
                    .events
                    .iter()
                    .filter_map(|event| match event {
                        egui::Event::Text(text) => Some(text.as_str()),
                        _ => None,
                    })
                    .collect()
            });
            if !typed.is_empty() && !ctx.input(|input| input.modifiers.command) {
                self.query.push_str(&typed);
                self.focus_search = true;
                self.submit_search(false);
            }
        }
    }

    fn search_bar(&mut self, ui: &mut Ui, palette: &Palette) {
        let mut changed = false;
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let side = ui.spacing().interact_size.y;
                if icons::symbol_button(ui, Symbol::Gear, side, true)
                    .on_hover_text(tf("Settings ({}+,)", &[platform::CMD]))
                    .clicked()
                {
                    self.settings.open(&self.engine, &self.desktop);
                }
                ui.toggle_value(&mut self.state.show_preview, t("Preview"))
                    .on_hover_text(tf("Show the preview pane ({}+P)", &[platform::CMD]));
                ui.separator();
                changed |= ui
                    .toggle_value(&mut self.state.regex, ".*")
                    .on_hover_text(t("Regular expression"))
                    .changed();
                changed |= ui
                    .toggle_value(&mut self.state.whole_word, "\u{201C}ab\u{201D}")
                    .on_hover_text(t(
                        "Whole words only (otherwise words match by their beginning)",
                    ))
                    .changed();
                changed |= ui
                    .toggle_value(&mut self.state.match_case, "Aa")
                    .on_hover_text(t("Match case"))
                    .changed();
                ui.separator();
                for (value, label, hint) in [
                    (2u8, t("Contents"), t("Search the text inside files only")),
                    (1u8, t("Names"), t("Search file names and paths only")),
                    (0u8, t("All"), t("Search names and contents")),
                ] {
                    changed |= ui
                        .selectable_value(&mut self.state.mode, value, label)
                        .on_hover_text(hint)
                        .changed();
                }
                ui.separator();
                changed |= self.filter_list(ui, palette);
                if !self.query.is_empty()
                    && icons::symbol_button(ui, Symbol::Close, side - 4.0, false)
                        .on_hover_text(t("Clear (Esc)"))
                        .clicked()
                {
                    self.query.clear();
                    self.focus_search = true;
                    changed = true;
                }
                let remember = self.state.remember_searches;
                if !self.query.trim().is_empty() {
                    let saved = self.searches.is_saved(&self.current_search());
                    let symbol = if saved {
                        Symbol::StarFilled
                    } else {
                        Symbol::Star
                    };
                    if icons::symbol_button(ui, symbol, side - 4.0, false)
                        .on_hover_text(format!(
                            "{} ({}+D)",
                            if saved {
                                t("No longer keep this search")
                            } else {
                                t("Keep this search")
                            },
                            platform::CMD
                        ))
                        .clicked()
                    {
                        self.toggle_saved();
                        self.focus_search = true;
                    }
                }
                if !recall::List::lines(&self.searches, remember).is_empty()
                    && icons::symbol_button(ui, Symbol::Clock, side - 4.0, false)
                        .on_hover_text(t("Recent and saved searches (Up, or Alt+Down)"))
                        .clicked()
                {
                    if self.recall.is_open() {
                        self.recall.close();
                    } else {
                        self.recall.open(&self.searches, remember, ui.ctx());
                    }
                    self.focus_search = true;
                }
                let id = egui::Id::unique(SEARCH_BOX);
                let edit = TextEdit::singleline(&mut self.query)
                    .id(id)
                    .hint_text(t("Search file names and contents…"))
                    .font(FontId::proportional(16.0))
                    .margin(egui::Margin::symmetric(10, 7))
                    .desired_width(f32::INFINITY);
                let output = edit.show(ui);
                self.search_box = Some(output.response.response.rect);
                if output.response.response.changed() {
                    changed = true;
                }
                if output.response.response.clicked() {
                    self.in_list = false;
                }
                if std::mem::take(&mut self.focus_search) {
                    output.response.response.request_focus();
                    let mut state = output.state.clone();
                    let end = egui::text::CCursor::new(self.query.chars().count());
                    let start = if std::mem::take(&mut self.select_all) {
                        egui::text::CCursor::new(0)
                    } else {
                        end
                    };
                    state
                        .cursor
                        .set_char_range(Some(egui::text::CCursorRange::two(start, end)));
                    state.store(ui.ctx(), id);
                }
            });
        });
        ui.add_space(8.0);
        if changed {
            self.submit_search(false);
        }
    }

    /// The list of filters next to the search box. Returns whether another
    /// filter was chosen.
    fn filter_list(&mut self, ui: &mut Ui, palette: &Palette) -> bool {
        let chosen = self.filter().map(|filter| filter.name.clone());
        let mut choose: Option<String> = None;
        let mut edit = false;
        // A filter that is on is easy to forget: the list then looks like
        // the other buttons that are on.
        let usual = ui.visuals().clone();
        let selected = match &chosen {
            Some(name) => {
                let on = usual.selection;
                let widgets = &mut ui.visuals_mut().widgets;
                for state in [
                    &mut widgets.inactive,
                    &mut widgets.hovered,
                    &mut widgets.active,
                    &mut widgets.open,
                ] {
                    state.weak_bg_fill = on.bg_fill;
                    state.fg_stroke.color = on.stroke.color;
                }
                RichText::new(name).color(on.stroke.color)
            }
            None => RichText::new(t(NO_FILTER)),
        };
        let dim = egui::TextFormat {
            font_id: FontId::monospace(11.5),
            color: palette.dim,
            valign: Align::Center,
            ..Default::default()
        };
        let response = egui::ComboBox::from_id_salt("filter")
            .selected_text(selected)
            .width(104.0)
            .height(420.0)
            .show_ui(ui, |ui| {
                // The list itself looks as lists do.
                *ui.visuals_mut() = usual.clone();
                ui.set_min_width(190.0);
                if ui
                    .selectable_label(chosen.is_none(), t(NO_FILTER))
                    .on_hover_text(t("Search all files and folders"))
                    .clicked()
                {
                    choose = Some(String::new());
                }
                if !self.filters.is_empty() {
                    ui.separator();
                }
                for filter in &self.filters {
                    let on = chosen.as_deref() == Some(filter.name.as_str());
                    // The name, and in small letters what it lets through.
                    let mut line = egui::text::LayoutJob::default();
                    line.append(
                        &filter.name,
                        0.0,
                        egui::TextFormat {
                            font_id: egui::TextStyle::Button.resolve(ui.style()),
                            color: if on {
                                usual.selection.stroke.color
                            } else {
                                usual.widgets.inactive.text_color()
                            },
                            valign: Align::Center,
                            ..Default::default()
                        },
                    );
                    let mut search: String = filter.search.chars().take(FILTER_SHOWN).collect();
                    if search.len() < filter.search.len() {
                        search.push('\u{2026}');
                    }
                    line.append(&search, 12.0, dim.clone());
                    if ui.selectable_label(on, line).clicked() {
                        choose = Some(filter.name.clone());
                    }
                }
                ui.separator();
                if ui
                    .selectable_label(false, t("Edit filters\u{2026}"))
                    .on_hover_text(t("Change these filters, or add your own"))
                    .clicked()
                {
                    edit = true;
                }
            })
            .response;
        *ui.visuals_mut() = usual;
        response.on_hover_text(match self.filter() {
            Some(filter) => tf(
                "The filter \u{201C}{}\u{201D} is on: {}",
                &[&filter.name, &filter.search],
            ),
            None => t("Narrow the search down to a kind of file, or to a folder").to_string(),
        });
        if edit {
            self.settings.open_filters(&self.engine, &self.desktop);
        }
        match choose {
            Some(name) if name != self.state.filter => {
                self.state.filter = name;
                self.focus_search = true;
                true
            }
            Some(_) => {
                self.focus_search = true;
                false
            }
            None => false,
        }
    }

    fn status_bar(&mut self, ui: &mut Ui, palette: &Palette, welcome: bool) {
        let status = self.status.clone();
        ui.add_space(3.0);
        ui.horizontal(|ui| {
            // Left: about the results.
            let slow = self
                .search
                .pending_since
                .is_some_and(|since| since.elapsed() > Duration::from_millis(200));
            if welcome {
                ui.label(small(
                    concat!("Anything ", env!("CARGO_PKG_VERSION")),
                    palette.faint,
                ));
            } else if slow {
                ui.spinner();
                ui.label(small(t("Searching…"), palette.dim));
            } else if let Some(error) = &self.last_error {
                ui.label(small(error, palette.error));
            } else if let Some(set) = self.results.set() {
                let results = &set.results;
                let mut text = tf(
                    if results.hits.len() == 1 {
                        "{} result"
                    } else {
                        "{} results"
                    },
                    &[&format_count(results.hits.len() as u64)],
                );
                if self.results.selected_count() > 1 {
                    text.push_str("  \u{B7}  ");
                    text.push_str(&tf(
                        "{} selected",
                        &[&format_count(self.results.selected_count() as u64)],
                    ));
                }
                if results.content_hits > 0 && !set.request.text.trim().is_empty() {
                    text.push_str("  ·  ");
                    text.push_str(&tf(
                        "{} by name, {} by content",
                        &[
                            &format_count(results.name_hits as u64),
                            &format_count(results.content_hits as u64),
                        ],
                    ));
                }
                text.push_str(&format!(
                    "  ·  {:.1} ms",
                    results.elapsed.as_secs_f64() * 1000.0
                ));
                ui.label(small(&text, palette.dim));
                for warning in &results.warnings {
                    ui.label(small(warning, palette.warning));
                }
            }

            // Right: about the index.
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if status.read_only {
                    ui.label(small(
                        t("Read-only: another Anything keeps the index up to date"),
                        palette.warning,
                    ));
                    return;
                }
                let total = status.content_pending + status.content_indexed + status.content_failed;
                if let Some(root) = &status.scanning {
                    ui.spinner();
                    let what = if status.scanning_cloud {
                        t("Listing cloud folders in")
                    } else {
                        t("Scanning")
                    };
                    let label = ui.label(small(
                        &format!(
                            "{what} {root}  ·  {}",
                            tf("{} entries", &[&format_count(status.scanned_entries)]),
                        ),
                        palette.dim,
                    ));
                    if status.scanning_cloud {
                        label.on_hover_text(t(
                            "Everything on this computer is listed already. A cloud drive                              that is mounted answers one folder at a time, over the network,                              so listing it takes as long as the drive takes; its files join                              the results as they are listed.",
                        ));
                    }
                } else if status.content_pending > 0 {
                    let done = total - status.content_pending;
                    ui.add(
                        egui::ProgressBar::new(done as f32 / total.max(1) as f32)
                            .desired_width(120.0)
                            .desired_height(8.0),
                    );
                    let mut text = tf(
                        "Reading contents  {} / {}",
                        &[&format_count(done as u64), &format_count(total as u64)],
                    );
                    if let Some(file) = &status.current_file {
                        let mut name: String = file.chars().take(40).collect();
                        if name.len() < file.len() {
                            name.push('…');
                        }
                        text.push_str(&format!("  ·  {name}"));
                    }
                    ui.label(small(&text, palette.dim));
                } else if status.ocr.reading {
                    // Everything else is done; scans are read on the side.
                    ui.spinner();
                    let mut text = String::from(t("Reading scans"));
                    if let Some((file, page, pages)) = &status.ocr.current {
                        let mut name: String = file.chars().take(36).collect();
                        if name.len() < file.len() {
                            name.push('…');
                        }
                        text.push_str(&format!("  ·  {name}"));
                        if *pages > 1 {
                            text.push_str(&format!(
                                " ({})",
                                tf(
                                    "page {} of {}",
                                    &[&page.to_string(), &pages.to_string()],
                                ),
                            ));
                        }
                    }
                    if status.ocr.waiting > 0 {
                        text.push_str("  ·  ");
                        text.push_str(&tf(
                            "{} to go",
                            &[&format_count(status.ocr.waiting as u64)],
                        ));
                    }
                    ui.label(small(&text, palette.dim)).on_hover_text(t(
                        "Text recognition reads scanned documents and pictures in the \
                         background, the newest first. Everything else can be searched \
                         meanwhile, and scans join the results as they are read.",
                    ));
                } else if status.online.reading {
                    // What is on the computer is done; what is kept online
                    // is fetched on the side.
                    ui.spinner();
                    let mut text = String::from(t("Reading files kept online"));
                    if let Some(file) = &status.online.current {
                        let mut name: String = file.chars().take(36).collect();
                        if name.len() < file.len() {
                            name.push('…');
                        }
                        text.push_str(&format!("  ·  {name}"));
                    }
                    let to_go = (status.online.unread + status.online.scans)
                        .saturating_sub(status.online.too_large);
                    if to_go > 0 {
                        text.push_str("  ·  ");
                        text.push_str(&tf("{} to go", &[&format_count(to_go as u64)]));
                    }
                    ui.label(small(&text, palette.dim)).on_hover_text(t(
                        "Files that cloud storage keeps online are fetched one at a time, \
                         read, and given back, the newest first. They take up no space on \
                         this computer afterwards, and join the results as they are read.",
                    ));
                } else {
                    match status.watch {
                        WatchStatus::Active => {
                            let hint = t("The index follows changes on disk as they happen.");
                            ui.label(small(t("live"), palette.good)).on_hover_text(hint);
                            icons::status_light(ui, palette.good, true).on_hover_text(hint);
                        }
                        WatchStatus::Limited => {
                            let hint = if status.rescans_automatically {
                                t("The system's limit on watched folders was reached. \
                                   Changes in some folders are picked up by periodic \
                                   rescans (or press F5).")
                            } else {
                                t("The system's limit on watched folders was reached. \
                                   Changes in some folders are picked up when the \
                                   folders are checked: press F5.")
                            };
                            ui.label(small(t("partly live"), palette.warning))
                                .on_hover_text(hint);
                            icons::status_light(ui, palette.warning, false).on_hover_text(hint);
                        }
                        WatchStatus::Off => {}
                    }
                    // Where looking for changes is left to be asked for,
                    // the one who asks is told when that was last done.
                    if let (false, Some(checked)) =
                        (status.rescans_automatically, status.last_checked)
                    {
                        let now = Now::system().unix_secs;
                        ui.label(small(
                            &format!(
                                "\u{B7}  {}",
                                tf("checked {}", &[&ago(now.saturating_sub(checked))]),
                            ),
                            palette.dim,
                        ))
                        .on_hover_text(tf(
                            "All folders were last checked for changes on {}. They are \
                             checked when you ask: press F5.\n\nSettings \u{2192} Indexing \
                             has them checked at every start instead.",
                            &[&format_time(checked.saturating_mul(1_000_000_000))],
                        ));
                    }
                    let mut text = tf("{} files", &[&format_count(status.entries as u64)]);
                    if status.content_indexed > 0 {
                        text.push_str("  ·  ");
                        text.push_str(&tf(
                            "contents of {} searchable",
                            &[&format_count(status.content_indexed as u64)],
                        ));
                    }
                    ui.label(small(&text, palette.dim));
                }
                if let Some(error) = &status.index_error {
                    ui.label(small(t("Cannot write the index"), palette.warning))
                        .on_hover_text(tf(
                            "The contents of files cannot be saved to the index at the \
                             moment:\n\n{}\n\nAnything tries again by itself. If this \
                             stays, another program may be keeping the files of the index \
                             busy; the log file in the index folder says more.",
                            &[error],
                        ));
                }
                if status.content_failed > 0 {
                    let label = ui
                        .add(
                            egui::Label::new(small(
                                &tf(
                                    "{} without text",
                                    &[&format_count(status.content_failed as u64)],
                                ),
                                palette.faint,
                            ))
                            .sense(egui::Sense::click()),
                        )
                        .on_hover_text(
                            t("Files from which no text could be read. Click for details."),
                        );
                    if label.clicked() {
                        self.show_problems = !self.show_problems;
                    }
                }
                if status.ocr.enabled && status.ocr.reader.is_none() && status.ocr.waiting > 0 {
                    let label = ui
                        .add(
                            egui::Label::new(small(
                                &tf(
                                    "{} scans not read",
                                    &[&format_count(status.ocr.waiting as u64)],
                                ),
                                palette.warning,
                            ))
                            .sense(egui::Sense::click()),
                        )
                        .on_hover_text(tf(
                            "Scanned documents and pictures are found by name only: nothing \
                             on this computer can read them yet.\n\n{}\n\nClick for the settings.",
                            &[ocr::how_to_get_one()],
                        ));
                    if label.clicked() {
                        self.settings.open_indexing(&self.engine, &self.desktop);
                    }
                }
                if let Some(problem) = &status.online.problem {
                    let label = ui
                        .add(
                            egui::Label::new(small(t("Online files not fetched"), palette.warning))
                                .sense(egui::Sense::click()),
                        )
                        .on_hover_text(format!(
                            "{problem}\n\n{}",
                            t("Press F5 to try again. Click for the settings."),
                        ));
                    if label.clicked() {
                        self.settings.open_indexing(&self.engine, &self.desktop);
                    }
                } else if !status.online.enabled && status.online.unread + status.online.scans > 0 {
                    let label = ui
                        .add(
                            egui::Label::new(small(
                                &tf(
                                    "{} online, by name only",
                                    &[&format_count(
                                        (status.online.unread + status.online.scans) as u64,
                                    )],
                                ),
                                palette.faint,
                            ))
                            .sense(egui::Sense::click()),
                        )
                        .on_hover_text(t(
                            "Files that cloud storage keeps online are found by name, not by \
                             what is in them.\n\nAnything can read their contents without \
                             keeping them on this computer: one at a time is fetched, read, \
                             and given back to the cloud. Click for the settings.",
                        ));
                    if label.clicked() {
                        self.settings.open_indexing(&self.engine, &self.desktop);
                    }
                }
                if !status.missing_roots.is_empty() {
                    ui.label(small(
                        &tf(
                            "{} folder(s) unavailable",
                            &[&status.missing_roots.len().to_string()],
                        ),
                        palette.warning,
                    ))
                    .on_hover_text(status.missing_roots.join("\n"));
                }
            });
        });
        ui.add_space(2.0);
    }

    fn central(&mut self, ui: &mut Ui, palette: &Palette) {
        let ctx = ui.ctx().clone();
        let Some(set) = self.results.set().cloned() else {
            ui.centered_and_justified(|ui| {
                ui.spinner();
            });
            return;
        };
        if set.results.hits.is_empty() {
            self.empty_state(ui, &set, palette);
            return;
        }
        corrections_notice(ui, &set.results.corrections, palette);
        let suggestion = self
            .hint
            .as_ref()
            .filter(|hint| hint.request == set.request)
            .and_then(|hint| hint.suggestion.as_ref());
        if let Some(suggestion) = suggestion {
            if suggestion_notice(ui, suggestion, palette) {
                self.query = suggestion.text.clone();
                self.focus_search = true;
                self.submit_search(false);
            }
        }
        let selected = (self.results.selected(), self.results.selected_count());
        let actions = self.results.ui(ui, palette);
        if selected != (self.results.selected(), self.results.selected_count()) {
            // A row was clicked.
            self.in_list = self.results.selected_count() > 0;
        }
        for action in actions {
            match action {
                RowAction::Open => self.open_targets(),
                RowAction::OpenWith(program) => self.open_with(program),
                RowAction::ChooseProgram => self.choose_program(),
                RowAction::Reveal(row) => self.reveal_row(row),
                RowAction::CopyFiles => self.copy_files(),
                RowAction::CopyPaths => self.copy_paths(&ctx),
                RowAction::CopyNames => self.copy_names(&ctx),
                RowAction::Trash => self.ask_about_trash(),
                RowAction::Exclude(folder) => self.ask_about_excluding(folder),
                // (Begun at the end of the frame, where the window is at
                // hand: see `drag_out`.)
                RowAction::DragOut => self.drag_wanted = true,
                RowAction::Sort(key) => self.change_sort(key),
            }
        }
    }

    /// A question about what is selected: opening a great many files, or
    /// moving files to the trash.
    fn confirm_question(&mut self, ctx: &egui::Context, palette: &Palette) {
        let Some(confirm) = &self.confirm else {
            return;
        };
        let (items, heading, yes) = match confirm {
            Confirm::Open(items) => (
                items,
                tf("Open {}?", &[&items_text(items.len())]),
                t("Open").to_string(),
            ),
            Confirm::Trash(items) => (
                items,
                match items.as_slice() {
                    [one] => tf(
                        "Move \u{201C}{}\u{201D} to {}?",
                        &[&one.name, t(platform::TRASH)],
                    ),
                    _ => tf(
                        "Move {} to {}?",
                        &[&items_text(items.len()), t(platform::TRASH)],
                    ),
                },
                t(platform::MOVE_TO_TRASH).to_string(),
            ),
            Confirm::Exclude(items) => (
                items,
                match items.as_slice() {
                    [one] => tf("Exclude \u{201C}{}\u{201D} from the index?", &[&one.name]),
                    _ => t("Exclude from the index?").to_string(),
                },
                t("Exclude").to_string(),
            ),
        };
        let is_trash = matches!(confirm, Confirm::Trash(_));
        let is_exclude = matches!(confirm, Confirm::Exclude(_));
        let mut answer: Option<bool> = None;
        let frame = egui::Frame::popup(&ctx.global_style()).inner_margin(egui::Margin::same(18));
        let modal = egui::Modal::new(egui::Id::unique("confirm")).frame(frame);
        let response = modal.show(ctx, |ui| {
            ui.set_width(460.0_f32.min(ctx.content_rect().width() - 72.0));
            ui.heading(heading);
            ui.add_space(6.0);
            const SHOWN: usize = 8;
            if items.len() > 1 {
                for item in items.iter().take(SHOWN) {
                    ui.add(
                        egui::Label::new(RichText::new(&item.name).color(palette.dim)).truncate(),
                    );
                }
                if items.len() > SHOWN {
                    ui.label(
                        RichText::new(tf(
                            "\u{2026} and {} more",
                            &[&format_count((items.len() - SHOWN) as u64)],
                        ))
                        .color(palette.faint),
                    );
                }
                ui.add_space(6.0);
            } else if let [one] = items.as_slice() {
                ui.add(
                    egui::Label::new(small(&crate::results::shorten_home(&one.path), palette.dim))
                        .truncate(),
                );
                ui.add_space(6.0);
            }
            if is_trash {
                let folders = items.iter().filter(|item| item.is_dir).count();
                if folders > 0 {
                    ui.label(if folders == 1 && items.len() == 1 {
                        t("The folder goes with everything in it.")
                    } else {
                        t("Folders go with everything in them.")
                    });
                }
                ui.label(small(
                    &tf("You can put them back from {}.", &[t(platform::TRASH)]),
                    palette.faint,
                ));
            } else if is_exclude {
                ui.label(t(
                    "Nothing in this folder is indexed or found from then on.",
                ));
                ui.label(small(
                    t(
                        "The files stay where they are. Settings \u{2192} Folders has the \
                       list of excluded folders, to index one again.",
                    ),
                    palette.faint,
                ));
            } else {
                ui.label(small(
                    t("Each opens in the program for its kind of file."),
                    palette.faint,
                ));
            }
            ui.add_space(8.0);
            ui.separator();
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button(&yes).clicked() {
                        answer = Some(true);
                    }
                    if ui.button(t("Cancel")).clicked() {
                        answer = Some(false);
                    }
                });
            });
        });
        if answer.is_none() && response.should_close() {
            answer = Some(false);
        }
        match (answer, self.confirm.take()) {
            (Some(true), Some(Confirm::Open(items))) => self.open_items(items),
            (Some(true), Some(Confirm::Trash(items))) => self.trash_items(items),
            (Some(true), Some(Confirm::Exclude(items))) => {
                if let Some(folder) = items.into_iter().next() {
                    self.exclude_folder(folder.path);
                }
            }
            (Some(_), _) => {}
            // Not answered yet.
            (None, confirm) => self.confirm = confirm,
        }
    }

    fn empty_state(&mut self, ui: &mut Ui, set: &ResultSet, palette: &Palette) {
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() * 0.28).max(10.0));
            let filtered = !set.request.filter.trim().is_empty();
            if set.request.text.trim().is_empty() && !filtered {
                if self.status.busy {
                    ui.spinner();
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(t("Building the index…"))
                            .size(16.0)
                            .color(palette.dim),
                    );
                } else {
                    ui.label(
                        RichText::new(t("The index is empty"))
                            .size(16.0)
                            .color(palette.dim),
                    );
                }
                return;
            }
            ui.label(RichText::new(t("No results")).size(18.0).strong());
            ui.add_space(4.0);
            let mut hints: Vec<&str> = Vec::new();
            let mut everything = false;
            if filtered {
                // The likeliest reason by far, and one click away.
                let name = self.filter().map(|filter| filter.name.clone());
                ui.horizontal(|ui| {
                    // Centred as the lines around it are.
                    let text = match &name {
                        Some(name) => tf("The filter \u{201C}{}\u{201D} is on.", &[name]),
                        None => t("A filter is on.").to_string(),
                    };
                    let button = t("Search everything");
                    let font = egui::TextStyle::Body.resolve(ui.style());
                    let width = |text: &str| {
                        ui.painter()
                            .layout_no_wrap(text.to_string(), font.clone(), palette.dim)
                            .size()
                            .x
                    };
                    let whole = width(&text)
                        + width(button)
                        + ui.spacing().item_spacing.x
                        + 2.0 * ui.spacing().button_padding.x;
                    ui.add_space(((ui.available_width() - whole) / 2.0).max(0.0));
                    ui.label(RichText::new(text).color(palette.dim));
                    everything = ui.button(button).clicked();
                });
                ui.add_space(4.0);
            }
            if everything {
                self.state.filter.clear();
                self.focus_search = true;
                self.submit_search(false);
                return;
            }
            if self.status.busy {
                let on_the_side =
                    self.status.scanning.is_none() && self.status.content_pending == 0;
                hints.push(if on_the_side && self.status.ocr.reading {
                    t("Scanned documents are still being read — more may appear.")
                } else if on_the_side && self.status.online.reading {
                    t("Files that are kept online are still being read — more may appear.")
                } else {
                    t("Indexing is still in progress — more files will appear.")
                });
            }
            match self.state.mode {
                1 => hints.push(t(
                    "Only names are searched. Switch to All to search inside files too.",
                )),
                2 => hints.push(t(
                    "Only contents are searched. Switch to All to search names too.",
                )),
                _ => {}
            }
            if self.state.whole_word || self.state.match_case || self.state.regex {
                hints.push(t(
                    "Match case, whole words or regular expression is switched on.",
                ));
            }
            // What the search cannot mean is why it finds nothing: here,
            // where one looks, and not only in the status bar.
            let warnings = &set.results.warnings;
            for warning in warnings {
                ui.label(RichText::new(warning).color(palette.warning));
            }
            if hints.is_empty() && !filtered && warnings.is_empty() {
                hints.push(t("Try fewer or shorter words."));
            }
            for hint in hints {
                ui.label(RichText::new(hint).color(palette.dim));
            }
        });
    }

    fn problems_window(&mut self, ctx: &egui::Context, palette: &Palette) {
        if !self.show_problems {
            return;
        }
        let mut open = true;
        egui::Window::new(t("Files without text"))
            .open(&mut open)
            .default_size([620.0, 360.0])
            .collapsible(false)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(t(
                        "These files are found by name only: no text could be read from them. \
                         Typical reasons are password protection, damaged files and scans \
                         without legible writing. Pages that text recognition could not \
                         read are listed here too.",
                    ))
                    .color(palette.dim),
                );
                ui.add_space(4.0);
                egui::ScrollArea::vertical()
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        if self.status.recent_errors.is_empty() {
                            ui.label(
                                RichText::new(t("No details recorded in this session."))
                                    .color(palette.faint),
                            );
                        }
                        for (path, reason) in self.status.recent_errors.iter().rev() {
                            ui.add(egui::Label::new(path.as_str()).truncate());
                            ui.label(small(reason, palette.dim));
                            ui.add_space(4.0);
                        }
                    });
            });
        self.show_problems = open;
    }

    /// Asked the first time the window is closed.
    fn closing_question(&mut self, ctx: &egui::Context, palette: &Palette) {
        if !self.asking_about_closing {
            return;
        }
        let mut answer: Option<bool> = None;
        let frame = egui::Frame::popup(&ctx.global_style()).inner_margin(egui::Margin::same(18));
        let modal = egui::Modal::new(egui::Id::unique("closing")).frame(frame);
        let response = modal.show(ctx, |ui| {
            ui.set_width(440.0_f32.min(ctx.content_rect().width() - 72.0));
            ui.heading(t("Keep Anything running?"));
            ui.add_space(6.0);
            ui.label(t(
                "Running in the background, Anything keeps its index up to date \
                 and is there the moment you need it.",
            ));
            ui.add_space(6.0);
            for line in self.ways_back() {
                ui.label(RichText::new(line).color(palette.dim));
            }
            let program = self.desktop.program();
            if program.is_some_and(|program| !program.starts_at_login()) {
                ui.add_space(8.0);
                ui.checkbox(
                    &mut self.closing_start_at_login,
                    t("Also start Anything when I sign in"),
                );
            }
            ui.add_space(10.0);
            ui.label(small(
                t("You can change this in the settings at any time."),
                palette.faint,
            ));
            ui.add_space(8.0);
            ui.separator();
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button(t("Keep running")).clicked() {
                        answer = Some(true);
                    }
                    if ui.button(t("Quit")).clicked() {
                        answer = Some(false);
                    }
                });
            });
        });
        if let Some(keep_running) = answer {
            self.asking_about_closing = false;
            let mut prefs = self.desktop.prefs();
            prefs.asked_about_closing = true;
            prefs.keep_running = keep_running;
            self.desktop.set_prefs(prefs);
            if keep_running {
                if std::mem::take(&mut self.closing_start_at_login) {
                    let started = self
                        .desktop
                        .program()
                        .map_or(Ok(()), |program| program.start_at_login(true));
                    if let Err(e) = started {
                        self.toast(e, true);
                    }
                }
                self.hide_window(ctx);
            } else {
                self.desktop.send(Command::Quit);
            }
        } else if response.should_close() {
            // Dismissed: the window stays, and the question comes again.
            self.asking_about_closing = false;
        }
    }

    /// How to get the window back, for the closing question.
    fn ways_back(&self) -> Vec<String> {
        let mut ways = Vec::new();
        let hotkey = self.desktop.hotkey_state();
        if let crate::desktop::HotkeyState::Active(hotkey) = &hotkey {
            ways.push(tf(
                "Press {} to bring the window back.",
                &[&hotkey.to_string()],
            ));
        }
        if self.desktop.tray_visible() {
            ways.push(if cfg!(target_os = "macos") {
                t("Click the Anything icon in the menu bar, or the one in the Dock.").to_string()
            } else {
                t("Click the Anything icon in the notification area.").to_string()
            });
        }
        if !matches!(hotkey, crate::desktop::HotkeyState::Active(_)) {
            ways.push(t("Start Anything again, as you did the first time.").to_string());
        }
        ways.iter()
            .enumerate()
            .map(|(i, way)| {
                let way = match i {
                    0 => way.clone(),
                    // "Or click …"
                    _ => tf(
                        "Or {}",
                        &[&format!("{}{}", way[..1].to_lowercase(), &way[1..])],
                    ),
                };
                format!("\u{2022}  {way}")
            })
            .collect()
    }

    fn toast_ui(&mut self, ctx: &egui::Context, palette: &Palette) {
        let Some(toast) = &self.toast else {
            return;
        };
        if toast.since.elapsed() >= toast.lifetime {
            self.toast = None;
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(200));
        // An area keeps the width it was first given: one for each text, or
        // a long text is folded into the width of the short one before it.
        let width = (ctx.content_rect().width() - 80.0).clamp(120.0, 640.0);
        egui::Area::new(egui::Id::unique("toast").with(&toast.text))
            .anchor(Align2::CENTER_BOTTOM, [0.0, -44.0])
            .order(egui::Order::Foreground)
            .interactable(false)
            .default_width(width)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_max_width(width);
                    let color = if toast.error {
                        palette.error
                    } else {
                        ui.visuals().text_color()
                    };
                    ui.label(RichText::new(&toast.text).color(color));
                });
            });
    }
}

/// "Did you mean …?" above the results. Returns `true` when the suggested
/// search was clicked.
fn suggestion_notice(ui: &mut Ui, suggestion: &Suggestion, palette: &Palette) -> bool {
    let mut clicked = false;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(6.0);
        ui.label(RichText::new(t("Did you mean ")).color(palette.dim));
        let link = RichText::new(&suggestion.text)
            .strong()
            .color(ui.visuals().hyperlink_color);
        clicked = ui
            .link(link)
            .on_hover_text(t("Search for this instead"))
            .clicked();
        ui.label(RichText::new("?").color(palette.dim));
        ui.label(small(
            &format!(
                "    {} {}",
                format_count(suggestion.hits as u64),
                if suggestion.hits == 1 {
                    "result"
                } else {
                    "results"
                }
            ),
            palette.faint,
        ));
    });
    ui.add_space(2.0);
    ui.separator();
    clicked
}

/// Says which misspelt words were replaced, above the results they found.
fn corrections_notice(ui: &mut Ui, corrections: &[Correction], palette: &Palette) {
    if corrections.is_empty() {
        return;
    }
    let plain = |text: &str| RichText::new(text).color(palette.dim);
    let word = |text: &str| RichText::new(text).strong();
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(6.0);
        for (i, correction) in corrections.iter().enumerate() {
            ui.label(plain(if i == 0 {
                t("Nothing found for ")
            } else {
                t(" and for ")
            }));
            ui.label(word(&correction.typed));
            ui.label(plain(t(" \u{2014} showing ")));
            for (j, used) in correction.used.iter().enumerate() {
                if j > 0 {
                    ui.label(plain(if j + 1 == correction.used.len() {
                        t(" and ")
                    } else {
                        ", "
                    }));
                }
                ui.label(word(used));
            }
        }
        ui.label(plain(".  "));
        ui.label(small(t("Why?"), palette.faint)).on_hover_text(t(
            "The search found nothing as typed, so similar words that do occur were \
             tried instead. Put a word in quotes to search for exactly that word, or \
             switch this off in the settings.",
        ));
    });
    ui.add_space(2.0);
    ui.separator();
}

/// What an action in the background has to say: that it is done, or why
/// it failed.
type Report = Result<String, String>;

/// "3 items", "1 item".
fn items_text(count: usize) -> String {
    if count == 1 {
        t("1 item").to_string()
    } else {
        tf("{} items", &[&format_count(count as u64)])
    }
}

/// Whether the key for copying is about the selected files, and not about
/// text that is marked: marked text of the preview always goes first, that
/// of the search box only for whoever has not gone on to the results.
fn copy_means_files(
    selected: usize,
    in_list: bool,
    query_marked: bool,
    label_marked: bool,
) -> bool {
    selected > 0 && !label_marked && (in_list || !query_marked)
}

/// How long ago something was, for a line that has room for two words:
/// `secs` seconds.
fn ago(secs: i64) -> String {
    const MINUTE: i64 = 60;
    const HOUR: i64 = 60 * MINUTE;
    const DAY: i64 = 24 * HOUR;
    let count =
        |n: i64, one: &str, many: &str| tf(if n == 1 { one } else { many }, &[&n.to_string()]);
    match secs {
        // A clock that was set back, too.
        i64::MIN..MINUTE => t("just now").to_string(),
        MINUTE..HOUR => count(secs / MINUTE, "{} minute ago", "{} minutes ago"),
        HOUR..DAY => count(secs / HOUR, "{} hour ago", "{} hours ago"),
        _ => count(secs / DAY, "{} day ago", "{} days ago"),
    }
}

fn small(text: &str, color: egui::Color32) -> RichText {
    RichText::new(text).size(12.5).color(color)
}

/// In a read-only instance, follow the index that the owning instance keeps
/// writing.
fn spawn_reloader(engine: Arc<Engine>, ctx: egui::Context, stop: Arc<AtomicBool>) {
    let table = engine.paths().table_file();
    let meta = engine.paths().content_dir().join("meta.json");
    let stamp = move || {
        let time = |path: &std::path::Path| std::fs::metadata(path).and_then(|m| m.modified()).ok();
        (time(&table), time(&meta))
    };
    let _ = std::thread::Builder::new()
        .name("reload".into())
        .spawn(move || {
            let mut seen = stamp();
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_secs(2));
                let now = stamp();
                if now != seen {
                    seen = now;
                    if engine.reload().is_ok() {
                        ctx.request_repaint();
                    }
                }
            }
        });
}

/// The window's X11 id, if it is an X11 window.
#[cfg(all(unix, not(target_os = "macos")))]
fn x11_window_id(frame: &eframe::Frame) -> Option<u32> {
    use raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
    match frame.window_handle().ok()?.as_raw() {
        RawWindowHandle::Xlib(handle) => u32::try_from(handle.window).ok(),
        RawWindowHandle::Xcb(handle) => Some(handle.window.get()),
        _ => None,
    }
}

#[cfg(not(all(unix, not(target_os = "macos"))))]
fn x11_window_id(_frame: &eframe::Frame) -> Option<u32> {
    None
}

impl eframe::App for AnythingApp {
    /// Runs before every frame, and also while the window is hidden.
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.inspect_window(frame);
        self.hide_new_window(ctx);
        self.handle_commands(ctx);
        self.handle_close(ctx);
        self.keep_raising(ctx);
        self.dragout.attach(frame);
    }

    /// The system has taken the pointer away to drag files with it, the
    /// button still down, and does not say when it is let go. As far as
    /// the window is concerned it was let go then and there.
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        if self.dragout.take_release() {
            let pos = ctx
                .input(|input| input.pointer.latest_pos())
                .unwrap_or_default();
            raw_input.events.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            });
            raw_input.events.push(egui::Event::PointerGone);
            ctx.request_repaint();
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        if self.presence == Presence::Hidden {
            // The toolkit also runs the interface of a hidden window when
            // something asks for a repaint. There is nobody to show it to,
            // and nothing may ask again: in the background the program
            // sleeps until it is called (see `logic`).
            return;
        }
        let ctx = ui.ctx().clone();
        self.poll(&ctx);
        let palette = Palette::of(ui.visuals());

        let needs_welcome = !self.engine.is_read_only()
            && self.engine.config().roots.is_empty()
            && self.status.entries == 0;
        if !needs_welcome {
            self.handle_keys(&ctx);
        }

        egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui, &palette, needs_welcome));
        self.update_notice(ui, &palette);
        if needs_welcome {
            egui::CentralPanel::default()
                .show(ui, |ui| self.welcome.ui(ui, &self.engine, &palette));
        } else {
            egui::Panel::top("search").show(ui, |ui| self.search_bar(ui, &palette));
            if self.state.show_preview {
                let selected = self
                    .results
                    .selected_id()
                    .and_then(|id| self.results.row_info(id));
                self.preview.show(self.results.set(), selected);
                self.preview.as_pages = self.state.preview_pages;
                let width = ui.available_width();
                egui::Panel::right("preview")
                    .resizable(true)
                    .default_size((width * 0.4).clamp(280.0, 640.0))
                    .min_size(240.0)
                    .show(ui, |ui| {
                        let action = self.preview.ui(ui, &palette);
                        self.state.preview_pages = self.preview.as_pages;
                        if let Some(action) = action {
                            // The preview shows the main row, and its
                            // buttons are about that file alone.
                            if let Some(row) = self.results.selected() {
                                match action {
                                    PreviewAction::Open => {
                                        let item = self.item_of_row(row);
                                        self.open_items(item.into_iter().collect());
                                    }
                                    PreviewAction::Reveal => self.reveal_row(row),
                                    PreviewAction::CopyPath => {
                                        if let Some(item) = self.item_of_row(row) {
                                            ctx.copy_text(item.path);
                                            self.toast(t("Path copied"), false);
                                        }
                                    }
                                }
                            }
                        }
                    });
            }
            egui::CentralPanel::default().show(ui, |ui| self.central(ui, &palette));
            if let Some(search_box) = self.search_box {
                let chosen = self.recall.ui(
                    &ctx,
                    search_box,
                    &mut self.searches,
                    self.state.remember_searches,
                    &palette,
                );
                self.chosen(chosen);
            }
        }

        let status = self.status.clone();
        let (typo_tolerance, favor_used) = (self.state.typo_tolerance, self.state.favor_used);
        let program = settings::Program {
            engine: &self.engine,
            desktop: &self.desktop,
            updater: &self.updater,
            recent_searches: self.searches.recent().len(),
        };
        if self
            .settings
            .ui(&ctx, &program, &status, &mut self.state, &palette)
        {
            // What is no longer wanted is not kept either.
            if !self.state.remember_searches {
                self.searches.forget_recent();
            }
            if !self.state.favor_used {
                self.forget_uses();
            }
            self.toast(t("Settings saved"), false);
        }
        if let Some(filters) = self.settings.take_filters() {
            self.set_filters(filters);
        }
        if self.settings.take_forget_searches() {
            self.searches.forget_recent();
        }
        let link = self.settings.take_link();
        self.follow(link.map(update::ui::Action::Open));
        self.closing_question(&ctx, &palette);
        self.confirm_question(&ctx, &palette);
        if self.state.typo_tolerance != typo_tolerance || self.state.favor_used != favor_used {
            self.submit_search(true);
        }
        self.problems_window(&ctx, &palette);
        self.toast_ui(&ctx, &palette);
        // Last: on Windows this is where the program stands still until
        // the files are dropped.
        self.drag_out(frame, &ctx);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, eframe::APP_KEY, &self.state);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // The index keeps running: whether the program ends is for `main`
        // to decide.
        self.stop_reloader.store(true, Ordering::Relaxed);
        self.desktop.detach();
        // Before the window toolkit lets go of its connection, on which
        // this listens.
        self.dragout.detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn how_long_ago_is_said_in_two_words() {
        assert_eq!(ago(0), "just now");
        assert_eq!(ago(-500), "just now");
        assert_eq!(ago(59), "just now");
        assert_eq!(ago(60), "1 minute ago");
        assert_eq!(ago(59 * 60 + 59), "59 minutes ago");
        assert_eq!(ago(3600), "1 hour ago");
        assert_eq!(ago(23 * 3600 + 3599), "23 hours ago");
        assert_eq!(ago(86_400), "1 day ago");
        assert_eq!(ago(40 * 86_400), "40 days ago");
    }

    #[test]
    fn copying_is_about_marked_text_before_it_is_about_files() {
        // Nothing selected: nothing of ours to copy.
        assert!(!copy_means_files(0, false, false, false));
        assert!(!copy_means_files(0, true, false, false));
        // Files selected and no text marked.
        assert!(copy_means_files(1, false, false, false));
        assert!(copy_means_files(3, true, false, false));
        // Text marked in the search box, and the user still there.
        assert!(!copy_means_files(1, false, true, false));
        // The user went on to the results; the text of the box stayed
        // marked behind them.
        assert!(copy_means_files(1, true, true, false));
        // Text marked in the preview is what the user last pointed at.
        assert!(!copy_means_files(1, true, false, true));
        assert!(!copy_means_files(1, false, true, true));
    }
}
