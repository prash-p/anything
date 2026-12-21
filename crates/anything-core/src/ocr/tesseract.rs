//! Recognition with the `tesseract` program.
//!
//! The program is started once per page: the picture goes in through its
//! standard input, a table of words with positions and confidences comes
//! out. Starting it costs little next to the reading itself.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::picture::Gray;
use super::{page_from_raw, PageText, RawWord, Recognizer, LANGUAGES};
use crate::extract::ExtractError;

/// Words the recogniser is less sure of than this (0–100) are noise more
/// often than not: specks, picture detail, ruled lines.
const MIN_CONFIDENCE: f32 = 30.0;
/// A page whose words, the discarded ones included, average below this
/// was probably read the wrong way up.
const DOUBTFUL_PAGE: f32 = 60.0;
/// Fewer words than this say nothing about the page.
const WORDS_TO_JUDGE: usize = 5;
/// Pictures narrower and lower than this are enlarged before reading: text
/// on a screen is far smaller than Tesseract was trained for.
const ENLARGE_BELOW: u32 = 1800;
/// At most this many languages are read together; each one costs time.
pub(super) const MAX_LANGUAGES: usize = 3;

/// Find a usable Tesseract: `exe`, or the one on the search path.
pub fn detect(exe: Option<&Path>) -> Option<Recognizer> {
    for candidate in candidates(exe) {
        let Some(version) = version(&candidate) else {
            continue;
        };
        // The neural recogniser and the options used here came with 4.0.
        let major: u32 = version
            .split('.')
            .next()
            .and_then(|n| n.trim_start_matches('v').parse().ok())
            .unwrap_or(0);
        if major < 4 {
            log::info!("Tesseract {version} is too old for text recognition (4 or newer needed)");
            continue;
        }
        let languages = list_languages(&candidate);
        if !languages
            .iter()
            .any(|l| !matches!(l.as_str(), "osd" | "equ"))
        {
            log::info!("Tesseract {version} has no language data installed");
            continue;
        }
        return Some(Recognizer::tesseract(
            candidate,
            format!("Tesseract {version}"),
            languages,
        ));
    }
    None
}

fn candidates(exe: Option<&Path>) -> Vec<PathBuf> {
    if let Some(exe) = exe {
        return vec![exe.to_path_buf()];
    }
    let mut list = vec![PathBuf::from("tesseract")];
    if cfg!(windows) {
        // Where the usual installer puts it, without touching the path.
        for variable in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
            if let Ok(base) = std::env::var(variable) {
                let base = PathBuf::from(base);
                list.push(base.join("Tesseract-OCR").join("tesseract.exe"));
                list.push(
                    base.join("Programs")
                        .join("Tesseract-OCR")
                        .join("tesseract.exe"),
                );
            }
        }
    }
    if cfg!(target_os = "macos") {
        // A program started from the Finder or the Dock is not given the
        // search path of a terminal: look where Homebrew (on Apple silicon
        // and on Intel) and MacPorts put their programs.
        for dir in ["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin"] {
            list.push(Path::new(dir).join("tesseract"));
        }
    }
    list
}

fn command(exe: &Path) -> Command {
    let mut command = Command::new(exe);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // One page uses one core; several pages are read side by side.
        .env("OMP_THREAD_LIMIT", "1");
    // Under an AppImage / sharun wrapper, keep wrapper and bundled library
    // variables out of the host `tesseract` process.
    crate::config::clean_appimage_child(&mut command);
    // Reading scans is background work: whatever else the computer is
    // doing comes first.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
        command.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: both calls are plain system calls (async-signal-safe) and
        // take no pointers.
        unsafe {
            command.pre_exec(|| {
                libc::setpriority(libc::PRIO_PROCESS as _, 0, 10);
                // When the process that started it dies (a worker killed
                // for taking too long), the recogniser must not read on
                // unattended.
                #[cfg(target_os = "linux")]
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                Ok(())
            });
        }
    }
    command
}

fn version(exe: &Path) -> Option<String> {
    let output = command(exe).arg("--version").output().ok()?;
    // Old versions print it on the error stream.
    let text = [output.stdout, output.stderr].concat();
    parse_version(&String::from_utf8_lossy(&text))
}

fn parse_version(text: &str) -> Option<String> {
    let first = text.lines().find(|line| !line.trim().is_empty())?;
    let mut words = first.split_whitespace();
    if !words.next()?.eq_ignore_ascii_case("tesseract") {
        return None;
    }
    let version = words.next()?.trim_start_matches('v');
    version
        .starts_with(|c: char| c.is_ascii_digit())
        .then(|| version.to_string())
}

fn list_languages(exe: &Path) -> Vec<String> {
    let Ok(output) = command(exe).arg("--list-langs").output() else {
        return Vec::new();
    };
    let text = [output.stdout, output.stderr].concat();
    parse_languages(&String::from_utf8_lossy(&text))
}

fn parse_languages(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        // The heading ends in a colon; language names have no spaces.
        .filter(|line| !line.is_empty() && !line.contains(' ') && !line.ends_with(':'))
        // Scripts ("script/Latin") are not offered: one name per language.
        .filter(|line| !line.contains('/'))
        .map(str::to_string)
        .collect()
}

/// Tesseract's name for a language given as `de`, `de-DE`, `deu` or
/// `German`, when it is among `available`.
pub(super) fn tesseract_code(available: &[String], want: &str) -> Option<String> {
    let want = want.trim().replace('_', "-");
    if want.is_empty() {
        return None;
    }
    // Its own names first; they contain underscores (chi_sim).
    let own = want.replace('-', "_").to_lowercase();
    if let Some(found) = available.iter().find(|l| l.to_lowercase() == own) {
        return Some(found.clone());
    }
    let lower = want.to_lowercase();
    let code = match lower.as_str() {
        "zh-tw" | "zh-hk" | "zh-mo" | "zh-hant" => "chi_tra",
        _ => {
            let primary = lower.split('-').next().unwrap_or("");
            LANGUAGES
                .iter()
                .find(|(two, _, name)| *two == primary || name.to_lowercase() == lower)
                .map(|(_, three, _)| *three)?
        }
    };
    available.iter().find(|l| l.as_str() == code).cloned()
}

/// Which of the installed languages to read with.
pub fn choose_languages(available: &[String], wanted: &[String], system: &[String]) -> Vec<String> {
    let pick = |list: &[String]| {
        let mut chosen: Vec<String> = Vec::new();
        for want in list {
            if let Some(code) = tesseract_code(available, want) {
                if !chosen.contains(&code) {
                    chosen.push(code);
                }
            }
        }
        chosen
    };
    let mut chosen = pick(wanted);
    if chosen.is_empty() {
        // The person's own languages, and English, which turns up
        // everywhere.
        chosen = pick(system);
        if let Some(english) = tesseract_code(available, "en") {
            if !chosen.contains(&english) {
                chosen.push(english);
            }
        }
    }
    if chosen.is_empty() {
        chosen.extend(available.first().cloned());
    }
    chosen.truncate(MAX_LANGUAGES);
    chosen
}

/// What one run of the program made of a page.
struct Reading {
    lines: Vec<Vec<RawWord>>,
    /// The words kept, and the sum of their confidences.
    words: usize,
    confidence: f32,
    /// The words the program thought it saw, kept or not, and the sum of
    /// their confidences.
    seen: usize,
    seen_confidence: f32,
}

impl Reading {
    /// Plenty of words, most of them guesses. The words that were kept do
    /// not tell: on a page read upside down they are the few that came out
    /// convincing by chance.
    fn doubtful(&self) -> bool {
        self.seen >= WORDS_TO_JUDGE && self.seen_confidence < DOUBTFUL_PAGE * self.seen as f32
    }
}

pub fn recognize(
    exe: &Path,
    orientation: bool,
    picture: &Gray,
    languages: &[String],
) -> Result<PageText, ExtractError> {
    let enlarged;
    let picture = if picture.width.max(picture.height) < ENLARGE_BELOW {
        enlarged = picture.enlarged(2);
        &enlarged
    } else {
        picture
    };
    let image = picture.to_pgm();
    let mut reading = run(exe, &image, languages, false)?;
    // The page is probably on its side or upside down. Let the program
    // work out which way is up.
    if orientation && reading.doubtful() {
        if let Ok(second) = run(exe, &image, languages, true) {
            if second.confidence > reading.confidence {
                reading = second;
            }
        }
    }
    Ok(page_from_raw(reading.lines, picture.width, picture.height))
}

fn run(
    exe: &Path,
    image: &[u8],
    languages: &[String],
    find_orientation: bool,
) -> Result<Reading, ExtractError> {
    let mut command = command(exe);
    command
        .arg("stdin")
        .arg("stdout")
        .args(["--psm", if find_orientation { "1" } else { "3" }]);
    if !languages.is_empty() {
        command.args(["-l", &languages.join("+")]);
    }
    command
        .arg("tsv")
        .stdin(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|e| ExtractError::Unavailable(format!("cannot start {}: {e}", exe.display())))?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let mut stdout = child.stdout.take().expect("piped stdout");
    // Feed the picture from another thread, so that a program which writes
    // before it has read everything cannot leave both sides waiting.
    let output = std::thread::scope(|scope| {
        scope.spawn(move || {
            let _ = stdin.write_all(image);
        });
        let mut output = Vec::new();
        stdout.read_to_end(&mut output).map(|_| output)
    });
    let status = child.wait().map_err(ExtractError::Io)?;
    let output = output.map_err(ExtractError::Io)?;
    if !status.success() {
        return Err(ExtractError::Parse(format!(
            "the recogniser failed ({status})"
        )));
    }
    Ok(parse_tsv(&String::from_utf8_lossy(&output)))
}

/// Read Tesseract's table: one row per block, paragraph, line and word;
/// only the word rows (level 5) carry text.
fn parse_tsv(tsv: &str) -> Reading {
    let mut reading = Reading {
        lines: Vec::new(),
        words: 0,
        confidence: 0.0,
        seen: 0,
        seen_confidence: 0.0,
    };
    let mut current: Option<(u32, u32, u32)> = None;
    for row in tsv.lines() {
        let fields: Vec<&str> = row.splitn(12, '\t').collect();
        if fields.len() < 12 || fields[0] != "5" {
            continue;
        }
        let number = |i: usize| fields[i].trim().parse::<f32>().ok();
        let (Some(left), Some(top), Some(width), Some(height), Some(confidence)) =
            (number(6), number(7), number(8), number(9), number(10))
        else {
            continue;
        };
        let text = fields[11].trim();
        if confidence < 0.0 || !text.chars().any(char::is_alphanumeric) {
            continue;
        }
        reading.seen += 1;
        reading.seen_confidence += confidence;
        if confidence < MIN_CONFIDENCE {
            continue;
        }
        let line = (
            fields[2].parse().unwrap_or(0),
            fields[3].parse().unwrap_or(0),
            fields[4].parse().unwrap_or(0),
        );
        if current != Some(line) {
            current = Some(line);
            reading.lines.push(Vec::new());
        }
        reading.words += 1;
        reading.confidence += confidence;
        reading.lines.last_mut().expect("a line").push(RawWord {
            text: text.to_string(),
            left,
            top,
            width,
            height,
        });
    }
    reading
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn versions() {
        assert_eq!(
            parse_version("tesseract 5.3.4\n leptonica-1.82.0\n"),
            Some("5.3.4".into())
        );
        assert_eq!(
            parse_version("\ntesseract v5.4.0.20240606\n"),
            Some("5.4.0.20240606".into())
        );
        assert_eq!(
            parse_version("tesseract 4.1.1-rc2-25-g9707"),
            Some("4.1.1-rc2-25-g9707".into())
        );
        assert_eq!(parse_version("command not found"), None);
        assert_eq!(parse_version("tesseract"), None);
        assert_eq!(parse_version(""), None);
    }

    #[test]
    fn installed_languages() {
        let listing =
            "List of available languages in \"/usr/share/tesseract-ocr/5/tessdata/\" (4):\n\
                       deu\neng\nosd\nscript/Latin\n";
        assert_eq!(parse_languages(listing), ["deu", "eng", "osd"]);
        assert_eq!(
            parse_languages("List of available languages (2):\r\nchi_sim\r\neng\r\n"),
            ["chi_sim", "eng"]
        );
        assert!(parse_languages("Error opening data file").is_empty());
    }

    #[test]
    fn language_choice() {
        let available = strings(&["chi_sim", "chi_tra", "deu", "eng", "fra"]);
        // What was asked for, in that order, under any of its names.
        assert_eq!(
            choose_languages(&available, &strings(&["fr", "German", "eng"]), &[]),
            ["fra", "deu", "eng"]
        );
        assert_eq!(
            choose_languages(&available, &strings(&["de-AT", "deu", "DE"]), &[]),
            ["deu"]
        );
        assert_eq!(
            choose_languages(&available, &strings(&["zh-TW", "zh"]), &[]),
            ["chi_tra", "chi_sim"]
        );
        // Nothing asked for: the system's languages and English.
        assert_eq!(
            choose_languages(&available, &[], &strings(&["de-DE", "de"])),
            ["deu", "eng"]
        );
        assert_eq!(
            choose_languages(&available, &[], &strings(&["en-GB"])),
            ["eng"]
        );
        // Asked for something that is not installed: as if nothing was.
        assert_eq!(
            choose_languages(&available, &strings(&["pl"]), &strings(&["fr-FR"])),
            ["fra", "eng"]
        );
        // No English either: whatever there is.
        assert_eq!(
            choose_languages(&strings(&["rus", "ukr"]), &[], &strings(&["de"])),
            ["rus"]
        );
        // Never more than a few at once.
        assert_eq!(
            choose_languages(
                &available,
                &strings(&["de", "en", "fr", "zh", "zh-TW"]),
                &[]
            )
            .len(),
            MAX_LANGUAGES
        );
    }

    #[test]
    fn word_table() {
        let tsv = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n\
                   1\t1\t0\t0\t0\t0\t0\t0\t1241\t1755\t-1\t\n\
                   4\t1\t1\t1\t1\t0\t112\t90\t901\t56\t-1\t\n\
                   5\t1\t1\t1\t1\t1\t112\t97\t219\t49\t95.2\tQuarterly\n\
                   5\t1\t1\t1\t1\t2\t350\t96\t300\t38\t96.2\tmaintenance\n\
                   5\t1\t1\t1\t2\t1\t112\t180\t60\t30\t91.0\tThe\n\
                   5\t1\t1\t1\t2\t2\t180\t180\t60\t30\t12.0\tsmudge\n\
                   5\t1\t1\t1\t2\t3\t250\t180\t60\t30\t95.0\t \n\
                   5\t1\t1\t1\t2\t4\t320\t180\t60\t30\t88.0\t—\n\
                   5\t1\t2\t1\t1\t1\t112\t400\t80\t30\t70.0\t§14\n\
                   garbage line\n";
        let reading = parse_tsv(tsv);
        let text: Vec<Vec<&str>> = reading
            .lines
            .iter()
            .map(|line| line.iter().map(|w| w.text.as_str()).collect())
            .collect();
        assert_eq!(
            text,
            vec![vec!["Quarterly", "maintenance"], vec!["The"], vec!["§14"]]
        );
        assert_eq!(reading.words, 4);
        assert!((reading.confidence - 352.4).abs() < 0.1);
        // The smudge was seen too.
        assert_eq!(reading.seen, 5);
        assert!((reading.seen_confidence - 364.4).abs() < 0.1);
        assert!(!reading.doubtful());
        assert_eq!(reading.lines[0][0].left, 112.0);
        assert_eq!(reading.lines[0][0].height, 49.0);

        let nothing = parse_tsv("level\tpage_num\n");
        assert_eq!(nothing.words, 0);
        assert!(!nothing.doubtful());
    }

    #[test]
    fn a_page_of_guesses_is_doubted() {
        let reading = |seen: usize, seen_confidence: f32, words: usize, confidence: f32| Reading {
            lines: Vec::new(),
            words,
            confidence,
            seen,
            seen_confidence,
        };
        // A dense page read upside down: half of its words were discarded,
        // and the rest came out convincing enough by chance.
        assert!(reading(250, 7725.0, 114, 6950.0).doubtful());
        // The same page the right way up.
        assert!(!reading(246, 23470.0, 244, 23400.0).doubtful());
        // Too little to tell: a logo, a page number.
        assert!(!reading(4, 60.0, 0, 0.0).doubtful());
        assert!(reading(5, 100.0, 0, 0.0).doubtful());
    }
}
