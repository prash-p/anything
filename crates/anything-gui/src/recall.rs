//! Searches to come back to: the recent ones, which the program remembers
//! by itself, and the saved ones, which the user asked it to keep.
//!
//! A search is its text and how it was meant (names or contents, case,
//! whole words, regular expression, and the filter that narrowed it down),
//! so that coming back to it finds what it found.
//!
//! The program searches while the user types, so nobody ever says "this is
//! my search". It is taken to be one when something is done with a result
//! (firmly), or when it has stood for a moment with results on screen
//! (tentatively: typing on from there replaces it, so that "rep", "repo"
//! and "report" do not each become a search of their own).
//!
//! They are kept in `searches.json` next to the settings.

use std::path::{Path, PathBuf};

use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, FontId, Key, Layout, Modifiers, Rect, RichText,
    Sense, Ui,
};
use serde::{Deserialize, Serialize};

use crate::icons::{self, Symbol};
use crate::theme::Palette;

/// How many recent searches are kept.
pub const MAX_RECENT: usize = 50;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Search {
    pub text: String,
    /// What is searched: 0 names and contents, 1 names, 2 contents.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub mode: u8,
    #[serde(default, skip_serializing_if = "is_false")]
    pub match_case: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub whole_word: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub regex: bool,
    /// The name of the filter that narrowed it down (see
    /// `anything_core::filters`); empty: none did.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub filter: String,
}

fn is_zero(value: &u8) -> bool {
    *value == 0
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl Search {
    /// How the search was meant, where that is not the usual way: what the
    /// buttons next to the search box say.
    pub fn manner(&self) -> Vec<&str> {
        let mut out = Vec::new();
        if !self.filter.is_empty() {
            out.push(self.filter.as_str());
        }
        match self.mode {
            1 => out.push("Names"),
            2 => out.push("Contents"),
            _ => {}
        }
        if self.match_case {
            out.push("Aa");
        }
        if self.whole_word {
            out.push("\u{201C}ab\u{201D}");
        }
        if self.regex {
            out.push(".*");
        }
        out
    }

    /// Meant the same way, and one text begins with the other: `self` and
    /// `other` are stations of the same typing.
    fn leads_to(&self, other: &Search) -> bool {
        let same_manner = (self.mode, self.match_case, self.whole_word, self.regex)
            == (other.mode, other.match_case, other.whole_word, other.regex)
            && self.filter == other.filter;
        same_manner && (other.text.starts_with(&self.text) || self.text.starts_with(&other.text))
    }
}

/// The form of the file. A higher number: written by a version that this
/// one does not understand.
const FORMAT: u32 = 2;
/// The form in which what is in a folder was asked for with `folder:` and
/// its path, which is `in:` now. Such searches are read as they were meant
/// (see [`anything_core::query::folder_paths_to_in`]).
const FORMAT_BEFORE_IN: u32 = 1;

#[derive(Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    format: u32,
    #[serde(default)]
    saved: Vec<Search>,
    #[serde(default)]
    recent: Vec<Search>,
}

#[derive(Debug, Default)]
pub struct Searches {
    /// In the order they were saved.
    saved: Vec<Search>,
    /// The newest first.
    recent: Vec<Search>,
    /// The newest was remembered tentatively.
    tentative: bool,
    /// Where they are kept; nowhere in tests.
    file: Option<PathBuf>,
}

impl Searches {
    /// The searches kept in `file`. None, if there is no such file or it
    /// cannot be understood; but then the file is not written over, for
    /// somebody's saved searches may be in it. One that cannot be
    /// understood is put aside (`searches.json.bad`), and if it cannot even
    /// be read or put aside, searches are remembered until the program
    /// ends and no longer.
    pub fn load(file: &Path) -> Searches {
        let mut keep_in_file = true;
        let stored = match std::fs::read(file) {
            Ok(bytes) => match serde_json::from_slice::<Stored>(&bytes) {
                Ok(stored) if stored.format == FORMAT => stored,
                Ok(mut stored) if stored.format == FORMAT_BEFORE_IN => {
                    // A regular expression is nothing but itself.
                    let searches = stored.saved.iter_mut().chain(&mut stored.recent);
                    for search in searches.filter(|search| !search.regex) {
                        if let Some(now) = anything_core::query::folder_paths_to_in(&search.text) {
                            search.text = now;
                        }
                    }
                    stored
                }
                not_understood => {
                    match not_understood {
                        Ok(stored) => log::warn!(
                            "{} has format {}, which this version does not know",
                            file.display(),
                            stored.format
                        ),
                        Err(e) => log::warn!("{} cannot be understood: {e}", file.display()),
                    }
                    if let Err(e) = std::fs::rename(file, file.with_extension("json.bad")) {
                        log::warn!("cannot put {} aside: {e}", file.display());
                        keep_in_file = false;
                    }
                    Stored::default()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Stored::default(),
            Err(e) => {
                log::warn!("cannot read {}: {e}", file.display());
                keep_in_file = false;
                Stored::default()
            }
        };
        let mut searches = Searches {
            file: keep_in_file.then(|| file.to_path_buf()),
            ..Searches::default()
        };
        // Whatever the file says: every search once, and none without text.
        for search in stored.saved {
            if !search.text.trim().is_empty() && !searches.saved.contains(&search) {
                searches.saved.push(search);
            }
        }
        for search in stored.recent {
            if !search.text.trim().is_empty()
                && !searches.saved.contains(&search)
                && !searches.recent.contains(&search)
                && searches.recent.len() < MAX_RECENT
            {
                searches.recent.push(search);
            }
        }
        searches
    }

    fn store(&self) {
        let Some(file) = &self.file else {
            return;
        };
        let stored = Stored {
            format: FORMAT,
            saved: self.saved.clone(),
            recent: self.recent.clone(),
        };
        let written = serde_json::to_vec(&stored)
            .map_err(std::io::Error::other)
            .and_then(|bytes| {
                // Whole or not at all.
                let temporary = file.with_extension("json.tmp");
                std::fs::write(&temporary, bytes)?;
                std::fs::rename(&temporary, file)
            });
        if let Err(e) = written {
            log::warn!("cannot write {}: {e}", file.display());
        }
    }

    pub fn saved(&self) -> &[Search] {
        &self.saved
    }

    pub fn recent(&self) -> &[Search] {
        &self.recent
    }

    pub fn is_saved(&self, search: &Search) -> bool {
        self.saved.contains(search)
    }

    /// This was searched for. `firm`: something was done with a result;
    /// otherwise the search only stood for a while.
    pub fn remember(&mut self, mut search: Search, firm: bool) {
        search.text = search.text.trim().to_string();
        if search.text.is_empty() {
            return;
        }
        let before = self.recent.clone();
        // What was typed on the way here is not a search of its own.
        if self.tentative
            && self
                .recent
                .first()
                .is_some_and(|newest| newest.leads_to(&search))
        {
            self.recent.remove(0);
        }
        if self.is_saved(&search) {
            // It is kept already, and not listed twice.
            self.tentative = false;
        } else {
            self.recent.retain(|other| *other != search);
            self.recent.insert(0, search);
            self.recent.truncate(MAX_RECENT);
            self.tentative = !firm;
        }
        if before != self.recent {
            self.store();
        }
    }

    /// Keep this search until the user says otherwise.
    pub fn save(&mut self, mut search: Search) {
        search.text = search.text.trim().to_string();
        if search.text.is_empty() || self.is_saved(&search) {
            return;
        }
        if self.recent.first() == Some(&search) {
            self.tentative = false;
        }
        self.recent.retain(|other| *other != search);
        self.saved.push(search);
        self.store();
    }

    /// No longer keep this search. It was searched for all the same: with
    /// `recent` (recent searches are remembered) it becomes the newest of
    /// those.
    pub fn unsave(&mut self, search: &Search, recent: bool) {
        let Some(at) = self.saved.iter().position(|other| other == search) else {
            return;
        };
        let search = self.saved.remove(at);
        if recent {
            self.recent.insert(0, search);
            self.recent.truncate(MAX_RECENT);
            self.tentative = false;
        }
        self.store();
    }

    /// Keep this search if it is not kept, and the other way round. Returns
    /// whether it is kept now.
    pub fn toggle_saved(&mut self, search: &Search, recent: bool) -> bool {
        if self.is_saved(search) {
            self.unsave(search, recent);
            false
        } else {
            self.save(search.clone());
            self.is_saved(search)
        }
    }

    /// Forget one recent search.
    pub fn forget(&mut self, search: &Search) {
        let Some(at) = self.recent.iter().position(|other| other == search) else {
            return;
        };
        self.recent.remove(at);
        if at == 0 {
            self.tentative = false;
        }
        self.store();
    }

    /// Forget all recent searches. The saved ones stay.
    pub fn forget_recent(&mut self) {
        self.tentative = false;
        if !self.recent.is_empty() {
            self.recent.clear();
            self.store();
        }
    }
}

/// One line of the list: a search, and whether it is a saved one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub search: Search,
    pub saved: bool,
}

/// What the user did in the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Chosen {
    /// Search for this again.
    Search(Search),
    /// Forget the recent searches.
    ForgetRecent,
}

/// The list of searches under the search box.
#[derive(Debug, Default)]
pub struct List {
    open: bool,
    /// The line that Enter takes.
    marked: usize,
    /// Bring the marked line into view.
    scroll_to_marked: bool,
    /// The frame in which the list opened: the click that opened it is not
    /// a click beside it.
    opened_in: u64,
}

impl List {
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The lines to show: the saved searches, then the recent ones if they
    /// are wanted.
    pub fn lines(searches: &Searches, recent: bool) -> Vec<Line> {
        let saved = searches.saved().iter().map(|search| Line {
            search: search.clone(),
            saved: true,
        });
        let recent = searches
            .recent()
            .iter()
            .filter(|_| recent)
            .map(|search| Line {
                search: search.clone(),
                saved: false,
            });
        saved.chain(recent).collect()
    }

    /// Open the list, if there is anything to show. The newest recent
    /// search is marked, as the last command is in a terminal: the saved
    /// ones are above it, the older ones below.
    pub fn open(&mut self, searches: &Searches, recent: bool, ctx: &egui::Context) -> bool {
        let lines = List::lines(searches, recent);
        if lines.is_empty() {
            return false;
        }
        self.open = true;
        self.marked = lines.iter().position(|line| !line.saved).unwrap_or(0);
        self.scroll_to_marked = true;
        self.opened_in = ctx.cumulative_frame_nr();
        true
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    /// The keys of the open list, taken before anything else sees them.
    /// Typing closes the list and is left for the search box.
    pub fn keys(
        &mut self,
        ctx: &egui::Context,
        searches: &mut Searches,
        recent: bool,
    ) -> Option<Chosen> {
        if !self.open {
            return None;
        }
        let lines = List::lines(searches, recent);
        if lines.is_empty() {
            self.open = false;
            return None;
        }
        self.marked = self.marked.min(lines.len() - 1);
        let mut chosen = None;
        let (mut steps, mut take, mut close, mut forget, mut keep) =
            (0isize, false, false, false, false);
        ctx.input_mut(|input| {
            // Before the arrow alone, which is taken with Alt held too.
            if input.consume_key(Modifiers::ALT, Key::ArrowDown)
                || input.consume_key(Modifiers::NONE, Key::Escape)
            {
                close = true;
            }
            steps += input.count_and_consume_key(Modifiers::NONE, Key::ArrowDown) as isize;
            steps -= input.count_and_consume_key(Modifiers::NONE, Key::ArrowUp) as isize;
            if input.consume_key(Modifiers::SHIFT, Key::Delete) {
                forget = true;
            }
            // On Windows these two keys are also the old way to cut, and
            // arrive as that and not as keys. (The key for cutting, and
            // Ctrl+X, come without Shift.)
            if input.modifiers.shift && !input.modifiers.command {
                let before = input.events.len();
                input
                    .events
                    .retain(|event| !matches!(event, egui::Event::Cut));
                forget |= input.events.len() != before;
            }
            if input.consume_key(Modifiers::COMMAND, Key::D) {
                keep = true;
            }
            if input.consume_key(Modifiers::NONE, Key::Enter) {
                take = true;
            }
            // Anything that changes the text of the search box.
            close |= input.events.iter().any(|event| match event {
                egui::Event::Text(_) | egui::Event::Paste(_) | egui::Event::Cut => true,
                egui::Event::Key {
                    key, pressed: true, ..
                } => matches!(key, Key::Backspace | Key::Delete),
                _ => false,
            });
        });
        if steps != 0 {
            let last = lines.len() as isize - 1;
            self.marked = (self.marked as isize + steps).clamp(0, last) as usize;
            self.scroll_to_marked = true;
        }
        let line = &lines[self.marked];
        if forget {
            // A saved search is not lost to a slip of the hand: it becomes
            // a recent one first. Where recent ones are not remembered it
            // stays, and its star is the way to be rid of it.
            if line.saved {
                if recent {
                    searches.unsave(&line.search, true);
                }
            } else {
                searches.forget(&line.search);
            }
        }
        if keep {
            searches.toggle_saved(&line.search, recent);
        }
        if forget || keep {
            // The lines moved: stay on the same search if it is still there.
            let now = List::lines(searches, recent);
            self.marked = now
                .iter()
                .position(|other| other.search == line.search)
                .unwrap_or(self.marked.min(now.len().saturating_sub(1)));
            if now.is_empty() {
                close = true;
            }
        }
        if take {
            chosen = Some(Chosen::Search(line.search.clone()));
            close = true;
        }
        if close {
            self.open = false;
        }
        chosen
    }

    /// Show the open list under `anchor`, the search box.
    pub fn ui(
        &mut self,
        ctx: &egui::Context,
        anchor: Rect,
        searches: &mut Searches,
        recent: bool,
        palette: &Palette,
    ) -> Option<Chosen> {
        if !self.open {
            return None;
        }
        let lines = List::lines(searches, recent);
        if lines.is_empty() {
            self.open = false;
            return None;
        }
        self.marked = self.marked.min(lines.len() - 1);
        let mut chosen = None;
        let mut keep: Option<usize> = None;
        let mut forget: Option<usize> = None;
        let scroll = std::mem::take(&mut self.scroll_to_marked);
        let width = anchor.width().max(280.0);
        let height = (ctx.content_rect().bottom() - anchor.bottom() - 60.0).clamp(120.0, 420.0);
        let area = egui::Area::new(egui::Id::unique("searches"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos2(anchor.left(), anchor.bottom() + 4.0))
            .constrain(true)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style())
                    .inner_margin(egui::Margin::same(6))
                    .show(ui, |ui| {
                        ui.set_width(width - 12.0);
                        // (As high as the lines take, whatever height
                        // the toolkit gave the list the first time.)
                        egui::ScrollArea::vertical()
                            .min_scrolled_height(height)
                            .max_height(height)
                            .show(ui, |ui| {
                                let first_recent = lines.iter().position(|line| !line.saved);
                                for (index, line) in lines.iter().enumerate() {
                                    if index == 0 && line.saved {
                                        heading(ui, "Saved", palette);
                                    }
                                    if Some(index) == first_recent {
                                        if index > 0 {
                                            ui.add_space(4.0);
                                        }
                                        heading(ui, "Recent", palette);
                                    }
                                    let did = line_ui(ui, line, index == self.marked, palette);
                                    if scroll && index == self.marked {
                                        ui.scroll_to_rect(did.rect, None);
                                    }
                                    if did.hovered {
                                        self.marked = index;
                                    }
                                    if did.keep {
                                        keep = Some(index);
                                    } else if did.forget {
                                        forget = Some(index);
                                    } else if did.taken {
                                        chosen = Some(Chosen::Search(line.search.clone()));
                                    }
                                }
                                if first_recent.is_some() {
                                    ui.add_space(4.0);
                                    ui.separator();
                                    let clear = ui.add(
                                        egui::Button::new(
                                            RichText::new("Forget recent searches")
                                                .size(12.0)
                                                .color(palette.dim),
                                        )
                                        .frame(false),
                                    );
                                    if clear.clicked() {
                                        chosen = Some(Chosen::ForgetRecent);
                                    }
                                }
                            });
                    });
            });
        if let Some(index) = keep {
            searches.toggle_saved(&lines[index].search, recent);
        }
        if let Some(index) = forget {
            searches.forget(&lines[index].search);
        }
        // A click beside the list puts it away.
        let opened_now = self.opened_in == ctx.cumulative_frame_nr();
        if opened_now {
            // The first time, the toolkit only measures.
            ctx.request_repaint();
        }
        if chosen.is_some() || (!opened_now && area.response.clicked_elsewhere()) {
            self.open = false;
        }
        chosen
    }
}

fn heading(ui: &mut Ui, text: &str, palette: &Palette) {
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        ui.add_space(6.0);
        ui.label(RichText::new(text).size(11.5).color(palette.faint));
    });
}

/// What happened to a line of the list.
struct LineDid {
    rect: Rect,
    hovered: bool,
    taken: bool,
    /// The star was clicked: save it, or no longer.
    keep: bool,
    /// The cross was clicked.
    forget: bool,
}

const LINE_HEIGHT: f32 = 28.0;

fn line_ui(ui: &mut Ui, line: &Line, marked: bool, palette: &Palette) -> LineDid {
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), LINE_HEIGHT), Sense::click());
    let mut did = LineDid {
        rect,
        // Only a pointer that moves marks a line, or the list would jump
        // back to it after every arrow key.
        hovered: response.hovered() && ui.input(|input| input.pointer.delta() != egui::Vec2::ZERO),
        taken: response.clicked(),
        keep: false,
        forget: false,
    };
    if !ui.is_rect_visible(rect) {
        return did;
    }
    let text_color = ui.visuals().text_color();
    if marked {
        let fill = ui.visuals().selection.bg_fill.gamma_multiply(0.55);
        ui.painter().rect_filled(rect, 5.0, fill);
    }
    let side = 14.0;
    let symbol =
        Rect::from_center_size(pos2(rect.left() + 15.0, rect.center().y), vec2(side, side));
    let quiet: Color32 = palette.faint;
    if line.saved {
        icons::paint_symbol(
            ui.painter(),
            symbol,
            Symbol::StarFilled,
            palette.current_match_bg,
        );
    } else {
        icons::paint_symbol(ui.painter(), symbol, Symbol::Clock, quiet);
    }
    // The buttons at the end, for the line the pointer or the keyboard is
    // on: the star, and for a recent search the cross.
    let mut right = rect.right() - 4.0;
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(vec2(4.0, 2.0)))
            .layout(Layout::right_to_left(Align::Center)),
    );
    if marked || response.hovered() {
        if !line.saved {
            let cross = icons::symbol_button(&mut child, Symbol::Close, 22.0, false)
                .on_hover_text("Forget this search (Shift+Delete)");
            did.forget = cross.clicked();
        }
        let star = icons::symbol_button(
            &mut child,
            if line.saved {
                Symbol::StarFilled
            } else {
                Symbol::Star
            },
            22.0,
            false,
        )
        .on_hover_text(if line.saved {
            "No longer keep this search"
        } else {
            "Keep this search"
        });
        did.keep = star.clicked();
        right = star.rect.left();
        if did.keep || did.forget {
            did.taken = false;
        }
    }
    // How it was meant, in small letters before the buttons.
    let painter = ui.painter();
    let manner = line.search.manner().join("  ");
    if !manner.is_empty() {
        let galley = painter.layout_no_wrap(manner, FontId::proportional(12.0), palette.dim);
        right -= galley.size().x + 6.0;
        painter.galley(
            pos2(right, rect.center().y - galley.size().y / 2.0),
            galley,
            palette.dim,
        );
    }
    let left = rect.left() + 30.0;
    let mut job = egui::text::LayoutJob::simple_singleline(
        line.search.text.clone(),
        FontId::proportional(14.0),
        text_color,
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width((right - left - 8.0).max(20.0));
    let galley = painter.layout_job(job);
    painter.galley(
        Align2::LEFT_CENTER
            .anchor_size(pos2(left, rect.center().y), galley.size())
            .min,
        galley,
        text_color,
    );
    did
}

#[cfg(test)]
mod tests {
    use super::*;

    fn search(text: &str) -> Search {
        Search {
            text: text.into(),
            ..Search::default()
        }
    }

    fn texts(searches: &[Search]) -> Vec<&str> {
        searches.iter().map(|search| search.text.as_str()).collect()
    }

    #[test]
    fn the_newest_search_comes_first_and_none_is_listed_twice() {
        let mut searches = Searches::default();
        searches.remember(search("budget"), true);
        searches.remember(search("invoice 2024"), true);
        searches.remember(search("  holiday  "), true);
        assert_eq!(
            texts(searches.recent()),
            ["holiday", "invoice 2024", "budget"]
        );
        searches.remember(search("budget"), true);
        assert_eq!(
            texts(searches.recent()),
            ["budget", "holiday", "invoice 2024"]
        );
        // Nothing is not a search.
        searches.remember(search("   "), true);
        assert_eq!(searches.recent().len(), 3);
        // The same text meant another way is another search.
        searches.remember(
            Search {
                regex: true,
                ..search("budget")
            },
            true,
        );
        assert_eq!(
            texts(searches.recent()),
            ["budget", "budget", "holiday", "invoice 2024"]
        );
        assert_eq!(searches.recent()[0].manner(), [".*"]);
    }

    #[test]
    fn what_was_typed_on_the_way_is_not_remembered() {
        let mut searches = Searches::default();
        searches.remember(search("old"), true);
        // The typing paused at each of these with results on screen.
        searches.remember(search("rep"), false);
        searches.remember(search("repo"), false);
        searches.remember(search("report"), false);
        assert_eq!(texts(searches.recent()), ["report", "old"]);
        // Letters taken back again.
        searches.remember(search("repo"), false);
        assert_eq!(texts(searches.recent()), ["repo", "old"]);
        // Something was opened: that one stays, whatever is typed next.
        searches.remember(search("repo"), true);
        searches.remember(search("report 2024"), false);
        assert_eq!(texts(searches.recent()), ["report 2024", "repo", "old"]);
        // Another search altogether does not replace a tentative one…
        searches.remember(search("holiday"), false);
        assert_eq!(
            texts(searches.recent()),
            ["holiday", "report 2024", "repo", "old"]
        );
        // …nor does the same text meant another way.
        searches.remember(
            Search {
                mode: 1,
                ..search("holidays")
            },
            false,
        );
        assert_eq!(searches.recent().len(), 5);
        assert_eq!(searches.recent()[0].manner(), ["Names"]);
        // …nor under another filter.
        searches.remember(
            Search {
                mode: 1,
                filter: "Video".into(),
                ..search("holidays 2024")
            },
            false,
        );
        assert_eq!(searches.recent().len(), 6);
        assert_eq!(searches.recent()[0].manner(), ["Video", "Names"]);
    }

    #[test]
    fn only_so_many_recent_searches_are_kept() {
        let mut searches = Searches::default();
        for number in 0..MAX_RECENT + 20 {
            searches.remember(search(&format!("search {number}")), true);
        }
        assert_eq!(searches.recent().len(), MAX_RECENT);
        assert_eq!(
            searches.recent()[0].text,
            format!("search {}", MAX_RECENT + 19)
        );
        assert_eq!(searches.recent()[MAX_RECENT - 1].text, "search 20");
    }

    #[test]
    fn saved_searches_stay_and_are_not_recent_ones_too() {
        let mut searches = Searches::default();
        searches.remember(search("budget"), true);
        searches.remember(search("holiday"), true);
        searches.save(search("budget"));
        searches.save(search(" tax return "));
        searches.save(search("budget"));
        searches.save(search(""));
        assert_eq!(texts(searches.saved()), ["budget", "tax return"]);
        assert_eq!(texts(searches.recent()), ["holiday"]);
        assert!(searches.is_saved(&search("budget")));
        assert!(!searches.is_saved(&search("holiday")));
        // Searching for a saved one again does not list it as recent.
        searches.remember(search("budget"), true);
        assert_eq!(texts(searches.recent()), ["holiday"]);
        // Forgetting the recent ones leaves the saved ones.
        searches.forget_recent();
        assert!(searches.recent().is_empty());
        assert_eq!(searches.saved().len(), 2);
        // A search that is no longer saved was searched for all the same.
        searches.remember(search("holiday"), true);
        searches.unsave(&search("budget"), true);
        assert_eq!(texts(searches.saved()), ["tax return"]);
        assert_eq!(texts(searches.recent()), ["budget", "holiday"]);
        searches.unsave(&search("never saved"), true);
        // Where recent searches are not remembered, it is gone.
        assert!(!searches.toggle_saved(&search("tax return"), false));
        assert!(searches.saved().is_empty());
        assert_eq!(texts(searches.recent()), ["budget", "holiday"]);
        assert!(searches.toggle_saved(&search("tax return"), false));
        assert!(!searches.toggle_saved(&search(" "), true));
        assert_eq!(texts(searches.saved()), ["tax return"]);
        searches.forget(&search("budget"));
        searches.forget(&search("never searched"));
        assert_eq!(texts(searches.recent()), ["holiday"]);
    }

    #[test]
    fn typing_on_to_a_saved_search_leaves_no_trace() {
        let mut searches = Searches::default();
        searches.save(search("report 2024"));
        searches.remember(search("report"), false);
        searches.remember(search("report 2024"), false);
        assert!(searches.recent().is_empty());
        // And what is typed after it starts anew.
        searches.remember(search("report 2024 q3"), false);
        assert_eq!(texts(searches.recent()), ["report 2024 q3"]);
    }

    #[test]
    fn searches_are_kept_in_a_file() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("searches.json");
        let mut searches = Searches::load(&file);
        assert!(searches.saved().is_empty() && searches.recent().is_empty());
        // Nothing to keep: no file.
        assert!(!file.exists());
        searches.remember(search("budget"), true);
        searches.remember(
            Search {
                mode: 2,
                match_case: true,
                whole_word: true,
                regex: true,
                text: r"IMG_\d+".into(),
                filter: "Images".into(),
            },
            true,
        );
        searches.save(search("\u{201C}card readers\u{201D} -invoice"));
        drop(searches);

        let again = Searches::load(&file);
        assert_eq!(
            texts(again.saved()),
            ["\u{201C}card readers\u{201D} -invoice"]
        );
        assert_eq!(texts(again.recent()), [r"IMG_\d+", "budget"]);
        assert_eq!(
            again.recent()[0].manner(),
            ["Images", "Contents", "Aa", "\u{201C}ab\u{201D}", ".*"]
        );
        assert_eq!(again.recent()[0].filter, "Images");
        assert!(again.recent()[1].manner().is_empty());
        // The usual manner is not written out.
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains(r#"{"text":"budget"}"#), "{text}");
        assert!(!folder.path().join("searches.json.tmp").exists());

        // A file that makes no sense is no searches, and is replaced by the
        // next that is remembered.
        std::fs::write(&file, "{ not json").unwrap();
        let mut broken = Searches::load(&file);
        assert!(broken.saved().is_empty() && broken.recent().is_empty());
        broken.remember(search("new"), true);
        assert_eq!(texts(Searches::load(&file).recent()), ["new"]);

        // A file written by hand: doubles and empty searches are dropped.
        std::fs::write(
            &file,
            r#"{"format":1,"saved":[{"text":"a"},{"text":"a"},{"text":" "}],
                "recent":[{"text":"a"},{"text":"b"},{"text":"b"},{"text":"c","mode":1,"later":true}]}"#,
        )
        .unwrap();
        let by_hand = Searches::load(&file);
        assert_eq!(texts(by_hand.saved()), ["a"]);
        assert_eq!(texts(by_hand.recent()), ["b", "c"]);
    }

    #[test]
    fn searches_of_before_look_in_the_folders_they_looked_in() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("searches.json");
        // Kept when `folder:` with a path said where to look.
        std::fs::write(
            &file,
            r#"{"format":1,"saved":[{"text":"holiday folder:/mnt/video ext:avi"}],
                "recent":[{"text":"folder:~/Music;!~/Music/tmp"},{"text":"folder:src"},
                          {"text":"folder:/mnt/video","regex":true}]}"#,
        )
        .unwrap();
        let mut searches = Searches::load(&file);
        assert_eq!(texts(searches.saved()), ["holiday in:/mnt/video ext:avi"]);
        assert_eq!(
            texts(searches.recent()),
            ["in:~/Music;!~/Music/tmp", "folder:src", "folder:/mnt/video"]
        );
        // Written in the form of today, they are what they are.
        searches.remember(search("folder:/mnt/video"), true);
        let again = Searches::load(&file);
        assert_eq!(texts(again.saved()), texts(searches.saved()));
        assert_eq!(again.recent()[0].text, "folder:/mnt/video");
        assert!(!again.recent()[0].regex);
    }

    /// One frame in which these keys were pressed, as the window has it:
    /// the list sees the keys first. Returns what was chosen, and the keys
    /// that were left for the search box.
    fn frame(
        ctx: &egui::Context,
        list: &mut List,
        searches: &mut Searches,
        events: Vec<egui::Event>,
    ) -> (Option<Chosen>, usize) {
        frame_with(ctx, list, searches, true, Modifiers::NONE, events)
    }

    /// As `frame`, with recent searches remembered or not, and these keys
    /// held down throughout.
    fn frame_with(
        ctx: &egui::Context,
        list: &mut List,
        searches: &mut Searches,
        recent: bool,
        modifiers: Modifiers,
        events: Vec<egui::Event>,
    ) -> (Option<Chosen>, usize) {
        // What is held is told once, when it changes, and before the keys.
        let mut told = vec![egui::Event::ModifiersChanged(modifiers)];
        told.extend(events);
        ctx.begin_pass(egui::RawInput {
            events: told,
            ..Default::default()
        });
        let chosen = list.keys(ctx, searches, recent);
        let left = ctx.input(|input| input.events.len()) - 1;
        // (Nothing is drawn here; the font picture that the toolkit has
        // ready for whoever draws must be let go of by name.)
        ctx.end_pass().textures_delta.clear();
        (chosen, left)
    }

    fn key(key: Key, modifiers: Modifiers) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    fn plain(pressed: Key) -> egui::Event {
        key(pressed, Modifiers::NONE)
    }

    fn some_searches() -> Searches {
        let mut searches = Searches::default();
        for text in ["oldest", "older", "newest"] {
            searches.remember(search(text), true);
        }
        searches.save(search("kept one"));
        searches.save(search("kept two"));
        searches
    }

    #[test]
    fn the_list_opens_on_the_newest_search_and_the_arrows_move_through_it() {
        let ctx = egui::Context::default();
        let mut searches = some_searches();
        let mut list = List::default();
        // Nothing to show: it stays shut.
        assert!(!list.open(&Searches::default(), true, &ctx));
        assert!(!list.is_open());
        assert!(list.open(&searches, true, &ctx));
        assert!(list.is_open());

        // Enter at once: the newest, as Up and Enter in a terminal.
        let (chosen, left) = frame(&ctx, &mut list, &mut searches, vec![plain(Key::Enter)]);
        assert_eq!(chosen, Some(Chosen::Search(search("newest"))));
        assert_eq!(left, 0);
        assert!(!list.is_open());

        // Down for older ones, and no further than the last.
        list.open(&searches, true, &ctx);
        let down = || plain(Key::ArrowDown);
        let (chosen, _) = frame(&ctx, &mut list, &mut searches, vec![down()]);
        assert_eq!(chosen, None);
        assert!(list.is_open());
        let (chosen, _) = frame(
            &ctx,
            &mut list,
            &mut searches,
            vec![down(), down(), down(), down(), plain(Key::Enter)],
        );
        assert_eq!(chosen, Some(Chosen::Search(search("oldest"))));

        // Up from the newest: the saved ones, and no further than the first.
        list.open(&searches, true, &ctx);
        let up = || plain(Key::ArrowUp);
        let (chosen, _) = frame(
            &ctx,
            &mut list,
            &mut searches,
            vec![up(), plain(Key::Enter)],
        );
        assert_eq!(chosen, Some(Chosen::Search(search("kept two"))));
        list.open(&searches, true, &ctx);
        let (chosen, _) = frame(
            &ctx,
            &mut list,
            &mut searches,
            vec![up(), up(), up(), up(), plain(Key::Enter)],
        );
        assert_eq!(chosen, Some(Chosen::Search(search("kept one"))));

        // With only saved searches it opens on the first of them.
        searches.forget_recent();
        list.open(&searches, true, &ctx);
        let (chosen, _) = frame(&ctx, &mut list, &mut searches, vec![plain(Key::Enter)]);
        assert_eq!(chosen, Some(Chosen::Search(search("kept one"))));
    }

    #[test]
    fn escape_shuts_the_list_and_typing_does_too_but_is_left_for_the_search_box() {
        let ctx = egui::Context::default();
        let mut searches = some_searches();
        let mut list = List::default();

        list.open(&searches, true, &ctx);
        let (chosen, left) = frame(&ctx, &mut list, &mut searches, vec![plain(Key::Escape)]);
        assert_eq!((chosen, left), (None, 0));
        assert!(!list.is_open());

        list.open(&searches, true, &ctx);
        let alt = Modifiers {
            alt: true,
            ..Modifiers::NONE
        };
        let (chosen, left) = frame(
            &ctx,
            &mut list,
            &mut searches,
            vec![key(Key::ArrowDown, alt)],
        );
        assert_eq!((chosen, left), (None, 0));
        assert!(!list.is_open());

        for typed in [
            egui::Event::Text("x".into()),
            egui::Event::Paste("pasted".into()),
            plain(Key::Backspace),
            plain(Key::Delete),
        ] {
            list.open(&searches, true, &ctx);
            let (chosen, left) = frame(&ctx, &mut list, &mut searches, vec![typed]);
            assert_eq!((chosen, left), (None, 1));
            assert!(!list.is_open());
        }

        // Keys that do not change the text leave it open, and are the
        // search box's as well.
        list.open(&searches, true, &ctx);
        let (_, left) = frame(&ctx, &mut list, &mut searches, vec![plain(Key::ArrowLeft)]);
        assert_eq!(left, 1);
        assert!(list.is_open());

        // A list that is shut takes no keys.
        list.close();
        let (chosen, left) = frame(&ctx, &mut list, &mut searches, vec![plain(Key::Enter)]);
        assert_eq!((chosen, left), (None, 1));
    }

    #[test]
    fn searches_are_kept_and_forgotten_from_the_keyboard() {
        let ctx = egui::Context::default();
        let mut searches = some_searches();
        let mut list = List::default();
        let command = Modifiers::COMMAND;
        let shift = Modifiers::SHIFT;

        // Keep the newest: it joins the saved ones, and stays marked.
        list.open(&searches, true, &ctx);
        let (chosen, left) = frame(&ctx, &mut list, &mut searches, vec![key(Key::D, command)]);
        assert_eq!((chosen, left), (None, 0));
        assert!(list.is_open());
        assert_eq!(texts(searches.saved()), ["kept one", "kept two", "newest"]);
        assert_eq!(texts(searches.recent()), ["older", "oldest"]);
        let (chosen, _) = frame(&ctx, &mut list, &mut searches, vec![plain(Key::Enter)]);
        assert_eq!(chosen, Some(Chosen::Search(search("newest"))));

        // Forget a recent one: the next takes its place.
        list.open(&searches, true, &ctx);
        let (chosen, left) = frame(
            &ctx,
            &mut list,
            &mut searches,
            vec![key(Key::Delete, shift)],
        );
        assert_eq!((chosen, left), (None, 0));
        assert!(list.is_open());
        assert_eq!(texts(searches.recent()), ["oldest"]);
        let (chosen, _) = frame(&ctx, &mut list, &mut searches, vec![plain(Key::Enter)]);
        assert_eq!(chosen, Some(Chosen::Search(search("oldest"))));

        // The same key on a saved one makes it a recent one again.
        list.open(&searches, true, &ctx);
        frame(
            &ctx,
            &mut list,
            &mut searches,
            vec![plain(Key::ArrowUp), key(Key::Delete, shift)],
        );
        assert_eq!(texts(searches.saved()), ["kept one", "kept two"]);
        assert_eq!(texts(searches.recent()), ["newest", "oldest"]);

        // The last line forgotten: nothing left to show.
        let mut one = Searches::default();
        one.remember(search("only"), true);
        list.open(&one, true, &ctx);
        frame(&ctx, &mut list, &mut one, vec![key(Key::Delete, shift)]);
        assert!(one.recent().is_empty());
        assert!(!list.is_open());
    }

    #[test]
    fn the_keys_for_forgetting_arrive_as_a_cut_on_windows() {
        let ctx = egui::Context::default();
        let mut searches = some_searches();
        let mut list = List::default();
        list.open(&searches, true, &ctx);
        // Shift+Delete, as that system's window hands it on.
        let (chosen, left) = frame_with(
            &ctx,
            &mut list,
            &mut searches,
            true,
            Modifiers::SHIFT,
            vec![egui::Event::Cut],
        );
        // Forgotten, the list still open, and nothing left that would cut
        // text out of the search box.
        assert_eq!((chosen, left), (None, 0));
        assert!(list.is_open());
        assert_eq!(texts(searches.recent()), ["older", "oldest"]);

        // A cut that was meant as one (Ctrl+X) is the search box's, and
        // puts the list away as all editing does.
        let (chosen, left) = frame_with(
            &ctx,
            &mut list,
            &mut searches,
            true,
            Modifiers::COMMAND,
            vec![egui::Event::Cut],
        );
        assert_eq!((chosen, left), (None, 1));
        assert!(!list.is_open());
        assert_eq!(texts(searches.recent()), ["older", "oldest"]);
    }

    #[test]
    fn a_saved_search_is_not_forgotten_where_it_cannot_become_a_recent_one() {
        let ctx = egui::Context::default();
        let mut searches = Searches::default();
        searches.save(search("kept one"));
        searches.save(search("kept two"));
        let mut list = List::default();
        // Recent searches are not remembered: only the saved ones show.
        assert!(list.open(&searches, false, &ctx));
        let (chosen, _) = frame_with(
            &ctx,
            &mut list,
            &mut searches,
            false,
            Modifiers::NONE,
            vec![key(Key::Delete, Modifiers::SHIFT)],
        );
        assert_eq!(chosen, None);
        assert!(list.is_open());
        assert_eq!(texts(searches.saved()), ["kept one", "kept two"]);
        assert!(searches.recent().is_empty());
        // Its star is the way: the key for keeping, pressed again.
        frame_with(
            &ctx,
            &mut list,
            &mut searches,
            false,
            Modifiers::NONE,
            vec![key(Key::D, Modifiers::COMMAND)],
        );
        assert_eq!(searches.saved().len(), 1);
        assert!(searches.recent().is_empty());
    }

    #[test]
    fn a_file_that_cannot_be_understood_is_put_aside_and_not_written_over() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("searches.json");
        let aside = folder.path().join("searches.json.bad");

        // Cut short, as by a full disk.
        let broken = r#"{"format":1,"saved":[{"text":"my precious sea"#;
        std::fs::write(&file, broken).unwrap();
        let mut searches = Searches::load(&file);
        assert!(searches.saved().is_empty() && searches.recent().is_empty());
        assert_eq!(std::fs::read_to_string(&aside).unwrap(), broken);
        assert!(!file.exists());
        // Life goes on in a new file.
        searches.remember(search("budget"), true);
        assert_eq!(texts(Searches::load(&file).recent()), ["budget"]);
        assert_eq!(std::fs::read_to_string(&aside).unwrap(), broken);

        // Written by a later version, in a form this one does not know.
        let later = r#"{"format":3,"saved":[{"text":"kept","scope":"photos"}]}"#;
        std::fs::write(&file, later).unwrap();
        let searches = Searches::load(&file);
        assert!(searches.saved().is_empty());
        assert_eq!(std::fs::read_to_string(&aside).unwrap(), later);
        assert!(!file.exists());

        // Something that cannot be read at all (here: a folder of that
        // name) is left as it is, and searches are remembered in memory.
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("searches.json");
        std::fs::create_dir(&file).unwrap();
        std::fs::write(file.join("inside"), "x").unwrap();
        let mut searches = Searches::load(&file);
        searches.remember(search("budget"), true);
        searches.save(search("kept"));
        assert_eq!(texts(searches.recent()), ["budget"]);
        assert_eq!(texts(searches.saved()), ["kept"]);
        assert!(file.is_dir() && file.join("inside").exists());
        assert!(!folder.path().join("searches.json.tmp").exists());
    }

    #[test]
    fn the_list_shows_saved_searches_first_and_recent_ones_if_wanted() {
        let mut searches = Searches::default();
        searches.remember(search("one"), true);
        searches.remember(search("two"), true);
        searches.save(search("kept"));
        let lines = List::lines(&searches, true);
        assert_eq!(
            lines
                .iter()
                .map(|line| (line.search.text.as_str(), line.saved))
                .collect::<Vec<_>>(),
            [("kept", true), ("two", false), ("one", false)]
        );
        let lines = List::lines(&searches, false);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].saved);
    }
}
