//! The sheet that says how to search: what can be typed into the search
//! box, and the keys of the window. It comes up with F1 or the question
//! mark next to the search box, so that nobody has to leave the program
//! to find out how to ask it for something.

use eframe::egui::{self, Align, FontId, Layout, RichText, Ui};

use crate::platform;
use crate::theme::Palette;

/// What is typed, and what it finds. Where a line shows more than one way
/// to write something, two spaces are between them.
const WORDS: &[(&str, &str)] = &[
    (
        "report 2023",
        "Both words, anywhere in the name, the path or the text of a file",
    ),
    ("\"annual report\"", "These words, one after the other"),
    (
        "budget | forecast",
        "Either of them (also: budget OR forecast)",
    ),
    (
        "report -draft",
        "Without this word (also: !draft, NOT draft)",
    ),
    (
        "rep*t  b?dget  *.pdf",
        "* stands for any characters, ? for one",
    ),
    ("*balance*", "Inside words too: finds fetchAccountBalance"),
    (
        "src/main",
        "A word with a / is looked for in the whole path",
    ),
];

const FILTERS: &[(&str, &str)] = &[
    (
        "ext:pdf  ext:doc;docx",
        "Files with one of these extensions",
    ),
    (
        "type:image  type:audio;video",
        "Files of a kind: folder, doc, pdf, sheet, slides, text, code, image, audio, \
         video, archive, exe, ebook",
    ),
    ("ext:!wav  type:!folder", "All but these"),
    ("name:invoice", "In the name of the file only"),
    ("path:projects", "Anywhere in its path"),
    ("content:invoice", "In the text of files only"),
    (
        "in:video  in:~/Music",
        "Only what is in a folder of that name, or in that one folder",
    ),
    ("folder:  file:", "Only folders, only files"),
    (
        "size:>10mb  size:1kb..5mb",
        "By size (also: empty, tiny, small, medium, large, huge)",
    ),
    (
        "modified:today  modified:7d",
        "By when it was last changed: yesterday, thisweek, lastmonth, 2w, 6m, 1y",
    ),
    ("modified:2024-03", "In a month; so in a year, or on a day"),
    ("modified:2024-01..2024-06", "Between the two"),
    ("regex:^IMG_\\d+", "A regular expression"),
];

/// What else is worth knowing, in sentences.
const NOTES: &[&str] = &[
    "Words are found by their beginning: repo finds report. In a file name a word may be \
     anywhere.",
    "A search that finds nothing is tried again with similar words (recieve finds receive), \
     and with the word inside other words. A note above the results says so.",
    "After type: and ext: a list shows what can be written there; Tab writes out the first.",
];

/// The keys of the window: (keys, what they do). `Cmd` stands for the key
/// that makes a shortcut here.
const KEYS: &[(&str, &str)] = &[
    ("Enter", "Open what is selected, or the first result"),
    ("Cmd+Enter", "Show it where it is kept"),
    (
        "\u{2191} \u{2193}",
        "Move through the results (with Shift: select more)",
    ),
    ("Cmd+C", "Copy the selected files"),
    ("Cmd+Shift+C", "Copy their full paths"),
    ("Cmd+X", "Cut the selected files, to move them"),
    ("Cmd+V", "Move what was cut into the selected folder"),
    ("Cmd+Z", "Take that move back (for two minutes)"),
    ("F2", "Rename the selected file"),
    ("\u{2191} in the search box", "Recent and saved searches"),
    ("Cmd+D", "Keep this search, or no longer"),
    ("Cmd+P", "Show or hide the preview"),
    ("F3", "Next match in the preview (Shift+F3: the one before)"),
    ("Esc", "Clear the search (first: no longer cut)"),
    ("Cmd+,", "Settings"),
    ("F1", "This sheet"),
];

/// The examples of a line, one by one.
fn examples(line: &str) -> impl Iterator<Item = &str> {
    line.split("  ").filter(|example| !example.is_empty())
}

/// The sheet, shown or not.
#[derive(Default)]
pub struct Help {
    open: bool,
}

impl Help {
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn toggle(&mut self) {
        self.open = !self.open;
    }

    /// Show the sheet if it is open. Returns an example that was clicked,
    /// to be searched for.
    pub fn ui(&mut self, ctx: &egui::Context, palette: &Palette) -> Option<String> {
        if !self.open {
            return None;
        }
        // The key that brought it up puts it away again.
        if ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::F1)) {
            self.open = false;
            return None;
        }
        let mut close = false;
        let mut chosen: Option<String> = None;
        let frame = egui::Frame::popup(&ctx.global_style()).inner_margin(egui::Margin::same(18));
        let modal = egui::Modal::new(egui::Id::unique("help")).frame(frame);
        let space = ctx.content_rect();
        let response = modal.show(ctx, |ui| {
            ui.set_width(680.0_f32.min(space.width() - 72.0));
            ui.horizontal(|ui| {
                ui.heading("How to search");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                });
            });
            ui.add_space(6.0);
            // (As high as the window lets it be, whatever height the
            // toolkit gave the sheet the first time.)
            let height = (space.height() - 150.0).max(160.0);
            egui::ScrollArea::vertical()
                .min_scrolled_height(height)
                .max_height(height)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    table(ui, palette, &mut chosen);
                    ui.add_space(8.0);
                    for note in NOTES {
                        ui.label(RichText::new(*note).size(12.5).color(palette.dim));
                        ui.add_space(2.0);
                    }
                    section(ui, "Keys", palette);
                    egui::Grid::new("help-keys")
                        .num_columns(2)
                        .spacing([18.0, 5.0])
                        .show(ui, |ui| {
                            for (keys, does) in KEYS {
                                ui.label(
                                    RichText::new(keys.replace("Cmd", platform::CMD)).strong(),
                                );
                                ui.label(RichText::new(*does).color(palette.dim));
                                ui.end_row();
                            }
                        });
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("Click an example to search for it.")
                            .size(12.0)
                            .color(palette.faint),
                    );
                });
        });
        if close || chosen.is_some() || response.should_close() {
            self.open = false;
        }
        chosen
    }
}

fn section(ui: &mut Ui, title: &str, palette: &Palette) {
    ui.add_space(10.0);
    ui.label(RichText::new(title).size(12.0).color(palette.faint));
    ui.add_space(3.0);
}

/// The examples and what they find, the words and then the filters, in
/// columns that go through both. An example that is clicked goes to
/// `chosen`.
fn table(ui: &mut Ui, palette: &Palette, chosen: &mut Option<String>) {
    egui::Grid::new("help-examples")
        .num_columns(2)
        .spacing([18.0, 5.0])
        .show(ui, |ui| {
            for (title, lines) in [("Words", WORDS), ("Filters", FILTERS)] {
                ui.vertical(|ui| section(ui, title, palette));
                ui.end_row();
                for (line, finds) in lines {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        for example in examples(line) {
                            let text = RichText::new(example).font(FontId::monospace(13.0));
                            let link = ui
                                .add(egui::Label::new(text).sense(egui::Sense::click()))
                                .on_hover_cursor(egui::CursorIcon::PointingHand);
                            if link.clicked() {
                                *chosen = Some(example.to_string());
                            }
                        }
                    });
                    ui.add(egui::Label::new(RichText::new(*finds).color(palette.dim)).wrap());
                    ui.end_row();
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use anything_core::query::{self, AtomKind, Now, SearchOptions};

    /// The sheet must not promise what the search does not understand.
    #[test]
    fn every_example_is_a_search_the_program_understands() {
        let options = SearchOptions::default();
        let mut seen = 0;
        for (line, finds) in WORDS.iter().chain(FILTERS) {
            assert!(!finds.is_empty());
            for example in examples(line) {
                seen += 1;
                let parsed = query::parse(example, &options, Now::system());
                assert!(
                    parsed.warnings.is_empty(),
                    "{example}: {:?}",
                    parsed.warnings
                );
                // `folder:` and `file:` ask for something too.
                assert!(!parsed.is_empty(), "{example}");
            }
        }
        assert!(seen > WORDS.len() + FILTERS.len());
        // The filters are understood as filters, and not as words.
        for (line, _) in FILTERS {
            for example in examples(line) {
                let parsed = query::parse(example, &options, Now::system());
                let is_word = parsed.atoms().any(
                    |atom| matches!(&atom.kind, AtomKind::Text { text, .. } if text.contains(':')),
                );
                assert!(!is_word, "{example}");
            }
        }
    }

    #[test]
    fn examples_on_a_line_are_told_apart() {
        let all = |line: &'static str| examples(line).collect::<Vec<_>>();
        assert_eq!(all("report 2023"), ["report 2023"]);
        assert_eq!(all("rep*t  b?dget  *.pdf"), ["rep*t", "b?dget", "*.pdf"]);
        assert_eq!(all("folder:  file:"), ["folder:", "file:"]);
    }
}
