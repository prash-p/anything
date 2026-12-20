//! The settings dialog and the first-run welcome screen.

use std::sync::mpsc;
use std::sync::Arc;

use anything_core::cloudfolders::{self, CloudFolder};
use anything_core::config::{normalize_excluded_folder, normalize_root, path_is_within, Config};
use anything_core::engine::{Engine, Status};
use anything_core::filters::{self, Filter};
use anything_core::ntfs::FileTableUse;
use anything_core::ocr::{self, Recognizer};
use anything_core::text::{format_count, format_size};
use eframe::egui::{self, RichText, Ui};

use crate::app::UiState;
use crate::desktop::hotkey::Hotkey;
use crate::desktop::{Desktop, HotkeyState, Prefs};
use crate::icons::{self, Symbol};
use crate::platform;
use crate::results::format_time;
use crate::theme::{Palette, ThemeChoice};
use crate::update::{self, Updater};

/// Runs the native folder dialog without blocking the interface.
#[derive(Default)]
pub struct FolderPicker {
    pending: Option<mpsc::Receiver<Option<String>>>,
}

impl FolderPicker {
    pub fn is_open(&self) -> bool {
        self.pending.is_some()
    }

    /// Ask for a folder in a dialog called `title`, which opens on the
    /// folder `start` if one is given.
    pub fn open(&mut self, ctx: &egui::Context, title: &'static str, start: Option<String>) {
        if self.pending.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("folder-dialog".into())
            .spawn(move || {
                let _ = tx.send(platform::pick_folder(title, start.as_deref()));
                ctx.request_repaint();
            });
        if spawned.is_ok() {
            self.pending = Some(rx);
        }
    }

    /// The chosen folder, once the dialog has been answered.
    pub fn poll(&mut self) -> Option<String> {
        let rx = self.pending.as_ref()?;
        match rx.try_recv() {
            Ok(choice) => {
                self.pending = None;
                choice
            }
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.pending = None;
                None
            }
        }
    }
}

/// What the dialog for a folder to index is called, and the one for a
/// folder to leave out.
const CHOOSE_TO_INDEX: &str = "Choose a folder to index";
/// The tick box that goes with adding a folder.
const READ_CONTENTS: &str = "Read file contents";
const READ_CONTENTS_HINT: &str = "Read the text inside the files of the folder, so that they \
     are found by what is in them as well.\n\nWithout this its files are found by name only, \
     and nothing of them is read.";
/// Why the tick box cannot be used, where it cannot.
const NO_CONTENTS_HINT: &str = "No file contents are read at all: \
     Indexing → Index the text inside files is switched off.";

/// The tick box for reading the contents of a folder's files. Where no
/// contents are read at all it shows what the folder is set to, and cannot
/// be changed.
fn read_contents_box(ui: &mut Ui, read: &mut bool, label: &str, at_all: bool) -> egui::Response {
    let response = ui.add_enabled(at_all, egui::Checkbox::new(read, label));
    if at_all {
        response.on_hover_text(READ_CONTENTS_HINT)
    } else {
        response.on_disabled_hover_text(NO_CONTENTS_HINT)
    }
}
const CHOOSE_TO_EXCLUDE: &str = "Choose a folder to exclude";

/// How wide the button is that takes a filter off the list.
const REMOVE_WIDTH: f32 = 78.0;

/// The pages of the settings dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Folders,
    Indexing,
    Filters,
    General,
}

impl Page {
    const ALL: [Page; 4] = [Page::Folders, Page::Indexing, Page::Filters, Page::General];

    fn label(self) -> &'static str {
        match self {
            Page::Folders => "Folders",
            Page::Indexing => "Indexing",
            Page::Filters => "Filters",
            Page::General => "General",
        }
    }
}

/// The settings that take effect while the dialog is open, as they were
/// when it opened: Cancel puts them back.
struct Before {
    theme: ThemeChoice,
    typo_tolerance: bool,
    favor_used: bool,
    remember_searches: bool,
    prefs: Prefs,
    starts_at_login: bool,
    looks_for_updates: bool,
}

/// The parts of the program that the settings are about.
pub struct Program<'a> {
    pub engine: &'a Arc<Engine>,
    pub desktop: &'a Desktop,
    pub updater: &'a Updater,
    /// How many recent searches are remembered.
    pub recent_searches: usize,
}

pub struct SettingsDialog {
    open: bool,
    page: Page,
    draft: Config,
    excludes: String,
    new_root: String,
    /// Are the contents of the files read in the folder that is added
    /// next?
    new_reads_contents: bool,
    /// A folder to leave out, as far as it is typed.
    new_excluded: String,
    error: Option<String>,
    picker: FolderPicker,
    /// The dialog for a folder to leave out.
    exclude_picker: FolderPicker,
    /// Start at the top again each time a page opens.
    scroll_to_top: bool,
    before: Option<Before>,
    starts_at_login: bool,
    /// The next key press becomes the shortcut.
    recording: bool,
    /// Why the last key press could not be the shortcut.
    recording_hint: Option<&'static str>,
    /// What this computer has for reading scans; looked for when the
    /// Indexing page is first shown.
    recognizer: Option<Option<Recognizer>>,
    /// A page that the user asked to see in the browser.
    link: Option<String>,
    /// The folders of cloud storage on this computer; looked for when
    /// the dialog opens.
    cloud_folders: Vec<CloudFolder>,
    /// How many files the record of what was opened holds; counted when
    /// the General page is first shown.
    used: Option<usize>,
    /// The user asked for the recent searches to be forgotten.
    forget_searches: bool,
    /// The filters as they are being changed (see
    /// `anything_core::filters`).
    filters: Vec<Filter>,
    /// The filters as they were saved, until the window has taken them.
    saved_filters: Option<Vec<Filter>>,
    /// Put the keyboard into the name of the last filter: it was just
    /// added.
    name_new_filter: bool,
}

impl SettingsDialog {
    pub fn new() -> SettingsDialog {
        SettingsDialog {
            open: false,
            page: Page::Folders,
            draft: Config::default(),
            excludes: String::new(),
            new_root: String::new(),
            new_reads_contents: true,
            new_excluded: String::new(),
            error: None,
            picker: FolderPicker::default(),
            exclude_picker: FolderPicker::default(),
            scroll_to_top: false,
            before: None,
            starts_at_login: false,
            recording: false,
            recording_hint: None,
            recognizer: None,
            cloud_folders: Vec::new(),
            link: None,
            used: None,
            forget_searches: false,
            filters: Vec::new(),
            saved_filters: None,
            name_new_filter: false,
        }
    }

    /// The filters that were saved in the dialog, to be taken once.
    pub fn take_filters(&mut self) -> Option<Vec<Filter>> {
        self.saved_filters.take()
    }

    /// Whether the recent searches are to be forgotten, asked for in the
    /// dialog; answered once.
    pub fn take_forget_searches(&mut self) -> bool {
        std::mem::take(&mut self.forget_searches)
    }

    /// A page that was asked for in the dialog, to be opened once.
    pub fn take_link(&mut self) -> Option<String> {
        self.link.take()
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Is the dialog waiting for the user to press their new shortcut?
    pub fn is_recording(&self) -> bool {
        self.open && self.recording
    }

    /// The shortcut that is in use was pressed while a new one was asked
    /// for: it stays.
    pub fn keep_shortcut(&mut self) {
        self.recording = false;
        self.recording_hint = None;
    }

    pub fn open(&mut self, engine: &Engine, desktop: &Desktop) {
        self.draft = engine.config();
        self.excludes = self.draft.exclude.join("\n");
        self.new_root.clear();
        self.new_reads_contents = true;
        self.new_excluded.clear();
        self.error = None;
        self.open = true;
        self.page = Page::Folders;
        self.scroll_to_top = true;
        self.before = None;
        self.starts_at_login = desktop
            .program()
            .is_some_and(|program| program.starts_at_login());
        self.recording = false;
        self.recording_hint = None;
        self.recognizer = None;
        self.cloud_folders = cloudfolders::folders();
        self.used = None;
        self.filters = filters::load(&engine.paths().filters_file());
        self.name_new_filter = false;
    }

    /// Open on the filters.
    pub fn open_filters(&mut self, engine: &Engine, desktop: &Desktop) {
        self.open(engine, desktop);
        self.page = Page::Filters;
    }

    /// Open on the settings for what is indexed and how: scanned
    /// documents, files that are kept online.
    pub fn open_indexing(&mut self, engine: &Engine, desktop: &Desktop) {
        self.open(engine, desktop);
        self.page = Page::Indexing;
    }

    /// Put back what took effect while the dialog was open.
    fn restore(
        &mut self,
        ctx: &egui::Context,
        desktop: &Desktop,
        updater: &Updater,
        state: &mut UiState,
    ) {
        let Some(before) = self.before.take() else {
            return;
        };
        if updater.view().automatic != before.looks_for_updates {
            updater.set_automatic(before.looks_for_updates);
        }
        if state.theme != before.theme {
            state.theme = before.theme;
            state.theme.apply(ctx);
        }
        state.typo_tolerance = before.typo_tolerance;
        state.favor_used = before.favor_used;
        state.remember_searches = before.remember_searches;
        desktop.set_prefs(before.prefs);
        if self.starts_at_login != before.starts_at_login {
            if let Some(program) = desktop.program() {
                if let Err(e) = program.start_at_login(before.starts_at_login) {
                    log::warn!("{e}");
                }
            }
        }
    }

    fn add_root(&mut self, path: &str) {
        match normalize_root(path) {
            Ok(root) if !std::path::Path::new(&root).is_dir() => {
                self.error = Some(format!("{root} is not a folder"));
            }
            Ok(root) => {
                // Asked for by name, it is indexed: it cannot be left out
                // as well.
                self.draft.excluded_folders.retain(|folder| *folder != root);
                // A folder that is on the list is read as the list says.
                if !self.draft.roots.contains(&root) {
                    self.draft
                        .set_reads_contents(&root, self.new_reads_contents);
                    self.draft.roots.push(root);
                }
                self.new_root.clear();
                self.error = None;
            }
            Err(e) => self.error = Some(format!("{path}: {e}")),
        }
    }

    /// Put a folder on the list of those that are left out.
    fn exclude_folder(&mut self, path: &str) {
        match normalize_excluded_folder(path) {
            Ok(folder) => match self.draft.why_not_excluded(&folder) {
                Some(why) => self.error = Some(why),
                None => {
                    if !self.draft.excluded_folders.contains(&folder) {
                        self.draft.excluded_folders.push(folder);
                    }
                    self.new_excluded.clear();
                    self.error = None;
                }
            },
            Err(e) => self.error = Some(format!("{path}: {e}")),
        }
    }

    /// Show the dialog if it is open. Returns `true` when settings were saved.
    pub fn ui(
        &mut self,
        ctx: &egui::Context,
        program: &Program,
        status: &Status,
        state: &mut UiState,
        palette: &Palette,
    ) -> bool {
        if !self.open {
            return false;
        }
        let (engine, desktop, updater) = (program.engine, program.desktop, program.updater);
        if self.before.is_none() {
            self.before = Some(Before {
                theme: state.theme,
                typo_tolerance: state.typo_tolerance,
                favor_used: state.favor_used,
                remember_searches: state.remember_searches,
                prefs: desktop.prefs(),
                starts_at_login: self.starts_at_login,
                looks_for_updates: updater.view().automatic,
            });
        }
        if let Some(path) = self.picker.poll() {
            self.add_root(&path);
        }
        if let Some(path) = self.exclude_picker.poll() {
            self.exclude_folder(&path);
        }
        // Before the dialog sees the keys: the shortcut being recorded may
        // well be Escape-like to it.
        let was_recording = self.recording;
        if was_recording {
            self.record_shortcut(ctx, desktop);
        }
        let read_only = engine.is_read_only();
        let mut saved = false;
        let mut close = false;
        let frame = egui::Frame::popup(&ctx.global_style()).inner_margin(egui::Margin::same(18));
        let response = egui::Modal::new(egui::Id::unique("settings"))
            .frame(frame)
            .show(ctx, |ui| {
                ui.set_width(580.0_f32.min(ctx.content_rect().width() - 72.0));
                ui.heading("Settings");
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    for page in Page::ALL {
                        if ui
                            .selectable_label(self.page == page, page.label())
                            .clicked()
                            && self.page != page
                        {
                            self.page = page;
                            self.scroll_to_top = true;
                            self.keep_shortcut();
                        }
                    }
                });
                ui.separator();
                ui.add_space(4.0);
                // The same height for every page, so that the dialog does
                // not jump when the page changes.
                let height = (ctx.content_rect().height() - 250.0).clamp(160.0, 430.0);
                let mut area = egui::ScrollArea::vertical()
                    .id_salt(self.page.label())
                    .min_scrolled_height(height)
                    .max_height(height);
                if std::mem::take(&mut self.scroll_to_top) {
                    area = area.vertical_scroll_offset(0.0);
                }
                area.show(ui, |ui| {
                    ui.set_min_height(height);
                    if read_only && matches!(self.page, Page::Folders | Page::Indexing) {
                        ui.label(
                            RichText::new(
                                "Another running Anything owns the index, so indexing \
                                 settings can only be changed there.",
                            )
                            .color(palette.warning),
                        );
                        ui.add_space(6.0);
                    }
                    match self.page {
                        Page::Folders => {
                            ui.add_enabled_ui(!read_only, |ui| {
                                self.folders_section(ui, ctx, status, palette);
                                ui.add_space(12.0);
                                self.excluded_section(ui, ctx, palette);
                            });
                            ui.add_space(12.0);
                            index_section(ui, engine, status, palette);
                        }
                        Page::Indexing => {
                            ui.add_enabled_ui(!read_only, |ui| {
                                self.options_section(ui, status, palette);
                                ui.add_space(12.0);
                                self.online_section(ui, status, palette);
                                ui.add_space(12.0);
                                self.scans_section(ui, status, palette);
                                ui.add_space(12.0);
                                self.exclusions_section(ui, palette);
                            });
                        }
                        Page::Filters => self.filters_section(ui, palette),
                        Page::General => {
                            self.search_section(ui, program, state, palette);
                            ui.add_space(12.0);
                            appearance_section(ui, ctx, state);
                            ui.add_space(12.0);
                            self.background_section(ui, desktop, palette);
                            ui.add_space(12.0);
                            section_title(ui, "New versions");
                            if let Some(update::ui::Action::Open(url)) =
                                update::ui::settings_section(ui, updater, palette)
                            {
                                self.link = Some(url);
                            }
                        }
                    }
                });
                if let Some(error) = &self.error {
                    ui.add_space(4.0);
                    ui.label(RichText::new(error).color(palette.error));
                }
                ui.add_space(8.0);
                ui.separator();
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(!read_only, egui::Button::new("Rescan now"))
                        .on_hover_text("Check all folders for changes (F5)")
                        .clicked()
                    {
                        engine.rescan();
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Save").clicked() {
                            // What was typed and not added yet is meant.
                            self.error = None;
                            if !read_only && !self.new_root.trim().is_empty() {
                                let pending = self.new_root.clone();
                                self.add_root(&pending);
                            }
                            if !read_only
                                && self.error.is_none()
                                && !self.new_excluded.trim().is_empty()
                            {
                                let pending = self.new_excluded.clone();
                                self.exclude_folder(&pending);
                            }
                            if self.error.is_none() {
                                // The filters are not about the index.
                                let kept = filters::tidy(self.filters.clone());
                                match filters::save(&engine.paths().filters_file(), &kept) {
                                    Ok(()) => self.saved_filters = Some(kept),
                                    Err(e) => {
                                        self.error = Some(format!("Cannot save the filters: {e}"))
                                    }
                                }
                            }
                            if self.error.is_some() {
                                // It is said under the page.
                            } else if read_only {
                                // Only what is not about the index changed.
                                saved = true;
                                close = true;
                            } else {
                                self.draft.exclude = self
                                    .excludes
                                    .lines()
                                    .map(str::trim)
                                    .filter(|line| !line.is_empty())
                                    .map(str::to_string)
                                    .collect();
                                match engine.set_config(self.draft.clone()) {
                                    Ok(()) => {
                                        saved = true;
                                        close = true;
                                    }
                                    Err(e) => {
                                        self.error = Some(format!("Cannot save the settings: {e}"))
                                    }
                                }
                            }
                        }
                        if ui.button("Cancel").clicked() {
                            close = true;
                        }
                    });
                });
            });
        if saved {
            // What took effect on the way stays.
            self.before = None;
        }
        // A key that was recorded as the shortcut, or that ended the
        // recording, is not also a key for the dialog.
        let choosing = self.picker.is_open() || self.exclude_picker.is_open();
        let dismissed = response.should_close() && !choosing && !was_recording;
        if close || dismissed {
            self.restore(ctx, desktop, updater, state);
            self.open = false;
            self.recording = false;
        }
        saved
    }

    /// While a shortcut is being recorded: look at the keys.
    fn record_shortcut(&mut self, ctx: &egui::Context, desktop: &Desktop) {
        let pressed: Vec<(egui::Key, egui::Modifiers)> = ctx.input_mut(|input| {
            let pressed = input
                .events
                .iter()
                .filter_map(|event| match event {
                    egui::Event::Key {
                        key,
                        pressed: true,
                        repeat: false,
                        modifiers,
                        ..
                    } => Some((*key, *modifiers)),
                    _ => None,
                })
                .collect();
            // Nothing else is to act on these keys.
            input
                .events
                .retain(|event| !matches!(event, egui::Event::Key { .. } | egui::Event::Text(_)));
            pressed
        });
        for (key, modifiers) in pressed {
            if key == egui::Key::Escape && modifiers.is_none() {
                self.keep_shortcut();
                return;
            }
            match Hotkey::from_press(key, modifiers) {
                Some(hotkey) => {
                    let mut prefs = desktop.prefs();
                    prefs.hotkey = hotkey.to_string();
                    desktop.set_prefs(prefs);
                    self.keep_shortcut();
                    return;
                }
                None => {
                    self.recording_hint = Some(if cfg!(target_os = "macos") {
                        "Hold Ctrl or Cmd (and Shift or Option, if you like) and press a \
                         letter, a digit, Space or a function key."
                    } else {
                        "Hold Ctrl or Alt (and Shift, if you like) and press a letter, \
                         a digit, Space or a function key."
                    });
                }
            }
        }
    }

    fn background_section(&mut self, ui: &mut Ui, desktop: &Desktop, palette: &Palette) {
        section_title(ui, "In the background");
        let mut prefs = desktop.prefs();
        let mut keep_running = prefs.keep_running && prefs.asked_about_closing;
        if ui
            .checkbox(&mut keep_running, "Keep running when the window is closed")
            .on_hover_text(if cfg!(target_os = "macos") {
                "Anything keeps its index up to date and its window comes back at once. \
                 Use Quit in the menu of its icon in the menu bar, or Cmd+Q, to stop it."
            } else {
                "Anything keeps its index up to date and its window comes back at once. \
                 Use Quit in the menu of its icon, or Ctrl+Q, to stop it."
            })
            .changed()
        {
            prefs.keep_running = keep_running;
            // The question about closing has been answered here.
            prefs.asked_about_closing = true;
            desktop.set_prefs(prefs.clone());
        }
        if let Some(program) = desktop.program() {
            let mut starts = self.starts_at_login;
            if ui
                .checkbox(&mut starts, "Start Anything when I sign in")
                .on_hover_text("It starts without a window and waits in the background.")
                .changed()
            {
                match program.start_at_login(starts) {
                    Ok(()) => {
                        self.starts_at_login = starts;
                        self.error = None;
                    }
                    Err(e) => self.error = Some(e),
                }
            }
        }
        ui.add_space(6.0);
        let hotkey = desktop.hotkey_state();
        if hotkey == HotkeyState::Unavailable {
            ui.label(
                RichText::new(
                    "This desktop does not let programs listen for a shortcut themselves. \
                     To show and hide Anything with a key, add a keyboard shortcut for this \
                     command in your desktop\u{2019}s settings:",
                )
                .color(palette.dim),
            );
            let command = desktop
                .program()
                .map(|program| program.command_line("--toggle"))
                .unwrap_or_else(|| "anything --toggle".to_string());
            ui.horizontal(|ui| {
                if ui.button("Copy").clicked() {
                    ui.ctx().copy_text(command.clone());
                }
                ui.add(egui::Label::new(RichText::new(&command).monospace()).truncate());
            });
            return;
        }
        ui.horizontal(|ui| {
            ui.label("Shortcut to show and hide the window:");
            if self.recording {
                ui.label(RichText::new("Press the new shortcut\u{2026}").strong());
                if ui.button("Cancel").clicked() {
                    self.keep_shortcut();
                }
            } else {
                let current = match &hotkey {
                    HotkeyState::Active(hotkey) | HotkeyState::Taken(hotkey) => hotkey.to_string(),
                    _ => "none".to_string(),
                };
                ui.label(RichText::new(current).strong());
                if ui.button("Change\u{2026}").clicked() {
                    self.recording = true;
                    self.recording_hint = None;
                }
                if !prefs.hotkey.trim().is_empty() && ui.button("Remove").clicked() {
                    prefs.hotkey.clear();
                    desktop.set_prefs(prefs);
                }
            }
        });
        if self.recording {
            let hint = self.recording_hint.unwrap_or(if cfg!(target_os = "macos") {
                "For example Option+Shift+Space or Ctrl+Cmd+F. Esc keeps the current one."
            } else {
                "For example Alt+Shift+Space or Ctrl+Alt+F. Esc keeps the current one."
            });
            ui.label(RichText::new(hint).color(palette.dim).size(12.5));
        } else {
            match &hotkey {
                HotkeyState::Taken(hotkey) => {
                    ui.label(
                        RichText::new(format!(
                            "Another program already uses {hotkey}. Choose a different shortcut."
                        ))
                        .color(palette.warning),
                    );
                }
                HotkeyState::Invalid(problem) => {
                    ui.label(RichText::new(problem).color(palette.warning));
                }
                _ => {}
            }
        }
    }

    fn folders_section(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        status: &Status,
        palette: &Palette,
    ) {
        section_title(ui, "Indexed folders");
        let mut remove = None;
        let mut reading = None;
        let contents_at_all = self.draft.index_contents;
        if self.draft.roots.is_empty() {
            ui.label(RichText::new("No folders yet. Add one below.").color(palette.dim));
        }
        for (i, root) in self.draft.roots.iter().enumerate() {
            ui.horizontal(|ui| {
                if ui
                    .small_button("Remove")
                    .on_hover_text("Stop indexing this folder")
                    .clicked()
                {
                    remove = Some(i);
                }
                let mut read = !self.draft.names_only.contains(root);
                if read_contents_box(ui, &mut read, "Contents", contents_at_all).changed() {
                    reading = Some((i, read));
                }
                let missing = status.missing_roots.contains(root);
                let text = RichText::new(root).color(if missing {
                    palette.warning
                } else {
                    ui.visuals().text_color()
                });
                let label = ui.add(egui::Label::new(text).truncate());
                if missing {
                    label.on_hover_text(
                        "This folder is not available right now. Its index is kept.",
                    );
                }
            });
        }
        if let Some((i, read)) = reading {
            let root = self.draft.roots[i].clone();
            self.draft.set_reads_contents(&root, read);
        }
        if let Some(i) = remove {
            // What was said of it goes with it.
            let root = self.draft.roots.remove(i);
            self.draft.set_reads_contents(&root, true);
        }
        ui.horizontal(|ui| {
            let browse = ui
                .add_enabled(!self.picker.is_open(), egui::Button::new("Add folder…"))
                .clicked();
            if browse {
                self.picker.open(ctx, CHOOSE_TO_INDEX, None);
            }
            let add_typed = ui.button("Add").clicked();
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.new_root)
                    .hint_text("or type a folder path")
                    .desired_width(f32::INFINITY),
            );
            let entered = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (add_typed || entered) && !self.new_root.trim().is_empty() {
                let path = self.new_root.clone();
                self.add_root(&path);
            }
        });
        // Said before the folder is added, so that nothing of it is read
        // that is not wanted.
        ui.horizontal(|ui| {
            read_contents_box(
                ui,
                &mut self.new_reads_contents,
                READ_CONTENTS,
                contents_at_all,
            );
            ui.label(small_note(
                "for the folder you add; without it, its files are found by name only",
                palette.dim,
            ));
        });
        self.cloud_folders_offer(ui, palette);
    }

    /// Cloud storage that none of the indexed folders reaches: on a Mac
    /// it is inside the Library, which is hidden.
    fn cloud_folders_offer(&mut self, ui: &mut Ui, palette: &Palette) {
        let offered: Vec<CloudFolder> = self
            .cloud_folders
            .iter()
            .filter(|folder| {
                folder
                    .path
                    .to_str()
                    .is_some_and(|path| !reaches(&self.draft, path))
            })
            .cloned()
            .collect();
        if offered.is_empty() {
            return;
        }
        ui.add_space(4.0);
        let mut add = None;
        ui.horizontal_wrapped(|ui| {
            ui.label(small_note("Cloud storage on this computer:", palette.dim));
            for folder in &offered {
                let path = folder.path.display().to_string();
                if ui
                    .small_button(format!("Add {}", folder.name))
                    .on_hover_text(format!(
                        "{path}\n\nFiles that are kept online are found by name; \
                         Indexing has a setting for reading their contents as well."
                    ))
                    .clicked()
                {
                    add = Some(path);
                }
            }
        });
        if let Some(path) = add {
            self.add_root(&path);
        }
    }

    /// The folders that are left out of the index, one by one.
    fn excluded_section(&mut self, ui: &mut Ui, ctx: &egui::Context, palette: &Palette) {
        section_title(ui, "Excluded folders");
        ui.label(small_note(
            "Nothing in these folders is indexed, so nothing in them is found.",
            palette.dim,
        ));
        let mut remove = None;
        for (i, folder) in self.draft.excluded_folders.iter().enumerate() {
            ui.horizontal(|ui| {
                if ui
                    .small_button("Remove")
                    .on_hover_text("Index this folder again")
                    .clicked()
                {
                    remove = Some(i);
                }
                // A folder that no indexed folder holds is on the list for
                // nothing, as things are.
                let indexed = self
                    .draft
                    .roots
                    .iter()
                    .any(|root| path_is_within(folder, root));
                let text = RichText::new(folder).color(if indexed {
                    ui.visuals().text_color()
                } else {
                    palette.faint
                });
                let label = ui.add(egui::Label::new(text).truncate());
                if !indexed {
                    label.on_hover_text("This folder is in none of the indexed folders.");
                }
            });
        }
        if let Some(i) = remove {
            self.draft.excluded_folders.remove(i);
        }
        ui.horizontal(|ui| {
            let browse = ui
                .add_enabled(
                    !self.exclude_picker.is_open(),
                    egui::Button::new("Exclude folder…"),
                )
                .clicked();
            if browse {
                // Where there is something to leave out.
                let start = self.draft.roots.first().cloned();
                self.exclude_picker.open(ctx, CHOOSE_TO_EXCLUDE, start);
            }
            let exclude_typed = ui.button("Exclude").clicked();
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.new_excluded)
                    .hint_text("or type a folder path")
                    .desired_width(f32::INFINITY),
            );
            let entered = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (exclude_typed || entered) && !self.new_excluded.trim().is_empty() {
                let path = self.new_excluded.clone();
                self.exclude_folder(&path);
            }
        });
    }

    fn options_section(&mut self, ui: &mut Ui, status: &Status, palette: &Palette) {
        section_title(ui, "What to index");
        ui.checkbox(
            &mut self.draft.index_contents,
            "Index the text inside files",
        )
        .on_hover_text(
            "PDF, Word, Excel, PowerPoint, OpenDocument, RTF, e-books, web pages, \
                 plain text and source code. Without this only names are searchable.",
        );
        ui.add_enabled_ui(self.draft.index_contents, |ui| {
            ui.checkbox(
                &mut self.draft.index_unknown_as_text,
                "Also try files of unknown type as plain text",
            )
            .on_hover_text("Files that turn out to be binary are skipped.");
            ui.horizontal(|ui| {
                ui.label("Skip the contents of files larger than");
                ui.add(
                    egui::DragValue::new(&mut self.draft.max_file_size_mb)
                        .range(1..=4096)
                        .suffix(" MB"),
                );
            });
        });
        ui.checkbox(
            &mut self.draft.index_hidden,
            "Include hidden files and folders",
        );
        ui.checkbox(&mut self.draft.watch, "Update the index as files change")
            .on_hover_text("Changes are picked up within seconds while Anything is running.");
        ui.checkbox(
            &mut self.draft.rescan_automatically,
            "Check all folders for changes at every start, and from time to time",
        )
        .on_hover_text(
            "Anything goes through every indexed folder when it starts, and now and \
             then while it runs, to find what changed while it was not looking. Only \
             files that are new or have changed are read.\n\n\
             Without this the index is taken as it is until you ask: press F5, or \
             Rescan now below. That suits a large or slow drive, and an index that \
             is carried about with its drive. A folder you add is still indexed \
             right away.",
        );
        if !self.draft.rescan_automatically {
            let checked = match status.last_checked {
                Some(secs) => format!(
                    "Folders are checked when you ask (F5). Last checked: {}.",
                    format_time(secs.saturating_mul(1_000_000_000))
                ),
                None => "Folders are checked when you ask (F5).".to_string(),
            };
            ui.label(small_note(&checked, palette.dim));
        }
        if cfg!(windows) {
            self.file_table_option(ui, status, palette);
        }
    }

    /// Windows: taking the list of a drive from its file table.
    fn file_table_option(&mut self, ui: &mut Ui, status: &Status, palette: &Palette) {
        ui.checkbox(
            &mut self.draft.ntfs_fast_scan,
            "List drives from their file table (NTFS)",
        )
        .on_hover_text(
            "Every NTFS drive keeps a table of all its files. Reading that table \
             lists a whole drive in seconds, where going through its folders \
             takes minutes.\n\n\
             Only an administrator may read it. When you add a folder or rescan, \
             Windows therefore asks whether Anything may; say no and the folders \
             are gone through as before. Scans that Anything starts by itself \
             never ask.",
        );
        if !self.draft.ntfs_fast_scan {
            return;
        }
        match &status.file_table {
            FileTableUse::Off => {}
            FileTableUse::Used => {
                ui.label(small_note(
                    "The last scan took its list from the file table.",
                    palette.faint,
                ));
            }
            FileTableUse::Unavailable(why) => {
                ui.label(small_note(
                    &format!("The last scan went through the folders: {why}."),
                    palette.dim,
                ));
            }
        }
    }

    fn exclusions_section(&mut self, ui: &mut Ui, palette: &Palette) {
        section_title(ui, "What to leave out");
        ui.label("Skip files and folders matching (one pattern per line)");
        ui.add(
            egui::TextEdit::multiline(&mut self.excludes)
                .desired_rows(4)
                .desired_width(f32::INFINITY)
                .font(egui::TextStyle::Monospace),
        );
        ui.label(
            RichText::new(
                "A name such as node_modules or *.tmp matches anywhere; \
                 a pattern with a slash such as build/output matches that path. \
                 Single folders are left out under Folders.",
            )
            .color(palette.faint)
            .size(12.0),
        );
    }
}

impl SettingsDialog {
    /// Text recognition for scanned documents and pictures.
    /// Files that cloud storage keeps online.
    fn online_section(&mut self, ui: &mut Ui, status: &Status, palette: &Palette) {
        section_title(ui, "Files kept online");
        let contents = self.draft.index_contents;
        ui.add_enabled_ui(contents, |ui| {
            ui.checkbox(
                &mut self.draft.cloud_read,
                "Read the contents of files that cloud storage keeps online",
            )
            .on_hover_text(
                "OneDrive, Google Drive, iCloud Drive, Dropbox and others can keep \
                 files online to save space on this computer. Such files are always \
                 found by name.\n\n\
                 With this, their contents are searchable too: one file at a time is \
                 fetched, read, and given back to the cloud, so that it takes up no \
                 space here afterwards. What was read stays in the index for as long \
                 as the file does not change. This happens in the background, the \
                 newest files first, and uses the internet connection.",
            );
        });
        let reads = contents && self.draft.cloud_read;
        ui.add_enabled_ui(reads, |ui| {
            ui.horizontal(|ui| {
                ui.label("Leave files online that are larger than");
                ui.add(
                    egui::DragValue::new(&mut self.draft.cloud_max_file_size_mb)
                        .range(1..=4096)
                        .suffix(" MB"),
                )
                .on_hover_text("Larger files are found by name only.");
            });
        });
        let online = &status.online;
        let unread = online.unread + online.scans;
        if online.files == 0 {
            ui.label(small_note(
                "No file in the indexed folders is kept online at the moment.",
                palette.faint,
            ));
            return;
        }
        let mut line = format!("{} files kept online", format_count(online.files as u64));
        if !reads {
            if unread > 0 {
                line.push_str(&format!(
                    "  \u{B7}  {} found by name only",
                    format_count(unread as u64)
                ));
            }
        } else {
            if unread > 0 {
                line.push_str(&format!(
                    "  \u{B7}  {} not read yet",
                    format_count(unread as u64)
                ));
            }
            if online.too_large > 0 {
                line.push_str(&format!(
                    "  \u{B7}  {} larger than the limit",
                    format_count(online.too_large as u64)
                ));
            }
            if online.files_read > 0 {
                line.push_str(&format!(
                    "  \u{B7}  {} fetched since Anything started ({})",
                    format_count(online.files_read),
                    format_size(online.bytes_read)
                ));
            }
        }
        ui.label(small_note(&line, palette.dim));
        if reads && online.scans > 0 && status.ocr.reader.is_none() {
            ui.label(small_note(
                &format!(
                    "{} of them are scans and pictures, which stay online until text \
                     recognition can read them.",
                    format_count(online.scans as u64)
                ),
                palette.faint,
            ));
        }
        if let Some(problem) = &online.problem {
            ui.label(small_note(problem, palette.warning));
            ui.label(small_note(
                "Save or press F5 in the main window to try again.",
                palette.faint,
            ));
        }
    }

    fn scans_section(&mut self, ui: &mut Ui, status: &Status, palette: &Palette) {
        section_title(ui, "Scanned documents and pictures");
        let contents = self.draft.index_contents;
        ui.add_enabled_ui(contents, |ui| {
            ui.checkbox(&mut self.draft.ocr, "Read the text in scanned documents")
                .on_hover_text(
                    "Pages of PDF files that are pictures of text \u{2014} scans, faxes, \
                     photographed letters \u{2014} are read by text recognition (OCR). \
                     That takes a few seconds for a page, so it happens in the \
                     background, the newest documents first.",
                );
        });
        let reads = contents && self.draft.ocr;
        ui.add_enabled_ui(reads, |ui| {
            ui.checkbox(&mut self.draft.ocr_images, "Read pictures as well")
                .on_hover_text(
                    "Photos of documents, screenshots and scans saved as pictures \
                     (JPEG, PNG, TIFF, BMP, GIF, WebP). Pictures without writing \
                     are simply found by name, as before.",
                );
        });
        if !reads {
            if status.ocr.waiting > 0 {
                ui.label(small_note(
                    &format!(
                        "{} scanned documents are found by name only.",
                        format_count(status.ocr.waiting as u64)
                    ),
                    palette.faint,
                ));
            }
            return;
        }
        // Looking for the recogniser starts a program: once per opening.
        let recognizer = self.recognizer.get_or_insert_with(Recognizer::detect);
        let Some(recognizer) = recognizer.clone() else {
            ui.add_space(4.0);
            ui.label(
                RichText::new("Nothing on this computer can read scans yet.")
                    .color(palette.warning),
            );
            ui.label(small_note(ocr::how_to_get_one(), palette.dim));
            ui.horizontal(|ui| {
                if ui.button("Look again").clicked() {
                    self.recognizer = None;
                }
                ui.label(small_note(
                    "Scans are read as soon as it is there.",
                    palette.faint,
                ));
            });
            return;
        };
        let most = recognizer.max_languages();
        let choices = recognizer.choices();
        // What the configuration asks for, in this recogniser's words.
        let mut chosen: Vec<String> = Vec::new();
        for want in &self.draft.ocr_languages {
            if let Some(code) = recognizer.resolve(want) {
                if !chosen.contains(&code) && chosen.len() < most {
                    chosen.push(code);
                }
            }
        }
        let names = |codes: &[String]| -> String {
            codes
                .iter()
                .map(|code| ocr::language_name(code))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let selected = if chosen.is_empty() {
            format!("Automatic ({})", names(&recognizer.languages(&[])))
        } else {
            names(&chosen)
        };
        let before = chosen.clone();
        ui.horizontal(|ui| {
            ui.label(if most == 1 { "Language" } else { "Languages" });
            egui::ComboBox::from_id_salt("ocr-languages")
                .selected_text(selected)
                .width(260.0)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(chosen.is_empty(), "Automatic")
                        .on_hover_text("The languages this computer is set up for.")
                        .clicked()
                    {
                        chosen.clear();
                    }
                    ui.separator();
                    for (code, name) in &choices {
                        let mut on = chosen.contains(code);
                        let full = !on && most > 1 && chosen.len() >= most;
                        let response = ui.add_enabled(!full, egui::Checkbox::new(&mut on, name));
                        if response.changed() {
                            if !on {
                                chosen.retain(|c| c != code);
                            } else if most == 1 {
                                chosen = vec![code.clone()];
                            } else {
                                chosen.push(code.clone());
                            }
                        }
                    }
                });
        });
        if chosen != before {
            self.draft.ocr_languages = chosen;
        }
        if most > 1 {
            ui.label(small_note(
                &format!(
                    "Up to {most} at a time: every further language makes reading slower \
                     and no better. A change applies to what is read from then on."
                ),
                palette.faint,
            ));
        }
        ui.horizontal(|ui| {
            ui.label("Read at most");
            ui.add(
                egui::DragValue::new(&mut self.draft.ocr_max_pages)
                    .range(0..=100_000)
                    .custom_formatter(|n, _| {
                        if n == 0.0 {
                            "all".to_string()
                        } else {
                            format!("{n:.0}")
                        }
                    })
                    .custom_parser(|text| {
                        let text = text.trim();
                        if text.eq_ignore_ascii_case("all") {
                            Some(0.0)
                        } else {
                            text.parse().ok()
                        }
                    }),
            )
            .on_hover_text("0 reads every page, however long the document.");
            ui.label("scanned pages of a document");
        });
        ui.add_space(2.0);
        let mut line = format!("Read by {}", recognizer.name);
        if status.ocr.waiting > 0 {
            line.push_str(&format!(
                "  \u{B7}  {} waiting",
                format_count(status.ocr.waiting as u64)
            ));
        }
        if status.ocr.pages_read > 0 {
            line.push_str(&format!(
                "  \u{B7}  {} pages read since Anything started",
                format_count(status.ocr.pages_read)
            ));
        }
        ui.label(small_note(&line, palette.dim));
    }
}

/// Does one of the indexed folders reach `folder`: is it one of them, or
/// inside one, with nothing hidden on the way?
fn reaches(config: &Config, folder: &str) -> bool {
    config.roots.iter().any(|root| {
        path_is_within(folder, root)
            && (config.index_hidden
                || !folder[root.len()..]
                    .split(std::path::MAIN_SEPARATOR)
                    .any(|part| {
                        part.starts_with('.') || (cfg!(target_os = "macos") && part == "Library")
                    }))
    })
}

fn small_note(text: &str, color: egui::Color32) -> RichText {
    RichText::new(text).color(color).size(12.0)
}

fn section_title(ui: &mut Ui, title: &str) {
    ui.label(RichText::new(title).strong());
    ui.add_space(2.0);
}

impl SettingsDialog {
    fn search_section(
        &mut self,
        ui: &mut Ui,
        program: &Program,
        state: &mut UiState,
        palette: &Palette,
    ) {
        section_title(ui, "Search");
        ui.checkbox(
            &mut state.typo_tolerance,
            "Try similar words when nothing is found",
        )
        .on_hover_text(
            "A search for \u{201C}recieve\u{201D} that finds nothing shows the \
             results for \u{201C}receive\u{201D} instead, and says so. A word that \
             no word in a file begins with is looked for inside words the same \
             way: \u{201C}balance\u{201D} finds \u{201C}AccountBalance\u{201D}. Words \
             in quotes are always searched exactly as typed.",
        );
        ui.add_space(4.0);
        let engine = program.engine;
        let used = *self.used.get_or_insert_with(|| engine.used_count());
        ui.horizontal(|ui| {
            ui.checkbox(&mut state.favor_used, "Show files I open often first")
                .on_hover_text(
                    "Among results that match equally well, the ones you opened \
                     from here before come first, the more so the more often and \
                     the more recently. For that the program remembers which \
                     files you opened, showed in their folder or copied. \
                     Switching this off forgets them.",
                );
            if ui
                .add_enabled(used > 0, egui::Button::new("Forget"))
                .on_hover_text("Forget which files were opened, now")
                .clicked()
            {
                if let Err(e) = engine.forget_uses() {
                    log::warn!("cannot forget what was opened: {e}");
                }
                self.used = Some(engine.used_count());
            }
            ui.label(small_note(
                &remembered(used, "file", "files"),
                palette.faint,
            ));
        });
        ui.horizontal(|ui| {
            ui.checkbox(&mut state.remember_searches, "Remember recent searches")
                .on_hover_text(
                    "What you searched for is offered again under the search \
                     box (press Up there). Switching this off forgets the \
                     recent searches; the ones you saved stay.",
                );
            // Asked for, and forgotten when the window has seen it: until
            // then the number stands.
            let recent = if self.forget_searches {
                0
            } else {
                program.recent_searches
            };
            if ui
                .add_enabled(recent > 0, egui::Button::new("Forget"))
                .on_hover_text("Forget the recent searches, now")
                .clicked()
            {
                self.forget_searches = true;
            }
            ui.label(small_note(
                &remembered(recent, "search", "searches"),
                palette.faint,
            ));
        });
    }
}

impl SettingsDialog {
    /// The filters: a line for each, with its name and what it lets
    /// through.
    fn filters_section(&mut self, ui: &mut Ui, palette: &Palette) {
        section_title(ui, "Filters");
        ui.label(small_note(
            "A filter narrows whatever you search for down to a kind of file, \
             or to what is in a folder. Choose one from the list next to the \
             search box.",
            palette.dim,
        ));
        ui.add_space(4.0);
        let arrow = ui.spacing().interact_size.y - 6.0;
        let count = self.filters.len();
        let name_new = std::mem::take(&mut self.name_new_filter);
        let (mut remove, mut up, mut down) = (None, None, None);
        for i in 0..count {
            // The same name twice: only the first of them would stay.
            let twice = !self.filters[i].name.trim().is_empty()
                && filters::find(&self.filters[..i], &self.filters[i].name).is_some();
            let filter = &mut self.filters[i];
            ui.push_id(("filter", i), |ui| {
                ui.horizontal(|ui| {
                    let name = ui.add(
                        egui::TextEdit::singleline(&mut filter.name)
                            .hint_text("Name")
                            .desired_width(130.0),
                    );
                    if name_new && i + 1 == count {
                        name.request_focus();
                        name.scroll_to_me(None);
                    }
                    // From left to right, so that the Tab key goes from
                    // the name to what the filter lets through.
                    let buttons = REMOVE_WIDTH + 2.0 * arrow + 3.0 * ui.spacing().item_spacing.x;
                    // The size of the whole field, its frame included: a
                    // row that is wider than the page makes the page wider.
                    ui.add_sized(
                        [
                            (ui.available_width() - buttons).max(60.0),
                            ui.spacing().interact_size.y,
                        ],
                        egui::TextEdit::singleline(&mut filter.search)
                            .hint_text("What it lets through, such as ext:mp4;mkv")
                            .font(egui::TextStyle::Monospace),
                    );
                    if ui
                        .add_enabled_ui(i > 0, |ui| {
                            icons::symbol_button(ui, Symbol::Up, arrow, false)
                        })
                        .inner
                        .on_hover_text("Further up in the list")
                        .clicked()
                    {
                        up = Some(i);
                    }
                    if ui
                        .add_enabled_ui(i + 1 < count, |ui| {
                            icons::symbol_button(ui, Symbol::Down, arrow, false)
                        })
                        .inner
                        .on_hover_text("Further down in the list")
                        .clicked()
                    {
                        down = Some(i);
                    }
                    if ui
                        .add_sized(
                            [REMOVE_WIDTH, ui.spacing().interact_size.y],
                            egui::Button::new("Remove").small(),
                        )
                        .on_hover_text("Take this filter off the list")
                        .clicked()
                    {
                        remove = Some(i);
                    }
                });
                if twice {
                    ui.label(small_note(
                        "Another filter has this name already.",
                        palette.warning,
                    ));
                }
                for problem in filter.problems() {
                    ui.label(small_note(&problem, palette.warning));
                }
            });
        }
        if let Some(i) = remove {
            self.filters.remove(i);
        } else if let Some(i) = up {
            self.filters.swap(i, i - 1);
        } else if let Some(i) = down {
            self.filters.swap(i, i + 1);
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if ui.button("Add filter").clicked() {
                self.filters.push(Filter::default());
                self.name_new_filter = true;
            }
            if ui
                .add_enabled(
                    self.filters != filters::standard(),
                    egui::Button::new("Restore the standard filters"),
                )
                .on_hover_text("The filters Anything comes with, and no others")
                .clicked()
            {
                self.filters = filters::standard();
            }
        });
        ui.add_space(8.0);
        ui.label(small_note(
            "What a filter lets through is written like a search, and may be \
             anything a search may be:",
            palette.dim,
        ));
        egui::Grid::new("filter-examples")
            .num_columns(2)
            .spacing([14.0, 2.0])
            .show(ui, |ui| {
                // Paths as they are written on this system.
                let (in_folder, in_folders) = if cfg!(windows) {
                    (r"in:D:\Video ext:avi", r"in:~\Music;~\Videos")
                } else {
                    ("in:/mnt/video ext:avi", "in:~/Music;~/Videos")
                };
                for (search, meaning) in [
                    (
                        "type:video",
                        "a kind of file: document, image, audio, video, archive, code, …",
                    ),
                    ("type:audio;video", "several kinds"),
                    ("ext:mp4;mkv", "only these extensions"),
                    ("ext:sfv;par;par2", "parity and checksum files"),
                    ("type:audio ext:!wav", "a kind, but not this extension"),
                    ("type:image size:>1mb", "pictures larger than 1 MB"),
                    (
                        "type:document modified:30d",
                        "documents changed in the last 30 days",
                    ),
                    (
                        in_folder,
                        "only what is in this folder, and in the folders in it",
                    ),
                    (
                        in_folders,
                        "several folders (~ is your home folder; !~/tmp leaves one out)",
                    ),
                    (
                        "in:video ext:avi",
                        "what is in any folder with such a name, wherever it is",
                    ),
                    ("folder:", "folders only"),
                ] {
                    ui.label(
                        RichText::new(search)
                            .monospace()
                            .size(12.0)
                            .color(palette.dim),
                    );
                    ui.label(small_note(meaning, palette.faint));
                    ui.end_row();
                }
            });
    }
}

/// "12 files remembered", "none remembered".
fn remembered(count: usize, one: &str, many: &str) -> String {
    match count {
        0 => "none remembered".to_string(),
        1 => format!("1 {one} remembered"),
        count => format!("{count} {many} remembered"),
    }
}

fn appearance_section(ui: &mut Ui, ctx: &egui::Context, state: &mut UiState) {
    section_title(ui, "Appearance");
    ui.horizontal(|ui| {
        ui.label("Theme");
        let theme = &mut state.theme;
        egui::ComboBox::from_id_salt("theme")
            .selected_text(theme.label())
            .show_ui(ui, |ui| {
                for choice in ThemeChoice::ALL {
                    if ui.selectable_value(theme, choice, choice.label()).changed() {
                        theme.apply(ctx);
                    }
                }
            });
    });
}

fn index_section(ui: &mut Ui, engine: &Engine, status: &Status, palette: &Palette) {
    section_title(ui, "Index");
    ui.label(
        RichText::new(format!(
            "{} files and folders \u{B7} contents of {} files \u{B7} {} on disk",
            format_count(status.entries as u64),
            format_count(status.content_indexed as u64),
            format_size(status.index_bytes),
        ))
        .color(palette.dim),
    );
    if status.ocr.waiting > 0 {
        let what = if status.ocr.reader.is_some() {
            "are waiting for text recognition"
        } else {
            "are not read yet (see Indexing)"
        };
        ui.label(
            RichText::new(format!(
                "{} scanned documents and pictures {what}",
                format_count(status.ocr.waiting as u64)
            ))
            .color(palette.dim),
        );
    }
    ui.add(
        egui::Label::new(
            RichText::new(engine.paths().data_dir.display().to_string())
                .color(palette.faint)
                .size(12.0),
        )
        .truncate(),
    );
}

/// The screen shown until the first folder is added.
pub struct Welcome {
    path: String,
    /// Are the contents of the files read in the folder that is chosen?
    read_contents: bool,
    error: Option<String>,
    picker: FolderPicker,
    suggestions: Vec<(String, String)>,
}

impl Welcome {
    pub fn new() -> Welcome {
        Welcome {
            path: String::new(),
            read_contents: true,
            error: None,
            picker: FolderPicker::default(),
            suggestions: platform::suggested_folders(),
        }
    }

    fn add(&mut self, engine: &Engine, path: &str) {
        match engine.add_root_reading(path, self.read_contents) {
            Ok(_) => {
                self.error = None;
                self.path.clear();
            }
            Err(e) => self.error = Some(format!("Cannot add {path}: {e}")),
        }
    }

    pub fn ui(&mut self, ui: &mut Ui, engine: &Arc<Engine>, palette: &Palette) {
        if let Some(path) = self.picker.poll() {
            self.add(engine, &path);
        }
        let ctx = ui.ctx().clone();
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() * 0.16).max(12.0));
            ui.label(RichText::new("Welcome to Anything").size(28.0).strong());
            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "Find any file in an instant — by its name or by the text inside it.",
                )
                .size(15.0)
                .color(palette.dim),
            );
            ui.add_space(22.0);
            ui.label("Choose a folder to index:");
            ui.add_space(6.0);
            // Before the folders to choose from: choosing one starts the
            // indexing.
            read_contents_box(
                ui,
                &mut self.read_contents,
                READ_CONTENTS,
                engine.config().index_contents,
            );
            ui.add_space(6.0);
            let mut chosen: Option<String> = None;
            for (label, path) in &self.suggestions {
                let text = format!("{label}   ·   {path}");
                if ui
                    .add(egui::Button::new(text).min_size(egui::vec2(380.0, 34.0)))
                    .clicked()
                {
                    chosen = Some(path.clone());
                }
            }
            if ui
                .add_enabled(
                    !self.picker.is_open(),
                    egui::Button::new("Choose another folder…").min_size(egui::vec2(380.0, 34.0)),
                )
                .clicked()
            {
                self.picker.open(&ctx, CHOOSE_TO_INDEX, None);
            }
            ui.add_space(8.0);
            ui.allocate_ui(egui::vec2(380.0, 28.0), |ui| {
                ui.horizontal(|ui| {
                    let add = ui.button("Add").clicked();
                    let edit = ui.add(
                        egui::TextEdit::singleline(&mut self.path)
                            .hint_text("or type a folder path")
                            .desired_width(f32::INFINITY),
                    );
                    let entered =
                        edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if (add || entered) && !self.path.trim().is_empty() {
                        chosen = Some(self.path.clone());
                    }
                });
            });
            if let Some(path) = chosen {
                self.add(engine, &path);
            }
            if let Some(error) = &self.error {
                ui.add_space(6.0);
                ui.label(RichText::new(error).color(palette.error));
            }
            ui.add_space(18.0);
            ui.label(
                RichText::new(
                    "Reads PDF, Word, Excel, PowerPoint, OpenDocument, RTF, e-books, web pages, \
                     plain text and source code; without their contents, files are found by name.\n\
                     You can add more folders and exclusions later in Settings.",
                )
                .color(palette.faint)
                .size(12.5),
            );
        });
    }
}
