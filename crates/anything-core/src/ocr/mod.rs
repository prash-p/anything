//! Text recognition (OCR): reading the words in scanned documents and
//! pictures.
//!
//! Anything does not bring a recogniser of its own. On Windows and on
//! macOS it uses the one that is part of the system; elsewhere, and where
//! the system's is of no use, it runs [Tesseract] when that is installed.
//! A program that is built around the engine can bring one along
//! ([`HostRecognizer`]): the Android app does, where the recogniser is
//! reached through the Java virtual machine. Without any, scans and
//! pictures are simply found by their names, as before.
//!
//! A page is turned into a grey picture ([`picture`]), read by the
//! recogniser, and comes back as lines of [`Word`]s that know where they
//! stand on the page. Recognition is slow — seconds for a page — so results
//! are kept ([`cache`]) and survive moving a file as well as rebuilding the
//! index.
//!
//! [Tesseract]: https://github.com/tesseract-ocr/tesseract

pub mod cache;
pub(crate) mod picture;
mod tesseract;
#[cfg(target_os = "macos")]
mod vision;
#[cfg(windows)]
mod winrt;

use std::path::{Path, PathBuf};

use crate::extract::{clean_text, extract_document, ExtractError, ExtractOptions, PAGE_BREAK};
use crate::filetypes::ContentKind;

/// Positions are stored in this many parts of the page's width and height.
pub const UNITS: u32 = 10_000;

/// A recognised word and where it is on the page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Word {
    pub text: String,
    /// Left, top, width and height, in [`UNITS`] of the page's width (left,
    /// width) and height (top, height).
    pub rect: [u16; 4],
}

/// The words of one page, line by line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageText {
    pub lines: Vec<Vec<Word>>,
}

impl PageText {
    pub fn is_empty(&self) -> bool {
        self.lines.iter().all(|line| line.is_empty())
    }

    pub fn word_count(&self) -> usize {
        self.lines.iter().map(Vec::len).sum()
    }

    /// The page as plain text.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for line in self.lines.iter().filter(|line| !line.is_empty()) {
            if !out.is_empty() {
                out.push('\n');
            }
            for (i, word) in line.iter().enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                out.push_str(&word.text);
            }
        }
        out
    }

    /// Write the page as text lines: `w left top width height word` for a
    /// word, `l` at the end of a line.
    pub fn encode(&self, out: &mut String) {
        use std::fmt::Write;
        for line in self.lines.iter().filter(|line| !line.is_empty()) {
            for word in line {
                let [x, y, w, h] = word.rect;
                let _ = writeln!(out, "w {x} {y} {w} {h} {}", word.text);
            }
            out.push_str("l\n");
        }
    }

    /// Read what [`Self::encode`] wrote. `None` when it is something else.
    pub fn decode(text: &str) -> Option<PageText> {
        let mut page = PageText::default();
        let mut line = Vec::new();
        for record in text.lines() {
            if record == "l" {
                if !line.is_empty() {
                    page.lines.push(std::mem::take(&mut line));
                }
                continue;
            }
            let mut fields = record.splitn(6, ' ');
            if fields.next() != Some("w") {
                return None;
            }
            let mut rect = [0u16; 4];
            for value in &mut rect {
                *value = fields.next()?.parse().ok()?;
            }
            let word = fields.next()?;
            if word.is_empty() {
                return None;
            }
            line.push(Word {
                text: word.to_string(),
                rect,
            });
        }
        if !line.is_empty() {
            page.lines.push(line);
        }
        Some(page)
    }
}

/// A word as a recogniser reports it: in pixels of the picture it was given.
pub(crate) struct RawWord {
    pub text: String,
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
}

/// Build a page from lines of words measured in a picture of the given
/// size. Words are cleaned of whitespace; empty ones are dropped.
pub(crate) fn page_from_raw(lines: Vec<Vec<RawWord>>, width: u32, height: u32) -> PageText {
    let (width, height) = (width.max(1) as f32, height.max(1) as f32);
    let scale = |value: f32, full: f32| -> u16 {
        ((value / full) * UNITS as f32)
            .round()
            .clamp(0.0, UNITS as f32) as u16
    };
    let mut page = PageText::default();
    for raw_line in lines {
        let mut line = Vec::new();
        for raw in raw_line {
            let text: String = raw
                .text
                .chars()
                .filter(|c| !c.is_whitespace() && !c.is_control())
                .collect();
            if text.is_empty() {
                continue;
            }
            line.push(Word {
                text,
                rect: [
                    scale(raw.left, width),
                    scale(raw.top, height),
                    scale(raw.width, width),
                    scale(raw.height, height),
                ],
            });
        }
        if !line.is_empty() {
            page.lines.push(line);
        }
    }
    page
}

/// The picture a [`HostRecognizer`] is given: grey, one byte per pixel,
/// rows from the top.
#[derive(Clone, Copy, Debug)]
pub struct GrayPicture<'a> {
    pub width: u32,
    pub height: u32,
    pub pixels: &'a [u8],
}

/// A word as a [`HostRecognizer`] found it, measured in pixels of the
/// picture it was given.
#[derive(Clone, Debug, PartialEq)]
pub struct FoundWord {
    pub text: String,
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
}

/// A recogniser that the program around the engine brings along, where
/// neither the system's nor Tesseract can be reached from here.
///
/// It is called on the engine's reading threads, several at a time if the
/// configuration asks for that, and always in this process: there is no
/// handing it to a worker.
pub trait HostRecognizer: Send + Sync {
    /// The words of a picture, line by line, read in `languages` (which
    /// are of those the recogniser was said to have). An error is a page
    /// that could not be read; the next one is tried all the same.
    fn recognize(
        &self,
        picture: GrayPicture<'_>,
        languages: &[String],
    ) -> Result<Vec<Vec<FoundWord>>, String>;
}

/// A [`HostRecognizer`] as a backend: two are the same when they are one.
#[derive(Clone)]
struct Hosted(std::sync::Arc<dyn HostRecognizer>);

impl std::fmt::Debug for Hosted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Hosted")
    }
}

impl PartialEq for Hosted {
    fn eq(&self, other: &Hosted) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Hosted {}

/// What reads the text.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Backend {
    /// The `tesseract` program.
    Tesseract {
        exe: PathBuf,
        /// It can tell which way up a page is.
        orientation: bool,
    },
    /// `Windows.Media.Ocr`.
    Windows,
    /// The Vision framework.
    MacOs,
    /// What the program around the engine brought along.
    Host(Hosted),
}

/// A recogniser found on this computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recognizer {
    backend: Backend,
    /// For people: "Tesseract 5.3.4", "Windows".
    pub name: String,
    /// The languages it can read, as it names them (`eng`, `en-US`).
    pub available: Vec<String>,
}

/// The text of a document page by page, into which what was recognised on
/// its scanned pages is put.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pages(Vec<String>);

impl Pages {
    /// `text` as extraction returns it, with [`PAGE_BREAK`]s between pages.
    pub fn of(text: &str) -> Pages {
        Pages(text.split(PAGE_BREAK).map(str::to_string).collect())
    }

    /// Put what was read on a scanned page (counted from 0) where it
    /// belongs. What the page has as text of its own (a stamp, a page
    /// number over the scan) stays in front of it.
    pub fn fill(&mut self, page: u32, read: &str) {
        if read.trim().is_empty() {
            return;
        }
        let index = page as usize;
        if self.0.len() <= index {
            self.0.resize(index + 1, String::new());
        }
        let slot = &mut self.0[index];
        if slot.trim().is_empty() {
            slot.clear();
        } else {
            slot.push('\n');
        }
        slot.push_str(read);
    }

    /// The document's text, pages separated by [`PAGE_BREAK`], of at most
    /// `max_bytes`.
    pub fn into_text(self, max_bytes: usize) -> String {
        let mut separator = [0; 4];
        clean_text(
            self.0.join(PAGE_BREAK.encode_utf8(&mut separator)),
            max_bytes,
        )
    }
}

/// What a document says, scans included: its own text with the pages that
/// are pictures of text read by `recognizer`. Without the engine and its
/// memory; for looking at single files.
///
/// `progress` is told the page being read and how many there are to read
/// (both counted from 1). Returns the text and the number of pages read.
pub fn read_file(
    path: &Path,
    kind: ContentKind,
    options: &ExtractOptions,
    recognizer: &Recognizer,
    languages: &[String],
    mut progress: impl FnMut(u32, u32),
) -> Result<(String, u32), ExtractError> {
    let (mut pages, mut wanted) = if kind == ContentKind::Image {
        (Pages::default(), vec![0])
    } else {
        let document = extract_document(path, kind, options)?;
        (Pages::of(&document.text), document.scanned_pages)
    };
    let mut next = 0;
    let mut failure = None;
    let mut read = 0;
    while next < wanted.len() {
        let page = wanted[next];
        progress(next as u32 + 1, wanted.len() as u32);
        match recognizer.recognize_file(path, page, languages) {
            Ok(result) => {
                if kind == ContentKind::Image && next == 0 && result.pages > 1 {
                    wanted = (0..result.pages).collect();
                }
                pages.fill(page, &result.text.text());
                read += 1;
            }
            Err(e @ (ExtractError::Unavailable(_) | ExtractError::Io(_))) => return Err(e),
            Err(e) => failure = Some(e),
        }
        next += 1;
    }
    let text = pages.into_text(options.max_text_bytes);
    match failure {
        // Not one page could be read and there is nothing else to show.
        Some(e) if read == 0 && text.trim().is_empty() => Err(e),
        _ => Ok((text, read)),
    }
}

/// What to do to get text recognition on this kind of computer, for people.
pub fn how_to_get_one() -> &'static str {
    if cfg!(windows) {
        "Windows reads the languages that have \"optical character recognition\" installed \
         (Settings, Time & language, Language & region, then the options of a language). \
         Tesseract works as well, once installed."
    } else if cfg!(target_os = "macos") {
        "macOS reads scans by itself; that it does not here is unusual. \
         Tesseract works as well, once installed: brew install tesseract"
    } else {
        "Install Tesseract and the data for your languages, for example with: \
         sudo apt install tesseract-ocr tesseract-ocr-eng \
         (Fedora: sudo dnf install tesseract; Arch: sudo pacman -S tesseract tesseract-data-eng)"
    }
}

/// One page of a file, recognised.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecognizedPage {
    /// How many pages the file has.
    pub pages: u32,
    pub text: PageText,
}

impl Recognizer {
    /// Look for a recogniser. This starts a program or asks the system, so
    /// it takes a moment; callers keep the answer.
    pub fn detect() -> Option<Recognizer> {
        #[cfg(windows)]
        if let Some(found) = winrt::detect() {
            return Some(found);
        }
        #[cfg(target_os = "macos")]
        if let Some(found) = vision::detect() {
            return Some(found);
        }
        tesseract::detect(None)
    }

    /// The Tesseract program at `exe`, if it is one that can be used.
    pub fn tesseract_at(exe: &Path) -> Option<Recognizer> {
        tesseract::detect(Some(exe))
    }

    pub(crate) fn tesseract(exe: PathBuf, name: String, available: Vec<String>) -> Recognizer {
        let orientation = available.iter().any(|language| language == "osd");
        Recognizer {
            backend: Backend::Tesseract { exe, orientation },
            name,
            available: available
                .into_iter()
                .filter(|language| !matches!(language.as_str(), "osd" | "equ"))
                .collect(),
        }
    }

    /// A recogniser that the program around the engine brings along.
    /// `name` is for people ("ML Kit"); `available` are the languages it
    /// reads, as it names them, the one it reads when none is asked for
    /// first.
    pub fn hosted(
        name: &str,
        available: Vec<String>,
        recognizer: std::sync::Arc<dyn HostRecognizer>,
    ) -> Recognizer {
        Recognizer {
            backend: Backend::Host(Hosted(recognizer)),
            name: name.to_string(),
            available,
        }
    }

    /// It reads in this process only (see [`HostRecognizer`]).
    pub fn is_hosted(&self) -> bool {
        matches!(self.backend, Backend::Host(_))
    }

    #[cfg(windows)]
    pub(crate) fn windows(available: Vec<String>) -> Recognizer {
        Recognizer {
            backend: Backend::Windows,
            name: "Windows".into(),
            available,
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn macos(available: Vec<String>) -> Recognizer {
        Recognizer {
            backend: Backend::MacOs,
            name: "macOS".into(),
            available,
        }
    }

    /// The languages to read with: the wanted ones that are available, or
    /// those of the system when none is wanted (or none of them available).
    /// Never empty for a recogniser that [`Self::detect`] returned.
    pub fn languages(&self, wanted: &[String]) -> Vec<String> {
        match &self.backend {
            Backend::Tesseract { .. } => {
                tesseract::choose_languages(&self.available, wanted, &system_languages())
            }
            Backend::Windows => {
                // The system's recogniser reads one language at a time.
                let wanted = wanted
                    .iter()
                    .find_map(|want| best_tag_match(&self.available, want));
                #[cfg(windows)]
                let default = winrt::default_language();
                #[cfg(not(windows))]
                let default = None::<String>;
                wanted
                    .or(default)
                    .or_else(|| self.available.first().cloned())
                    .into_iter()
                    .collect()
            }
            Backend::MacOs | Backend::Host(_) => {
                choose_tags(&self.available, wanted, &system_languages())
            }
        }
    }

    /// The language of this recogniser that is meant by `want` (`de`,
    /// `de-DE`, `deu`, `German`), if it has it.
    pub fn resolve(&self, want: &str) -> Option<String> {
        match &self.backend {
            Backend::Tesseract { .. } => tesseract::tesseract_code(&self.available, want),
            Backend::Windows | Backend::MacOs | Backend::Host(_) => {
                best_tag_match(&self.available, want)
            }
        }
    }

    /// How many languages a page can be read with at once.
    pub fn max_languages(&self) -> usize {
        match &self.backend {
            Backend::Tesseract { .. } => tesseract::MAX_LANGUAGES,
            Backend::Windows => 1,
            Backend::MacOs | Backend::Host(_) => MAX_TAGS,
        }
    }

    /// The languages to choose from, as (code, name for people), sorted by
    /// name.
    pub fn choices(&self) -> Vec<(String, String)> {
        let mut choices: Vec<(String, String)> = self
            .available
            .iter()
            // Tesseract's helpers for page orientation and formulas.
            .filter(|code| !matches!(code.as_str(), "osd" | "equ"))
            .map(|code| (code.clone(), language_name(code)))
            .collect();
        // Two kinds of one language (`en-US`, `en-GB`) are told apart by
        // their codes.
        let names: Vec<String> = choices.iter().map(|choice| choice.1.clone()).collect();
        for (code, name) in &mut choices {
            if names.iter().filter(|other| *other == name).count() > 1 {
                *name = format!("{name} ({code})");
            }
        }
        choices.sort_by_key(|choice| choice.1.to_lowercase());
        choices
    }

    /// Names a recogniser and a choice of languages: two that differ read
    /// differently, so their results are not interchangeable.
    pub fn id(&self, languages: &[String]) -> String {
        format!("{}/{}", self.name.to_lowercase(), languages.join("+"))
    }

    /// For people: which recogniser reads which languages.
    pub fn describe(&self, languages: &[String]) -> String {
        let names: Vec<String> = languages.iter().map(|l| language_name(l)).collect();
        if names.is_empty() {
            self.name.clone()
        } else {
            format!("{} ({})", self.name, names.join(", "))
        }
    }

    /// One line that [`Self::from_spec`] understands, for handing the
    /// recogniser to a worker process.
    pub(crate) fn to_spec(&self) -> String {
        let (kind, exe, orientation) = match &self.backend {
            Backend::Tesseract { exe, orientation } => (
                "tesseract",
                exe.to_string_lossy().into_owned(),
                *orientation,
            ),
            Backend::Windows => ("windows", String::new(), false),
            Backend::MacOs => ("macos", String::new(), false),
            // Nothing a worker could make a recogniser of: see
            // `from_spec`, and `Extractor::recognize`, which never asks.
            Backend::Host(_) => ("host", String::new(), false),
        };
        format!(
            "{kind}\t{exe}\t{}\t{}\t{}",
            u8::from(orientation),
            self.name,
            self.available.join(",")
        )
    }

    pub(crate) fn from_spec(spec: &str) -> Option<Recognizer> {
        let mut fields = spec.split('\t');
        let kind = fields.next()?;
        let exe = fields.next()?;
        let orientation = fields.next()? == "1";
        let name = fields.next()?.to_string();
        let available = fields
            .next()?
            .split(',')
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect();
        let backend = match kind {
            "tesseract" => Backend::Tesseract {
                exe: PathBuf::from(exe),
                orientation,
            },
            "windows" => Backend::Windows,
            "macos" => Backend::MacOs,
            _ => return None,
        };
        Some(Recognizer {
            backend,
            name,
            available,
        })
    }

    /// Read one page of a PDF, or a picture (whose page 0 is the picture
    /// itself; a TIFF can have more). In this process: see
    /// [`crate::worker`] for doing it somewhere safer.
    pub fn recognize_file(
        &self,
        path: &Path,
        page: u32,
        languages: &[String],
    ) -> Result<RecognizedPage, ExtractError> {
        let (pages, picture) = picture::load(path, page)?;
        let text = match picture {
            // Too small to hold anything readable.
            None => PageText::default(),
            Some(picture) => self.recognize(&picture, languages)?,
        };
        Ok(RecognizedPage { pages, text })
    }

    pub(crate) fn recognize(
        &self,
        picture: &picture::Gray,
        languages: &[String],
    ) -> Result<PageText, ExtractError> {
        match &self.backend {
            Backend::Tesseract { exe, orientation } => {
                tesseract::recognize(exe, *orientation, picture, languages)
            }
            #[cfg(windows)]
            Backend::Windows => winrt::recognize(picture, languages),
            #[cfg(not(windows))]
            Backend::Windows => Err(ExtractError::Parse(
                "the Windows recogniser is not available here".into(),
            )),
            #[cfg(target_os = "macos")]
            Backend::MacOs => vision::recognize(picture, languages),
            #[cfg(not(target_os = "macos"))]
            Backend::MacOs => Err(ExtractError::Parse(
                "the macOS recogniser is not available here".into(),
            )),
            Backend::Host(host) => {
                let given = GrayPicture {
                    width: picture.width,
                    height: picture.height,
                    pixels: &picture.pixels,
                };
                let lines = host
                    .0
                    .recognize(given, languages)
                    .map_err(ExtractError::Parse)?;
                let lines = lines
                    .into_iter()
                    .map(|line| {
                        line.into_iter()
                            .map(|word| RawWord {
                                text: word.text,
                                left: word.left,
                                top: word.top,
                                width: word.width,
                                height: word.height,
                            })
                            .collect()
                    })
                    .collect();
                Ok(page_from_raw(lines, picture.width, picture.height))
            }
        }
    }
}

/// The language tag in `available` that fits `want` best: `de` and `de-AT`
/// both accept `de-DE`, but an exact match wins.
fn best_tag_match(available: &[String], want: &str) -> Option<String> {
    let want = want.trim().replace('_', "-").to_lowercase();
    if want.is_empty() {
        return None;
    }
    let primary = |tag: &str| tag.split('-').next().unwrap_or("").to_string();
    available
        .iter()
        .find(|tag| tag.to_lowercase() == want)
        .or_else(|| {
            available
                .iter()
                .find(|tag| primary(&tag.to_lowercase()) == primary(&want))
        })
        .cloned()
}

/// How many languages the recogniser of macOS reads together. The first
/// one decides how doubtful words are corrected.
const MAX_TAGS: usize = 3;

/// The languages to read with where languages are named by tags (`en-US`):
/// the wanted ones that are available; without any, the person's own, and
/// English, which turns up everywhere.
fn choose_tags(available: &[String], wanted: &[String], system: &[String]) -> Vec<String> {
    let pick = |list: &[String]| {
        let mut chosen: Vec<String> = Vec::new();
        for want in list {
            if let Some(tag) = best_tag_match(available, want) {
                if !chosen.contains(&tag) {
                    chosen.push(tag);
                }
            }
        }
        chosen
    };
    let mut chosen = pick(wanted);
    if chosen.is_empty() {
        chosen = pick(system);
        let english = |tag: &String| tag.to_lowercase().split('-').next() == Some("en");
        if !chosen.iter().any(english) {
            chosen.extend(best_tag_match(available, "en"));
        }
    }
    if chosen.is_empty() {
        chosen.extend(available.first().cloned());
    }
    chosen.truncate(MAX_TAGS);
    chosen
}

/// The languages the person uses, most important first, as two-letter
/// codes with an optional region (`de`, `pt-BR`).
fn system_languages() -> Vec<String> {
    // On macOS the system knows; a program started from the Finder is told
    // nothing through its environment.
    #[cfg(target_os = "macos")]
    {
        let preferred = vision::preferred_languages();
        if !preferred.is_empty() {
            return preferred;
        }
    }
    let mut found = Vec::new();
    for variable in ["LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"] {
        let Ok(value) = std::env::var(variable) else {
            continue;
        };
        // `de_DE.UTF-8@euro`; `LANGUAGE` holds a colon-separated list.
        for entry in value.split(':') {
            let tag = entry
                .split(['.', '@'])
                .next()
                .unwrap_or("")
                .replace('_', "-");
            if tag.is_empty() || tag == "C" || tag == "POSIX" {
                continue;
            }
            if !found.contains(&tag) {
                found.push(tag);
            }
        }
    }
    found
}

/// Two-letter language codes and what Tesseract calls the language.
const LANGUAGES: &[(&str, &str, &str)] = &[
    ("af", "afr", "Afrikaans"),
    ("ar", "ara", "Arabic"),
    ("bg", "bul", "Bulgarian"),
    ("bn", "ben", "Bengali"),
    ("ca", "cat", "Catalan"),
    ("cs", "ces", "Czech"),
    ("cy", "cym", "Welsh"),
    ("da", "dan", "Danish"),
    ("de", "deu", "German"),
    ("el", "ell", "Greek"),
    ("en", "eng", "English"),
    ("es", "spa", "Spanish"),
    ("et", "est", "Estonian"),
    ("eu", "eus", "Basque"),
    ("fa", "fas", "Persian"),
    ("fi", "fin", "Finnish"),
    ("fr", "fra", "French"),
    ("ga", "gle", "Irish"),
    ("gl", "glg", "Galician"),
    ("he", "heb", "Hebrew"),
    ("hi", "hin", "Hindi"),
    ("hr", "hrv", "Croatian"),
    ("hu", "hun", "Hungarian"),
    ("id", "ind", "Indonesian"),
    ("is", "isl", "Icelandic"),
    ("it", "ita", "Italian"),
    ("ja", "jpn", "Japanese"),
    ("ko", "kor", "Korean"),
    ("lt", "lit", "Lithuanian"),
    ("lv", "lav", "Latvian"),
    ("ms", "msa", "Malay"),
    ("nb", "nor", "Norwegian"),
    ("nl", "nld", "Dutch"),
    ("no", "nor", "Norwegian"),
    ("pl", "pol", "Polish"),
    ("pt", "por", "Portuguese"),
    ("ro", "ron", "Romanian"),
    ("ru", "rus", "Russian"),
    ("sk", "slk", "Slovak"),
    ("sl", "slv", "Slovenian"),
    ("sr", "srp", "Serbian"),
    ("sv", "swe", "Swedish"),
    ("ta", "tam", "Tamil"),
    ("th", "tha", "Thai"),
    ("tr", "tur", "Turkish"),
    ("uk", "ukr", "Ukrainian"),
    ("vi", "vie", "Vietnamese"),
    ("zh", "chi_sim", "Chinese"),
];

/// A language's name in English, for a code of either recogniser (`deu`,
/// `de-DE`). Unknown codes are returned as they are.
pub fn language_name(code: &str) -> String {
    let lower = code.to_lowercase();
    match lower.as_str() {
        "chi_sim" | "zh-cn" | "zh-hans" | "zh-hans-cn" => return "Chinese (simplified)".into(),
        "chi_tra" | "zh-tw" | "zh-hk" | "zh-hant" | "zh-hant-tw" => {
            return "Chinese (traditional)".into()
        }
        _ => {}
    }
    let primary = lower.split('-').next().unwrap_or("");
    LANGUAGES
        .iter()
        .find(|(two, three, _)| *three == lower || *two == primary)
        .map_or_else(|| code.to_string(), |(_, _, name)| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_named_by_tags_are_chosen() {
        let available: Vec<String> = ["en-US", "en-GB", "fr-FR", "de-DE", "zh-Hans"]
            .iter()
            .map(|tag| tag.to_string())
            .collect();
        let list = |tags: &[&str]| -> Vec<String> { tags.iter().map(|t| t.to_string()).collect() };
        // What is wanted, in that order, and nothing else.
        assert_eq!(
            choose_tags(&available, &list(&["de", "en-GB"]), &list(&["fr-FR"])),
            ["de-DE", "en-GB"]
        );
        // Otherwise the person's own languages, and English.
        assert_eq!(
            choose_tags(&available, &[], &list(&["fr-CA", "ja-JP"])),
            ["fr-FR", "en-US"]
        );
        assert_eq!(
            choose_tags(&available, &list(&["xx"]), &list(&["en-GB"])),
            ["en-GB"]
        );
        // Never more than can be read together, and never none.
        assert_eq!(
            choose_tags(&available, &list(&["zh-Hans", "fr", "de", "en"]), &[]).len(),
            MAX_TAGS
        );
        assert_eq!(choose_tags(&list(&["ja-JP"]), &[], &[]), ["ja-JP"]);

        // Two kinds of one language are told apart where they are offered.
        let recognizer = Recognizer::from_spec("macos\t\t0\tmacOS\ten-US,en-GB,de-DE").unwrap();
        assert_eq!(recognizer.to_spec(), "macos\t\t0\tmacOS\ten-US,en-GB,de-DE");
        let names: Vec<String> = recognizer.choices().into_iter().map(|c| c.1).collect();
        assert_eq!(names, ["English (en-GB)", "English (en-US)", "German"]);
        assert_eq!(recognizer.max_languages(), MAX_TAGS);
        assert_eq!(recognizer.resolve("en_gb").as_deref(), Some("en-GB"));
        assert_eq!(
            recognizer.id(&list(&["en-US", "de-DE"])),
            "macos/en-US+de-DE"
        );
    }

    #[test]
    fn a_recogniser_that_was_brought_along_is_asked_in_this_process() {
        struct Reads;
        impl HostRecognizer for Reads {
            fn recognize(
                &self,
                picture: GrayPicture<'_>,
                languages: &[String],
            ) -> Result<Vec<Vec<FoundWord>>, String> {
                assert_eq!(
                    picture.pixels.len(),
                    (picture.width * picture.height) as usize
                );
                if picture.pixels.iter().all(|&grey| grey == 0) {
                    return Err("too dark to read".into());
                }
                let word = |text: &str, left: f32| FoundWord {
                    text: text.into(),
                    left,
                    top: picture.height as f32 / 2.0,
                    width: picture.width as f32 / 4.0,
                    height: 10.0,
                };
                Ok(vec![
                    vec![word(" quokka ", 0.0), word(&languages.join("+"), 50.0)],
                    vec![word("  ", 0.0)],
                ])
            }
        }
        let recognizer =
            Recognizer::hosted("Stand-in", vec!["Latin".into()], std::sync::Arc::new(Reads));
        assert!(recognizer.is_hosted());
        // It reads what it has, whatever is wanted and whoever is asking.
        let languages = recognizer.languages(&["de".to_string()]);
        assert_eq!(languages, ["Latin"]);
        assert_eq!(recognizer.id(&languages), "stand-in/Latin");
        assert_eq!(recognizer.describe(&languages), "Stand-in (Latin)");
        // One is the same as itself and no other.
        assert_eq!(recognizer, recognizer.clone());
        assert_ne!(
            recognizer,
            Recognizer::hosted("Stand-in", vec!["Latin".into()], std::sync::Arc::new(Reads))
        );
        // No worker can be handed it.
        assert!(Recognizer::from_spec(&recognizer.to_spec()).is_none());

        let picture = picture::Gray {
            width: 200,
            height: 100,
            pixels: vec![255; 200 * 100],
        };
        let page = recognizer.recognize(&picture, &languages).unwrap();
        assert_eq!(page.text(), "quokka Latin");
        // Where the words are, in parts of the page.
        assert_eq!(page.lines[0][0].rect, [0, 5000, 2500, 1000]);

        let dark = picture::Gray {
            width: 200,
            height: 100,
            pixels: vec![0; 200 * 100],
        };
        assert!(matches!(
            recognizer.recognize(&dark, &languages),
            Err(ExtractError::Parse(reason)) if reason == "too dark to read"
        ));
    }

    #[test]
    fn recognised_pages_go_where_they_belong() {
        let mut pages = Pages::of("typed page\u{c}\u{c}  \u{c}stamp");
        pages.fill(1, "read on two");
        pages.fill(2, "read on three");
        pages.fill(3, "read under the stamp");
        // Nothing legible: the page stays as it is.
        pages.fill(0, "  ");
        // Beyond what extraction saw (it stops at its size limit).
        pages.fill(6, "far behind");
        assert_eq!(
            pages.into_text(1 << 20),
            "typed page\u{c}read on two\u{c}read on three\u{c}stamp\nread under the stamp\u{c}\u{c}\u{c}far behind"
        );
        // A picture has one page and nothing of its own.
        let mut picture = Pages::default();
        picture.fill(0, "a note");
        assert_eq!(picture.into_text(1 << 20), "a note");
        let mut fax = Pages::default();
        fax.fill(0, "first sheet");
        fax.fill(1, "second sheet");
        assert_eq!(fax.into_text(1 << 20), "first sheet\u{c}second sheet");
        assert_eq!(Pages::default().into_text(100), "");
    }

    fn word(text: &str, rect: [u16; 4]) -> Word {
        Word {
            text: text.into(),
            rect,
        }
    }

    #[test]
    fn pages_survive_being_written_down() {
        let page = PageText {
            lines: vec![
                vec![
                    word("Invoice", [100, 200, 900, 150]),
                    word("№", [1100, 200, 90, 150]),
                ],
                vec![word("w", [0, 0, 1, 1]), word("l", [9999, 10000, 0, 0])],
            ],
        };
        let mut written = String::new();
        page.encode(&mut written);
        assert_eq!(PageText::decode(&written), Some(page.clone()));
        assert_eq!(page.text(), "Invoice №\nw l");
        assert_eq!(page.word_count(), 4);

        assert_eq!(PageText::decode(""), Some(PageText::default()));
        assert!(PageText::default().is_empty());
        assert_eq!(PageText::default().text(), "");
        // Anything else is not taken for a page.
        assert_eq!(PageText::decode("hello world"), None);
        assert_eq!(PageText::decode("w 1 2 3 word"), None);
        assert_eq!(PageText::decode("w 1 2 3 70000 word"), None);
        // A line that was cut off still counts.
        assert_eq!(PageText::decode("w 1 2 3 4 cut").unwrap().text(), "cut");
    }

    #[test]
    fn raw_words_are_placed_on_the_page() {
        let raw = |text: &str, left, top, width, height| RawWord {
            text: text.into(),
            left,
            top,
            width,
            height,
        };
        let page = page_from_raw(
            vec![
                vec![
                    raw("Hello ", 100.0, 50.0, 200.0, 25.0),
                    raw(" \t", 0.0, 0.0, 5.0, 5.0),
                ],
                vec![raw("", 0.0, 0.0, 0.0, 0.0)],
                vec![raw("far", 990.0, 495.0, 50.0, 20.0)],
            ],
            1000,
            500,
        );
        assert_eq!(
            page.lines,
            vec![
                vec![word("Hello", [1000, 1000, 2000, 500])],
                // Clamped to the page.
                vec![word("far", [9900, 9900, 500, 400])],
            ]
        );
    }

    #[test]
    fn recognisers_can_be_handed_to_a_worker() {
        let tesseract = Recognizer::tesseract(
            PathBuf::from("/usr/bin/tesseract"),
            "Tesseract 5.3.4".into(),
            vec!["deu".into(), "eng".into(), "osd".into()],
        );
        assert_eq!(tesseract.available, ["deu", "eng"]);
        assert_eq!(
            Recognizer::from_spec(&tesseract.to_spec()),
            Some(tesseract.clone())
        );
        assert_eq!(
            tesseract.id(&["eng".into(), "deu".into()]),
            "tesseract 5.3.4/eng+deu"
        );
        assert_eq!(
            tesseract.describe(&["eng".into(), "deu".into()]),
            "Tesseract 5.3.4 (English, German)"
        );
        let windows = Recognizer {
            backend: Backend::Windows,
            name: "Windows".into(),
            available: vec!["en-US".into(), "de-DE".into()],
        };
        assert_eq!(Recognizer::from_spec(&windows.to_spec()), Some(windows));
        assert_eq!(Recognizer::from_spec("abacus\t\t0\tAbacus\t"), None);
        assert_eq!(Recognizer::from_spec(""), None);
    }

    #[test]
    fn language_tags_are_matched() {
        let available: Vec<String> = ["en-US", "de-DE", "pt-BR", "pt-PT"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(best_tag_match(&available, "de"), Some("de-DE".into()));
        assert_eq!(best_tag_match(&available, "de_AT"), Some("de-DE".into()));
        assert_eq!(best_tag_match(&available, "pt-pt"), Some("pt-PT".into()));
        assert_eq!(best_tag_match(&available, "PT"), Some("pt-BR".into()));
        assert_eq!(best_tag_match(&available, "fr"), None);
        assert_eq!(best_tag_match(&available, " "), None);
    }

    #[test]
    fn languages_have_names() {
        assert_eq!(language_name("deu"), "German");
        assert_eq!(language_name("de-DE"), "German");
        assert_eq!(language_name("en-US"), "English");
        assert_eq!(language_name("chi_tra"), "Chinese (traditional)");
        assert_eq!(language_name("zh-Hans-CN"), "Chinese (simplified)");
        assert_eq!(language_name("tlh"), "tlh");
    }
}
