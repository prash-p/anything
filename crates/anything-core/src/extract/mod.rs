//! Text extraction from files.
//!
//! [`extract_document`] is the single entry point: given a path and the
//! [`ContentKind`] derived from its extension, it returns the plain text of
//! the document. Parsers are wrapped in `catch_unwind`, so a malformed file
//! yields an error instead of taking the process down; for stronger isolation
//! (stack overflows, hangs, runaway memory) see [`crate::worker`].
//!
//! The text of a PDF keeps its pages apart with [`PAGE_BREAK`], and pages
//! that are pictures of text are reported for [`crate::ocr`] to read.

mod markup;
mod office;
pub(crate) mod pdf;
mod plain;
mod rtf;
mod zipdoc;

use std::fmt;
use std::io;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;

use office_oxide::DocumentFormat;

use crate::filetypes::ContentKind;

pub use markup::{markup_to_text, MarkupMode};
pub use plain::{decode_text, looks_binary};

/// Separates the pages of a document in its extracted text (form feed).
pub const PAGE_BREAK: char = '\u{c}';

/// What was read from a document.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Extracted {
    /// The text; pages are separated by [`PAGE_BREAK`] where the format has
    /// pages.
    pub text: String,
    /// Pages (counted from 0) that are pictures of text: their words can
    /// only be read by text recognition.
    pub scanned_pages: Vec<u32>,
}

/// Limits applied while extracting one file.
#[derive(Clone, Copy, Debug)]
pub struct ExtractOptions {
    /// Maximum number of bytes of text kept per document. Longer documents
    /// are truncated (the beginning is indexed).
    pub max_text_bytes: usize,
}

impl Default for ExtractOptions {
    fn default() -> Self {
        ExtractOptions {
            max_text_bytes: 16 << 20,
        }
    }
}

#[derive(Debug)]
pub enum ExtractError {
    Io(io::Error),
    /// The file is not text (plain-text kinds only).
    Binary,
    /// The document is password protected.
    Encrypted,
    /// The parser rejected the document.
    Parse(String),
    /// The parser panicked.
    Panic(String),
    /// Extraction exceeded its time budget (worker isolation only).
    Timeout,
    /// The extraction worker died (worker isolation only).
    Crashed,
    /// Text recognition cannot be used at all (the recogniser is gone or
    /// does not start): nothing wrong with the document.
    Unavailable(String),
}

impl fmt::Display for ExtractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExtractError::Io(e) => write!(f, "I/O error: {e}"),
            ExtractError::Binary => write!(f, "not a text file"),
            ExtractError::Encrypted => write!(f, "document is password protected"),
            ExtractError::Parse(m) => write!(f, "cannot parse document: {m}"),
            ExtractError::Panic(m) => write!(f, "parser failed: {m}"),
            ExtractError::Timeout => write!(f, "extraction timed out"),
            ExtractError::Crashed => write!(f, "extraction worker crashed"),
            ExtractError::Unavailable(m) => write!(f, "text recognition is not available: {m}"),
        }
    }
}

impl std::error::Error for ExtractError {}

impl From<io::Error> for ExtractError {
    fn from(e: io::Error) -> Self {
        ExtractError::Io(e)
    }
}

impl ExtractError {
    /// Compact code used by the worker protocol.
    pub(crate) fn code(&self) -> u8 {
        match self {
            ExtractError::Io(_) => 1,
            ExtractError::Binary => 2,
            ExtractError::Encrypted => 3,
            ExtractError::Parse(_) => 4,
            ExtractError::Panic(_) => 5,
            ExtractError::Timeout => 6,
            ExtractError::Crashed => 7,
            ExtractError::Unavailable(_) => 8,
        }
    }

    pub(crate) fn from_code(code: u8, message: String) -> ExtractError {
        match code {
            1 => ExtractError::Io(io::Error::other(message)),
            2 => ExtractError::Binary,
            3 => ExtractError::Encrypted,
            4 => ExtractError::Parse(message),
            5 => ExtractError::Panic(message),
            6 => ExtractError::Timeout,
            8 => ExtractError::Unavailable(
                message
                    .strip_prefix("text recognition is not available: ")
                    .unwrap_or(&message)
                    .to_string(),
            ),
            _ => ExtractError::Crashed,
        }
    }
}

/// Extract the text of `path`, in this process.
pub fn extract(
    path: &Path,
    kind: ContentKind,
    options: &ExtractOptions,
) -> Result<String, ExtractError> {
    extract_document(path, kind, options).map(|document| document.text)
}

/// Extract the text of `path`, in this process, and report which of its
/// pages need text recognition.
pub fn extract_document(
    path: &Path,
    kind: ContentKind,
    options: &ExtractOptions,
) -> Result<Extracted, ExtractError> {
    let limit = options.max_text_bytes;
    // A file may have been moved to cloud storage since it was listed;
    // reading it would bring it back, to stay. Such a file is read
    // through a copy (see `crate::cloud`).
    if crate::cloud::stays_when_read(path) {
        return Err(std::io::Error::other("the contents are not on this computer").into());
    }
    // Surface missing/unreadable files as I/O errors regardless of how the
    // individual parser libraries would report them.
    drop(std::fs::File::open(path)?);
    let result = catch_unwind(AssertUnwindSafe(|| extract_raw(path, kind, limit)));
    let mut document = match result {
        Ok(r) => r?,
        Err(payload) => return Err(ExtractError::Panic(panic_message(payload))),
    };
    document.text = clean_text(document.text, limit);
    Ok(document)
}

/// What a caught panic had to say.
pub(crate) fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "panic".to_string())
}

/// What a file really is, judged by its first bytes. Extensions lie: `.doc`
/// files are routinely RTF or HTML, `.xls` exports are often HTML tables, and
/// OOXML files get saved with legacy extensions.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Magic {
    Ole,
    Zip,
    Rtf,
    Pdf,
    Markup,
    Unknown,
}

fn sniff(path: &Path) -> io::Result<Magic> {
    use std::io::Read;
    let mut head = [0u8; 64];
    let mut file = std::fs::File::open(path)?;
    let mut n = 0;
    while n < head.len() {
        let read = file.read(&mut head[n..])?;
        if read == 0 {
            break;
        }
        n += read;
    }
    let head = &head[..n];
    Ok(
        if head.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]) {
            Magic::Ole
        } else if head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06") {
            Magic::Zip
        } else if head.starts_with(b"{\\rtf") {
            Magic::Rtf
        } else if head.starts_with(b"%PDF") {
            Magic::Pdf
        } else {
            let trimmed = head
                .strip_prefix(&[0xEF, 0xBB, 0xBF])
                .unwrap_or(head)
                .trim_ascii_start();
            if trimmed.starts_with(b"<") {
                Magic::Markup
            } else {
                Magic::Unknown
            }
        },
    )
}

fn extract_raw(path: &Path, kind: ContentKind, limit: usize) -> Result<Extracted, ExtractError> {
    // Read a little more than the limit for plain text so that the cut does
    // not systematically fall inside the last line.
    let text_read_limit = limit.saturating_add(4096);
    let html = |path: &Path| -> Result<String, ExtractError> {
        let raw = plain::extract_text_file(path, text_read_limit.saturating_mul(4))?;
        Ok(markup_to_text(&raw, MarkupMode::Html, limit))
    };
    let text = match kind {
        ContentKind::Pdf => return pdf::extract_pdf(path, limit),
        // Nothing to read in a picture without recognising it.
        ContentKind::Image => {
            return Ok(Extracted {
                text: String::new(),
                scanned_pages: vec![0],
            })
        }
        ContentKind::Text => plain::extract_text_file(path, text_read_limit)?,
        ContentKind::Html => html(path)?,
        ContentKind::Rtf => extract_rtf(path, limit)?,
        ContentKind::Epub => zipdoc::extract_epub(path, limit)?,
        ContentKind::Odf => match sniff(path)? {
            Magic::Zip => zipdoc::extract_odf(path, limit)?,
            _ => zipdoc::extract_flat_odf(path, limit)?,
        },
        ContentKind::Docx | ContentKind::Xlsx | ContentKind::Pptx => {
            let format = match kind {
                ContentKind::Docx => DocumentFormat::Docx,
                ContentKind::Xlsx => DocumentFormat::Xlsx,
                _ => DocumentFormat::Pptx,
            };
            office::extract_office(path, format, limit)?
        }
        ContentKind::Doc | ContentKind::Xls | ContentKind::Ppt => {
            let (legacy, modern) = match kind {
                ContentKind::Doc => (DocumentFormat::Doc, DocumentFormat::Docx),
                ContentKind::Xls => (DocumentFormat::Xls, DocumentFormat::Xlsx),
                _ => (DocumentFormat::Ppt, DocumentFormat::Pptx),
            };
            match sniff(path)? {
                Magic::Ole => office::extract_office(path, legacy, limit)?,
                Magic::Zip => office::extract_office(path, modern, limit)?,
                Magic::Rtf => extract_rtf(path, limit)?,
                Magic::Pdf => return pdf::extract_pdf(path, limit),
                Magic::Markup => html(path)?,
                Magic::Unknown => plain::extract_text_file(path, text_read_limit)?,
            }
        }
    };
    // Only a PDF has pages worth keeping apart; a form feed anywhere else
    // is a line break like any other.
    Ok(Extracted {
        text: if text.contains(PAGE_BREAK) {
            text.replace(PAGE_BREAK, "\n")
        } else {
            text
        },
        scanned_pages: Vec::new(),
    })
}

fn extract_rtf(path: &Path, limit: usize) -> Result<String, ExtractError> {
    // RTF is verbose (and embeds images as hex), so allow a generous
    // source-to-text ratio.
    let bytes = plain::read_prefix(path, limit.saturating_mul(32).min(512 << 20))?;
    Ok(rtf::rtf_to_text(&bytes, limit))
}

pub(crate) fn truncate_at_char_boundary(text: &mut String, max: usize) {
    if text.len() > max {
        let mut cut = max;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
    }
}

/// Normalise extracted text: drop control characters, unify line endings,
/// collapse runs of blank lines and cap the length. [`PAGE_BREAK`]s stay.
pub fn clean_text(mut text: String, limit: usize) -> String {
    truncate_at_char_boundary(&mut text, limit);
    let needs_work = text
        .bytes()
        .any(|b| b < 0x20 && b != b'\n' && b != b'\t' && b != PAGE_BREAK as u8)
        || text.contains("\n\n\n")
        || text.contains('\u{feff}')
        || text.contains('\u{fffc}')
        || text.contains('\u{ad}');
    if !needs_work {
        return text;
    }
    let mut out = String::with_capacity(text.len());
    let mut newlines = 0usize;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() != Some(&'\n') {
                    newlines += 1;
                    if newlines <= 2 {
                        out.push('\n');
                    }
                }
            }
            '\n' | '\u{0b}' | '\u{2028}' | '\u{2029}' => {
                newlines += 1;
                if newlines <= 2 {
                    out.push('\n');
                }
            }
            PAGE_BREAK => {
                newlines = 0;
                out.push(PAGE_BREAK);
            }
            '\t' => out.push('\t'),
            // Soft hyphen, BOM / zero-width no-break space, object placeholder.
            '\u{ad}' | '\u{feff}' | '\u{fffc}' => {}
            c if (c as u32) < 0x20 || c == '\u{7f}' => out.push(' '),
            c => {
                newlines = 0;
                out.push(c);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_text() {
        assert_eq!(
            clean_text("a\r\nb\rc\n\n\n\n\nd".into(), 100),
            "a\nb\nc\n\nd"
        );
        assert_eq!(clean_text("x\u{0}y\u{7}z".into(), 100), "x y z");
        assert_eq!(
            clean_text("page1\u{c}\u{1}page2".into(), 100),
            "page1\u{c} page2"
        );
        assert_eq!(clean_text("soft\u{ad}hyphen".into(), 100), "softhyphen");
        assert_eq!(clean_text("plain".into(), 100), "plain");
    }

    #[test]
    fn truncates_on_char_boundary() {
        let t = clean_text("ééééé".into(), 5);
        assert_eq!(t, "éé");
    }
}
