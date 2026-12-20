//! What can be written after `type:` and `ext:`, offered while it is typed.
//!
//! Nobody remembers whether pictures are `image` or `picture`, or which
//! extensions the files here have. So while a value of one of these two
//! filters is being typed in the search box, a short list under it shows
//! what there is: the kinds of files for `type:`, and for `ext:` the
//! extensions of the files in the index, the most common first. Tab
//! writes out the first of them, a click any of them, and typing on
//! narrows the list.
//!
//! The list takes no other key than Tab and Escape: the arrows and Enter
//! go on meaning the results, which are what the search box is for.

use anything_core::engine::Engine;
use anything_core::text::format_count;
use eframe::egui::{self, pos2, vec2, Align2, FontId, Key, Modifiers, Pos2, Sense, Ui};

use crate::theme::Palette;

/// The filters whose values there is a list of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    Type,
    Ext,
}

/// A value of such a filter, as far as it has been typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Typing {
    pub filter: Filter,
    /// Where the value begins and ends in the text of the search (bytes).
    pub start: usize,
    pub end: usize,
    /// What is there of it, in small letters.
    pub typed: String,
}

/// The value that is being typed at `cursor` (counted in characters), if
/// that is where a value of one of the filters ends: `type:im`, and the
/// last of several, `ext:pdf;do`. Not in the middle of a word, and not in
/// quotes, where every character is meant as it stands.
pub fn typing(text: &str, cursor: usize) -> Option<Typing> {
    let end = text
        .char_indices()
        .nth(cursor)
        .map_or(text.len(), |(at, _)| at);
    if text[end..]
        .chars()
        .next()
        .is_some_and(|next| !next.is_whitespace())
    {
        return None;
    }
    let word_start = text[..end]
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace())
        .map_or(0, |(at, space)| at + space.len_utf8());
    let word = &text[word_start..end];
    // In quotes, or with a quote in it.
    if word.contains('"') || text[..end].matches('"').count() % 2 == 1 {
        return None;
    }
    // `-type:` and `!type:` leave out what the filter says.
    let word = word.strip_prefix(['-', '!']).unwrap_or(word);
    let (key, value) = word.split_once(':')?;
    let filter = match key.to_ascii_lowercase().as_str() {
        "type" | "kind" => Filter::Type,
        "ext" | "extension" => Filter::Ext,
        _ => return None,
    };
    // The last of several, without what says "not this one".
    let item = value.rsplit([',', ';']).next().unwrap_or(value);
    let mut item = item.strip_prefix('!').unwrap_or(item);
    if filter == Filter::Ext {
        // `ext:.pdf` and `ext:*.pdf` are understood as well.
        item = item.strip_prefix("*.").unwrap_or(item);
        item = item.strip_prefix('.').unwrap_or(item);
    }
    Some(Typing {
        filter,
        start: end - item.len(),
        end,
        typed: item.to_lowercase(),
    })
}

/// Something to write there, and what it means.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub value: String,
    pub note: String,
}

/// The kinds of files: what is written for each, what it is, and what
/// else the search understands as the same.
const KINDS: [(&str, &str, &[&str]); 14] = [
    ("folder", "Folders", &["folders", "dir", "directory"]),
    ("file", "Files of any kind, and no folders", &["files"]),
    (
        "doc",
        "Documents: also PDFs, spreadsheets, presentations, e-books",
        &["docs", "document", "documents", "word"],
    ),
    ("pdf", "PDF documents", &[]),
    (
        "sheet",
        "Spreadsheets",
        &["sheets", "spreadsheet", "spreadsheets", "excel"],
    ),
    (
        "slides",
        "Presentations",
        &["presentation", "presentations", "powerpoint"],
    ),
    ("text", "Plain text", &["txt"]),
    ("code", "Source code", &["source"]),
    (
        "image",
        "Pictures",
        &["images", "picture", "pictures", "pic", "photo", "photos"],
    ),
    ("audio", "Music and other sound", &["music", "sound"]),
    ("video", "Films and clips", &["videos", "movie", "movies"]),
    (
        "archive",
        "Zip files and other archives",
        &["archives", "zip", "compressed"],
    ),
    (
        "exe",
        "Programs",
        &["executable", "executables", "app", "program"],
    ),
    ("ebook", "E-books", &["ebooks", "book", "books"]),
];

/// The kinds that begin with what was typed, and after them the ones that
/// another word for them begins with: `pic` is `image`.
pub fn kinds(typed: &str) -> Vec<Candidate> {
    let candidate = |(value, note, _): &(&str, &str, &[&str])| Candidate {
        value: value.to_string(),
        note: note.to_string(),
    };
    let by_name = KINDS.iter().filter(|(value, ..)| value.starts_with(typed));
    let by_another = KINDS.iter().filter(|(value, _, others)| {
        !value.starts_with(typed) && others.iter().any(|other| other.starts_with(typed))
    });
    by_name.chain(by_another).map(candidate).collect()
}

/// So many extensions are offered at once.
const EXTENSIONS_SHOWN: usize = 8;

/// The extensions that begin with what was typed, of `counted` (each with
/// how many files have it, the most common first): the one that was typed
/// in full first, then the most common.
pub fn extensions(typed: &str, counted: &[(String, usize)]) -> Vec<Candidate> {
    let mut found: Vec<&(String, usize)> = counted
        .iter()
        .filter(|(ext, _)| ext.starts_with(typed))
        .collect();
    // (Stable: the others stay in their order.)
    found.sort_by_key(|(ext, _)| ext != typed);
    found
        .into_iter()
        .take(EXTENSIONS_SHOWN)
        .map(|(ext, files)| Candidate {
            value: ext.clone(),
            note: match files {
                1 => "1 file".to_string(),
                files => format!("{} files", format_count(*files as u64)),
            },
        })
        .collect()
}

/// Write `value` where the value that was being typed is. Returns where
/// the cursor belongs afterwards (in characters): behind the space after
/// it, which is added at the end of the text, so that typing goes on with
/// the next word.
pub fn write(text: &mut String, typing: &Typing, value: &str) -> usize {
    text.replace_range(typing.start..typing.end, value);
    let after = typing.start + value.len();
    if after == text.len() {
        text.push(' ');
    }
    text[..after].chars().count() + 1
}

/// The list under the search box.
#[derive(Default)]
pub struct List {
    shown: Option<Shown>,
    /// The text of the search when the list was put away with Escape: it
    /// stays away until the text is another.
    put_away: Option<String>,
    /// The extensions of the files in the index, and the state of the
    /// index (its count of changes) that they were counted in.
    counted: Option<(u64, Vec<(String, usize)>)>,
    /// What the list was last worked out for: the text, and the cursor.
    worked_out_for: Option<(String, usize)>,
}

struct Shown {
    typing: Typing,
    candidates: Vec<Candidate>,
}

/// One was chosen from the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Taken {
    pub typing: Typing,
    pub value: String,
}

const LINE_HEIGHT: f32 = 26.0;

impl List {
    pub fn is_open(&self) -> bool {
        self.shown.is_some()
    }

    pub fn close(&mut self) {
        self.shown = None;
        self.worked_out_for = None;
    }

    /// Where in `text` the value begins that the open list is for, in
    /// characters: the list belongs under it.
    pub fn begins_at(&self, text: &str) -> Option<usize> {
        let shown = self.shown.as_ref()?;
        text.get(..shown.typing.start)
            .map(|before| before.chars().count())
    }

    /// Work out what to show for the text of the search box and the place
    /// of its cursor (in characters; `None` when the box is not where the
    /// typing goes, or text is marked in it).
    pub fn update(&mut self, text: &str, cursor: Option<usize>, engine: &Engine) {
        let Some(cursor) = cursor else {
            self.close();
            return;
        };
        if self.put_away.as_deref().is_some_and(|away| away != text) {
            self.put_away = None;
        }
        if self.put_away.is_some() {
            self.shown = None;
            return;
        }
        // Nothing moved: what is shown stays.
        if self
            .worked_out_for
            .as_ref()
            .is_some_and(|(for_text, at)| for_text == text && *at == cursor)
        {
            return;
        }
        self.worked_out_for = Some((text.to_string(), cursor));
        let Some(typing) = typing(text, cursor) else {
            self.shown = None;
            return;
        };
        let candidates = match typing.filter {
            Filter::Type => kinds(&typing.typed),
            Filter::Ext => {
                let now = engine.change_count();
                if self.counted.as_ref().is_none_or(|(at, _)| *at != now) {
                    // (Where the files cannot be counted this moment, the
                    // count of before will do.)
                    if let Some(counted) = engine.extension_counts() {
                        self.counted = Some((now, counted));
                    }
                }
                let counted = self.counted.as_ref().map(|(_, counted)| counted.as_slice());
                extensions(&typing.typed, counted.unwrap_or_default())
            }
        };
        self.shown = settle(typing, candidates);
    }

    /// The keys of the open list, taken before anything else sees them:
    /// Tab writes out the first of the list, Escape puts the list away.
    /// `text` is the search as it stands.
    pub fn keys(&mut self, ctx: &egui::Context, text: &str) -> Option<Taken> {
        let shown = self.shown.as_ref()?;
        let (mut take, mut away) = (false, false);
        ctx.input_mut(|input| {
            take = input.consume_key(Modifiers::NONE, Key::Tab);
            away = input.consume_key(Modifiers::NONE, Key::Escape);
        });
        if take {
            let taken = Taken {
                typing: shown.typing.clone(),
                value: shown.candidates[0].value.clone(),
            };
            self.close();
            return Some(taken);
        }
        if away {
            self.put_away = Some(text.to_string());
            self.close();
        }
        None
    }

    /// Show the open list with its upper left corner at `at`, which is
    /// under the value that is being typed.
    pub fn ui(&mut self, ctx: &egui::Context, at: Pos2, palette: &Palette) -> Option<Taken> {
        let shown = self.shown.as_ref()?;
        let mut clicked: Option<usize> = None;
        let widest = shown
            .candidates
            .iter()
            .map(|candidate| candidate.value.chars().count() + candidate.note.chars().count())
            .max()
            .unwrap_or(0);
        let width = (widest as f32 * 7.5 + 110.0).clamp(240.0, 460.0);
        egui::Area::new(egui::Id::unique("completions"))
            .order(egui::Order::Foreground)
            .fixed_pos(at)
            .constrain(true)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style())
                    .inner_margin(egui::Margin::same(6))
                    .show(ui, |ui| {
                        ui.set_width(width);
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for (index, candidate) in shown.candidates.iter().enumerate() {
                            if line_ui(ui, candidate, index == 0, palette) {
                                clicked = Some(index);
                            }
                        }
                    });
            });
        let taken = clicked.map(|index| Taken {
            typing: shown.typing.clone(),
            value: shown.candidates[index].value.clone(),
        });
        if taken.is_some() {
            self.close();
        }
        taken
    }
}

/// What to show for these candidates: nothing where there are none, and
/// nothing where the one there is has been typed in full already.
fn settle(typing: Typing, candidates: Vec<Candidate>) -> Option<Shown> {
    match candidates.as_slice() {
        [] => None,
        [only] if only.value == typing.typed => None,
        _ => Some(Shown { typing, candidates }),
    }
}

/// One line of the list; the first says which key writes it out. Returns
/// whether it was clicked.
fn line_ui(ui: &mut Ui, candidate: &Candidate, first: bool, palette: &Palette) -> bool {
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), LINE_HEIGHT), Sense::click());
    if !ui.is_rect_visible(rect) {
        return response.clicked();
    }
    if response.hovered() {
        let fill = ui.visuals().selection.bg_fill.gamma_multiply(0.55);
        ui.painter().rect_filled(rect, 5.0, fill);
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let painter = ui.painter();
    let text_color = ui.visuals().text_color();
    let middle = rect.center().y;
    let value = painter.layout_no_wrap(
        candidate.value.clone(),
        FontId::proportional(14.0),
        text_color,
    );
    let mut left = rect.left() + 8.0;
    painter.galley(
        Align2::LEFT_CENTER
            .anchor_size(pos2(left, middle), value.size())
            .min,
        value.clone(),
        text_color,
    );
    left += value.size().x.max(64.0) + 12.0;
    let mut right = rect.right() - 8.0;
    if first {
        let key = painter.layout_no_wrap("Tab".into(), FontId::proportional(11.5), palette.faint);
        right -= key.size().x;
        painter.galley(
            Align2::LEFT_CENTER
                .anchor_size(pos2(right, middle), key.size())
                .min,
            key,
            palette.faint,
        );
        right -= 10.0;
    }
    let mut job = egui::text::LayoutJob::simple_singleline(
        candidate.note.clone(),
        FontId::proportional(12.5),
        palette.dim,
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width((right - left).max(20.0));
    let note = painter.layout_job(job);
    painter.galley(
        Align2::LEFT_CENTER
            .anchor_size(pos2(left, middle), note.size())
            .min,
        note,
        palette.dim,
    );
    response.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;
    use anything_core::filetypes::Category;

    /// The value being typed at the end of `text`: which filter, and what
    /// of the text it is.
    fn at_end(text: &str) -> Option<(Filter, &str, String)> {
        let found = typing(text, text.chars().count())?;
        assert_eq!(found.end, text.len());
        Some((found.filter, &text[found.start..found.end], found.typed))
    }

    #[test]
    fn a_value_is_being_typed_only_after_one_of_the_filters() {
        let kind = |text: &'static str, value: &'static str| {
            assert_eq!(
                at_end(text),
                Some((Filter::Type, value, value.to_lowercase())),
                "{text}"
            );
        };
        let ext = |text: &'static str, value: &'static str| {
            assert_eq!(
                at_end(text),
                Some((Filter::Ext, value, value.to_lowercase())),
                "{text}"
            );
        };
        kind("type:", "");
        kind("type:im", "im");
        kind("report type:IM", "IM");
        kind("report\ttype:im", "im");
        kind("kind:im", "im");
        kind("TYPE:im", "im");
        ext("ext:", "");
        ext("ext:pd", "pd");
        ext("extension:pd", "pd");
        // The last of several, and one that is to be left out.
        ext("ext:pdf;do", "do");
        ext("ext:pdf,docx,", "");
        ext("ext:!wa", "wa");
        ext("ext:mp3;!wa", "wa");
        kind("type:audio;vi", "vi");
        kind("-type:fo", "fo");
        kind("!type:fo", "fo");
        // With the dot, as it is on the file.
        ext("ext:.pd", "pd");
        ext("ext:*.pd", "pd");
        ext("ext:é", "é");

        for nothing in [
            "",
            "report",
            "type",
            "type: ",
            "type:image ",
            "name:im",
            "size:>1",
            "retype:im",
            "\"type:im",
            "type:\"im",
            "in:\"my type:im",
            "\"annual report type:im",
        ] {
            assert_eq!(at_end(nothing), None, "{nothing:?}");
        }
    }

    #[test]
    fn the_value_is_the_one_the_cursor_is_at_the_end_of() {
        let text = "type:im report ext:pd";
        // Behind `type:im`, with more text after a space.
        let first = typing(text, 7).unwrap();
        assert_eq!((first.filter, first.start, first.end), (Filter::Type, 5, 7));
        // In the middle of a word nothing is offered: it is being changed.
        assert_eq!(typing(text, 6), None);
        assert_eq!(typing(text, 3), None);
        // Behind a plain word.
        assert_eq!(typing(text, 14), None);
        // Characters of more than one byte before it are counted as one.
        let text = "é type:im";
        let found = typing(text, 9).unwrap();
        assert_eq!(&text[found.start..found.end], "im");
        // A cursor that is nowhere in the text is at its end.
        assert_eq!(
            typing("ext:p", 99).map(|found| found.typed),
            Some("p".into())
        );
    }

    fn values(candidates: &[Candidate]) -> Vec<&str> {
        candidates
            .iter()
            .map(|candidate| candidate.value.as_str())
            .collect()
    }

    #[test]
    fn kinds_are_found_by_their_beginning_and_by_other_words_for_them() {
        assert_eq!(kinds("").len(), KINDS.len());
        assert_eq!(values(&kinds("")).first(), Some(&"folder"));
        assert_eq!(values(&kinds("im")), ["image"]);
        assert_eq!(values(&kinds("pic")), ["image"]);
        assert_eq!(values(&kinds("mus")), ["audio"]);
        // By its name before by another word for it.
        assert_eq!(values(&kinds("s")), ["sheet", "slides", "code", "audio"]);
        assert_eq!(values(&kinds("f")), ["folder", "file"]);
        assert_eq!(values(&kinds("d")), ["doc", "folder"]);
        assert!(kinds("nothing").is_empty());
    }

    /// The list must not promise what the search does not understand.
    #[test]
    fn every_kind_that_is_offered_is_one_the_search_knows() {
        for (value, note, others) in KINDS {
            let meant = Category::parse(value).unwrap_or_else(|| panic!("{value}"));
            assert!(!note.is_empty());
            for other in others {
                assert_eq!(Category::parse(other).as_ref(), Some(&meant), "{other}");
            }
        }
        // And every kind there is can be reached from the list.
        let mut reached: Vec<Category> = KINDS
            .iter()
            .flat_map(|(value, ..)| Category::parse(value).unwrap())
            .collect();
        reached.sort_by_key(|category| *category as u8);
        reached.dedup();
        assert_eq!(reached.len(), Category::ALL.len());
    }

    #[test]
    fn extensions_are_offered_by_how_many_files_have_them() {
        let counted: Vec<(String, usize)> = [
            ("jpg", 5000),
            ("pdf", 1200),
            ("png", 800),
            ("py", 300),
            ("ps", 2),
            ("p", 1),
        ]
        .map(|(ext, files)| (ext.to_string(), files))
        .to_vec();
        let offered = extensions("p", &counted);
        // What was typed in full is first; then the most common.
        assert_eq!(values(&offered), ["p", "pdf", "png", "py", "ps"]);
        assert_eq!(offered[0].note, "1 file");
        assert_eq!(offered[1].note, "1,200 files");
        assert_eq!(values(&extensions("pd", &counted)), ["pdf"]);
        assert_eq!(values(&extensions("", &counted))[0], "jpg");
        assert!(extensions("x", &counted).is_empty());
        // No more than fit under the search box.
        let many: Vec<(String, usize)> = (0..40).map(|n| (format!("a{n}"), 100 - n)).collect();
        assert_eq!(extensions("a", &many).len(), EXTENSIONS_SHOWN);
    }

    #[test]
    fn the_list_is_not_shown_for_what_is_complete() {
        let shows = |text: &str| -> Option<Vec<String>> {
            let found = typing(text, text.chars().count())?;
            let candidates = kinds(&found.typed);
            settle(found, candidates).map(|shown| {
                shown
                    .candidates
                    .into_iter()
                    .map(|candidate| candidate.value)
                    .collect()
            })
        };
        assert_eq!(shows("type:im"), Some(vec!["image".to_string()]));
        // Written out: nothing to add.
        assert_eq!(shows("type:image"), None);
        assert_eq!(shows("type:nothing"), None);
        // Another word for it: the list says what it is.
        assert_eq!(shows("type:picture"), Some(vec!["image".to_string()]));
        // Complete, and the beginning of another.
        assert_eq!(
            shows("type:f"),
            Some(vec!["folder".to_string(), "file".to_string()])
        );
    }

    #[test]
    fn a_value_is_written_where_it_was_being_typed() {
        let written = |text: &str, cursor: usize, value: &str| -> (String, usize) {
            let mut text = text.to_string();
            let found = typing(&text, cursor).unwrap();
            let cursor = write(&mut text, &found, value);
            (text, cursor)
        };
        // At the end: a space follows, and the cursor is behind it.
        assert_eq!(written("type:im", 7, "image"), ("type:image ".into(), 11));
        assert_eq!(
            written("report ext:", 11, "pdf"),
            ("report ext:pdf ".into(), 15)
        );
        // Capital letters that were typed give way to the value.
        assert_eq!(written("type:IM", 7, "image"), ("type:image ".into(), 11));
        // One of several, and one that is left out: the rest stays.
        assert_eq!(
            written("ext:pdf;!do", 11, "docx"),
            ("ext:pdf;!docx ".into(), 14)
        );
        // Before other words: no second space, the cursor behind the one
        // that is there.
        assert_eq!(
            written("type:im report", 7, "image"),
            ("type:image report".into(), 11)
        );
        // Characters of more than one byte are counted as one.
        assert_eq!(written("é ext:p", 7, "pdf"), ("é ext:pdf ".into(), 10));
    }

    fn frame(ctx: &egui::Context, list: &mut List, text: &str, pressed: Key) -> Option<Taken> {
        ctx.begin_pass(egui::RawInput {
            events: vec![egui::Event::Key {
                key: pressed,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
            ..Default::default()
        });
        let taken = list.keys(ctx, text);
        // (Nothing is drawn here; the font picture that the toolkit has
        // ready for whoever draws must be let go of by name.)
        ctx.end_pass().textures_delta.clear();
        taken
    }

    fn open_for(text: &str) -> List {
        let found = typing(text, text.chars().count()).unwrap();
        let candidates = kinds(&found.typed);
        List {
            shown: settle(found, candidates),
            ..Default::default()
        }
    }

    #[test]
    fn tab_writes_out_the_first_and_escape_puts_the_list_away() {
        let ctx = egui::Context::default();
        let mut list = open_for("type:s");
        assert!(list.is_open());
        // Keys that are not the list's are left alone.
        assert_eq!(frame(&ctx, &mut list, "type:s", Key::ArrowDown), None);
        assert_eq!(frame(&ctx, &mut list, "type:s", Key::Enter), None);
        assert!(list.is_open());
        let taken = frame(&ctx, &mut list, "type:s", Key::Tab).unwrap();
        assert_eq!(taken.value, "sheet");
        assert_eq!((taken.typing.start, taken.typing.end), (5, 6));
        assert!(!list.is_open());
        // A list that is shut takes no key.
        assert_eq!(frame(&ctx, &mut list, "type:s", Key::Tab), None);

        let mut list = open_for("type:s");
        assert_eq!(frame(&ctx, &mut list, "type:s", Key::Escape), None);
        assert!(!list.is_open());
        assert_eq!(list.put_away.as_deref(), Some("type:s"));
    }
}
