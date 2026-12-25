//! End-to-end tests of the engine's second lane: scanned documents and
//! pictures are found, read by a recogniser, and become searchable.
//!
//! Most tests use a stand-in for the Tesseract program (a shell script that
//! "reads" the same word on every page and notes each call), so that what
//! the engine does can be told exactly. Those run on Unix only. The tests at
//! the end use whatever real recogniser the computer has and are skipped
//! where there is none.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime};

use anything_core::config::DataPaths;
use anything_core::engine::{Engine, EngineOptions, FileTables, Recognition};
use anything_core::ocr::Recognizer;
use anything_core::query::SearchOptions;
use anything_core::search::SearchRequest;
use anything_core::table::ContentState;

const WAIT: Option<Duration> = Some(Duration::from_secs(600));
const DAY: Duration = Duration::from_secs(86_400);

struct Env {
    _tmp: tempfile::TempDir,
    /// Where the stand-in recogniser lives.
    #[cfg_attr(not(unix), allow(dead_code))]
    base: PathBuf,
    home: PathBuf,
    docs: PathBuf,
}

fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let home = base.join("home");
    let docs = base.join("docs");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&docs).unwrap();
    Env {
        _tmp: tmp,
        base,
        home,
        docs,
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/ocr")
        .join(name)
}

/// Make `path` look as if it was last written `days` days ago, which also
/// spares the test the wait for files that may still be written.
fn age(path: &Path, days: u32) {
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(SystemTime::now() - DAY * days).unwrap();
}

/// Copy a fixture into the indexed folder.
fn put(env: &Env, name: &str, days: u32) -> PathBuf {
    let to = env.docs.join(name);
    std::fs::copy(fixture(name), &to).unwrap();
    age(&to, days);
    to
}

/// A blank picture of the given width, large enough on disk to be read.
#[cfg_attr(not(unix), allow(dead_code))]
fn blank_picture(env: &Env, name: &str, width: u32, days: u32) -> PathBuf {
    let path = env.docs.join(name);
    image::GrayImage::from_pixel(width, 120, image::Luma([255]))
        .save(&path)
        .unwrap();
    age(&path, days);
    path
}

fn open(env: &Env, recognition: Recognition) -> Engine {
    Engine::open(EngineOptions {
        paths: DataPaths::in_dir(&env.home),
        read_only: false,
        worker_exe: None,
        live: false,
        check_now: false,
        recognition,
        file_tables: FileTables::Off,
        online_files: anything_core::engine::OnlineFiles::System,
    })
    .unwrap()
}

fn root_of(env: &Env) -> String {
    env.docs.to_str().unwrap().to_string()
}

/// Names of the files in which `text` is found.
fn found(engine: &Engine, text: &str) -> Vec<String> {
    let request = SearchRequest {
        text: text.into(),
        options: SearchOptions::default(),
        ..Default::default()
    };
    let results = engine.search(&request, &AtomicBool::new(false)).unwrap();
    let mut names: Vec<String> = results
        .hits
        .iter()
        .filter_map(|hit| engine.entry(hit.id))
        .map(|info| info.name)
        .collect();
    names.sort();
    names
}

fn state_of(engine: &Engine, name: &str) -> ContentState {
    let request = SearchRequest {
        text: name.into(),
        ..Default::default()
    };
    let results = engine.search(&request, &AtomicBool::new(false)).unwrap();
    results
        .hits
        .iter()
        .filter_map(|hit| engine.entry(hit.id))
        .find(|info| info.name == name)
        .unwrap_or_else(|| panic!("{name} is not in the index"))
        .content
}

/// A stand-in for the Tesseract program.
#[cfg(unix)]
mod stand_in {
    use super::*;

    pub struct StandIn {
        pub recognizer: Recognizer,
        script: PathBuf,
        log: PathBuf,
        fail: PathBuf,
    }

    impl StandIn {
        /// The sizes of the pictures it was given, in the order of the calls.
        pub fn calls(&self) -> Vec<u64> {
            std::fs::read_to_string(&self.log)
                .unwrap_or_default()
                .lines()
                .map(|line| line.trim().parse().unwrap())
                .collect()
        }

        /// From now on every page is one it cannot read.
        pub fn break_pages(&self) {
            std::fs::write(&self.fail, "").unwrap();
        }

        /// From now on the program is gone.
        pub fn remove(&self) {
            std::fs::remove_file(&self.script).unwrap();
        }

        pub fn recognition(&self) -> Recognition {
            Recognition::With(self.recognizer.clone())
        }
    }

    /// Reads "platypus" on every page.
    pub fn stand_in(env: &Env) -> StandIn {
        use std::os::unix::fs::PermissionsExt;
        let script = env.base.join("tesseract");
        let log = env.base.join("calls.log");
        let fail = env.base.join("fail");
        let text = format!(
            r#"#!/bin/sh
case "$1" in
--version) echo "tesseract 5.9.9"; exit 0 ;;
--list-langs) echo "List of available languages (2):"; echo eng; echo deu; exit 0 ;;
esac
bytes=$(wc -c)
echo "$bytes" >> "{log}"
if [ -f "{fail}" ]; then echo "cannot make sense of this" >&2; exit 1; fi
printf 'level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n'
printf '5\t1\t1\t1\t1\t1\t10\t10\t80\t20\t96.0\tplatypus\n'
"#,
            log = log.display(),
            fail = fail.display(),
        );
        std::fs::write(&script, text).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        // A program that was written a moment ago can be "busy" for an
        // instant when another thread of the test starts a process.
        let recognizer = (0..50)
            .find_map(|_| {
                let found = Recognizer::tesseract_at(&script);
                if found.is_none() {
                    std::thread::sleep(Duration::from_millis(20));
                }
                found
            })
            .expect("the stand-in is accepted as Tesseract");
        StandIn {
            recognizer,
            script,
            log,
            fail,
        }
    }

    /// One reading thread, so that the order of the calls means something.
    fn one_at_a_time(engine: &Engine) {
        let mut config = engine.config();
        config.ocr_threads = 1;
        engine.set_config(config).unwrap();
    }

    #[test]
    fn scans_and_pictures_become_searchable() {
        let env = env();
        let reader = stand_in(&env);
        put(&env, "scan.pdf", 3);
        put(&env, "mixed.pdf", 2);
        blank_picture(&env, "whiteboard.bmp", 400, 1);
        let engine = open(&env, reader.recognition());
        engine.add_root(&root_of(&env)).unwrap();
        assert!(engine.wait_idle(WAIT));

        // Two scanned pages, the scanned page of the mixed document, and
        // the picture.
        assert_eq!(reader.calls().len(), 4);
        assert_eq!(
            found(&engine, "platypus"),
            ["mixed.pdf", "scan.pdf", "whiteboard.bmp"]
        );
        // What the mixed document has as text is still there.
        assert_eq!(found(&engine, "albatross"), ["mixed.pdf"]);
        for name in ["scan.pdf", "mixed.pdf", "whiteboard.bmp"] {
            assert_eq!(state_of(&engine, name), ContentState::Indexed, "{name}");
        }
        let status = engine.status();
        assert!(!status.busy);
        assert_eq!(status.content_pending, 0);
        assert_eq!(status.content_indexed, 3);
        assert_eq!(status.content_failed, 0);
        assert!(
            status.recent_errors.is_empty(),
            "{:?}",
            status.recent_errors
        );
        assert!(status.ocr.enabled);
        assert_eq!(status.ocr.waiting, 0);
        assert!(!status.ocr.reading);
        assert_eq!(status.ocr.current, None);
        assert_eq!(status.ocr.pages_read, 4);
        assert_eq!(
            status.ocr.reader.as_deref(),
            Some(
                reader
                    .recognizer
                    .describe(&reader.recognizer.languages(&[]))
                    .as_str()
            )
        );
    }

    #[test]
    fn nothing_is_read_twice() {
        let env = env();
        let reader = stand_in(&env);
        let scan = put(&env, "scan.pdf", 3);
        let picture = blank_picture(&env, "whiteboard.bmp", 400, 1);
        {
            let engine = open(&env, reader.recognition());
            engine.add_root(&root_of(&env)).unwrap();
            assert!(engine.wait_idle(WAIT));
            assert_eq!(reader.calls().len(), 3);
        }
        // Another run: everything is known.
        {
            let engine = open(&env, reader.recognition());
            assert!(engine.wait_idle(WAIT));
            engine.rescan();
            assert!(engine.wait_idle(WAIT));
            assert_eq!(reader.calls().len(), 3);
            assert_eq!(engine.status().ocr.pages_read, 0);
            assert_eq!(found(&engine, "platypus"), ["scan.pdf", "whiteboard.bmp"]);
        }
        // The files are written anew with what they had before (a copy, a
        // restored backup): they are read again, but from memory.
        age(&scan, 2);
        age(&picture, 0);
        // And one of them a second time under another name.
        std::fs::copy(&scan, env.docs.join("copy of scan.pdf")).unwrap();
        age(&env.docs.join("copy of scan.pdf"), 5);
        let engine = open(&env, reader.recognition());
        engine.rescan();
        assert!(engine.wait_idle(WAIT));
        assert_eq!(reader.calls().len(), 3);
        let status = engine.status();
        assert_eq!(status.ocr.pages_read, 0);
        assert_eq!(status.ocr.waiting, 0);
        assert_eq!(
            found(&engine, "platypus"),
            ["copy of scan.pdf", "scan.pdf", "whiteboard.bmp"]
        );
    }

    #[test]
    fn every_sheet_of_a_fax_is_read_and_remembered() {
        let env = env();
        let reader = stand_in(&env);
        let fax = put(&env, "fax.tif", 3);
        let engine = open(&env, reader.recognition());
        engine.add_root(&root_of(&env)).unwrap();
        assert!(engine.wait_idle(WAIT));
        assert_eq!(reader.calls().len(), 2);
        let pages = |engine: &Engine| {
            let request = SearchRequest {
                text: "platypus".into(),
                ..Default::default()
            };
            let results = engine.search(&request, &AtomicBool::new(false)).unwrap();
            let preview = engine
                .preview(&results.plan, results.hits[0].id, 1 << 20, 100)
                .unwrap();
            let on: Vec<usize> = preview
                .highlights
                .iter()
                .map(|&(start, _)| preview.page_at(start))
                .collect();
            (preview.page_count(), on)
        };
        assert_eq!(pages(&engine), (2, vec![1, 2]));
        drop(engine);

        // Met again (here: written anew), both sheets come from memory.
        age(&fax, 1);
        let engine = open(&env, reader.recognition());
        engine.rescan();
        assert!(engine.wait_idle(WAIT));
        assert_eq!(reader.calls().len(), 2);
        assert_eq!(engine.status().ocr.pages_read, 0);
        assert_eq!(pages(&engine), (2, vec![1, 2]));
    }

    #[test]
    fn the_newest_are_read_first() {
        let env = env();
        let reader = stand_in(&env);
        // Told apart by their sizes.
        blank_picture(&env, "oldest.bmp", 300, 30);
        blank_picture(&env, "newest.bmp", 400, 1);
        blank_picture(&env, "middle.bmp", 500, 10);
        blank_picture(&env, "old.bmp", 600, 20);
        let engine = open(&env, reader.recognition());
        one_at_a_time(&engine);
        engine.add_root(&root_of(&env)).unwrap();
        assert!(engine.wait_idle(WAIT));
        let calls = reader.calls();
        assert_eq!(calls.len(), 4);
        let mut by_size = calls.clone();
        by_size.sort_unstable();
        let width_of = |bytes: u64| 300 + 100 * by_size.iter().position(|&b| b == bytes).unwrap();
        let order: Vec<usize> = calls.iter().map(|&bytes| width_of(bytes)).collect();
        assert_eq!(order, [400, 500, 600, 300]);
    }

    #[test]
    fn long_documents_are_read_up_to_the_limit() {
        let env = env();
        let reader = stand_in(&env);
        put(&env, "scan.pdf", 3);
        let engine = open(&env, reader.recognition());
        let mut config = engine.config();
        config.ocr_max_pages = 1;
        engine.set_config(config).unwrap();
        engine.add_root(&root_of(&env)).unwrap();
        assert!(engine.wait_idle(WAIT));
        assert_eq!(reader.calls().len(), 1);
        assert_eq!(found(&engine, "platypus"), ["scan.pdf"]);
        assert_eq!(state_of(&engine, "scan.pdf"), ContentState::Indexed);
        let status = engine.status();
        assert_eq!(status.recent_errors.len(), 1, "{:?}", status.recent_errors);
        assert!(status.recent_errors[0].0.ends_with("scan.pdf"));
        assert!(
            status.recent_errors[0].1.contains("only the first 1 of 2"),
            "{:?}",
            status.recent_errors
        );
    }

    #[test]
    fn recognition_can_be_turned_on_later() {
        let env = env();
        let reader = stand_in(&env);
        put(&env, "scan.pdf", 3);
        put(&env, "mixed.pdf", 2);
        blank_picture(&env, "whiteboard.bmp", 400, 1);
        let engine = open(&env, reader.recognition());
        let mut config = engine.config();
        config.ocr = false;
        engine.set_config(config.clone()).unwrap();
        engine.add_root(&root_of(&env)).unwrap();
        assert!(engine.wait_idle(WAIT));

        assert!(reader.calls().is_empty());
        assert_eq!(found(&engine, "platypus"), [] as [&str; 0]);
        // The typed page is found all the same.
        assert_eq!(found(&engine, "albatross"), ["mixed.pdf"]);
        assert_eq!(state_of(&engine, "scan.pdf"), ContentState::Scanned);
        assert_eq!(state_of(&engine, "mixed.pdf"), ContentState::Scanned);
        // Pictures are not even looked at.
        assert_eq!(state_of(&engine, "whiteboard.bmp"), ContentState::None);
        let status = engine.status();
        assert!(!status.busy);
        assert!(!status.ocr.enabled);
        assert_eq!(status.ocr.reader, None);
        assert_eq!(status.ocr.waiting, 2);
        assert_eq!(status.content_failed, 0);

        let mut config = engine.config();
        config.ocr = true;
        engine.set_config(config).unwrap();
        assert!(engine.wait_idle(WAIT));
        assert_eq!(reader.calls().len(), 4);
        assert_eq!(
            found(&engine, "platypus"),
            ["mixed.pdf", "scan.pdf", "whiteboard.bmp"]
        );
        let status = engine.status();
        assert!(status.ocr.enabled);
        assert_eq!(status.ocr.waiting, 0);

        // And off again: what was read stays, pictures leave the index's
        // contents.
        let mut config = engine.config();
        config.ocr_images = false;
        engine.set_config(config).unwrap();
        assert!(engine.wait_idle(WAIT));
        assert_eq!(found(&engine, "platypus"), ["mixed.pdf", "scan.pdf"]);
        assert_eq!(reader.calls().len(), 4);
    }

    #[test]
    fn pages_that_cannot_be_read_are_reported() {
        let env = env();
        let reader = stand_in(&env);
        reader.break_pages();
        put(&env, "scan.pdf", 3);
        put(&env, "mixed.pdf", 2);
        let engine = open(&env, reader.recognition());
        engine.add_root(&root_of(&env)).unwrap();
        assert!(engine.wait_idle(WAIT));

        assert_eq!(reader.calls().len(), 3);
        assert_eq!(found(&engine, "platypus"), [] as [&str; 0]);
        // Nothing of the scan could be read; the mixed document keeps what
        // it has.
        assert_eq!(state_of(&engine, "scan.pdf"), ContentState::Failed);
        assert_eq!(state_of(&engine, "mixed.pdf"), ContentState::Indexed);
        assert_eq!(found(&engine, "albatross"), ["mixed.pdf"]);
        let status = engine.status();
        assert!(!status.busy);
        assert_eq!(status.content_failed, 1);
        assert_eq!(status.ocr.waiting, 0);
        let mut reported: Vec<&str> = status
            .recent_errors
            .iter()
            .map(|(path, _)| path.rsplit('/').next().unwrap())
            .collect();
        reported.sort_unstable();
        assert_eq!(reported, ["mixed.pdf", "scan.pdf"]);
        assert!(
            status.recent_errors.iter().all(|(_, m)| m.contains("page")),
            "{:?}",
            status.recent_errors
        );
    }

    #[test]
    fn a_recogniser_that_disappears_leaves_the_scans_waiting() {
        let env = env();
        let reader = stand_in(&env);
        reader.remove();
        put(&env, "scan.pdf", 3);
        put(&env, "mixed.pdf", 2);
        let engine = open(&env, reader.recognition());
        engine.add_root(&root_of(&env)).unwrap();
        // It gives up rather than try for ever.
        assert!(engine.wait_idle(WAIT));
        let status = engine.status();
        assert!(!status.busy);
        assert_eq!(status.ocr.reader, None);
        assert_eq!(status.ocr.waiting, 2);
        assert_eq!(state_of(&engine, "scan.pdf"), ContentState::Scanned);
        assert_eq!(found(&engine, "albatross"), ["mixed.pdf"]);
        assert!(
            status
                .recent_errors
                .iter()
                .any(|(_, m)| m.contains("cannot start")),
            "{:?}",
            status.recent_errors
        );
    }

    #[test]
    fn a_changed_scan_is_read_again() {
        let env = env();
        let reader = stand_in(&env);
        let path = env.docs.join("paper.pdf");
        std::fs::copy(fixture("scan.pdf"), &path).unwrap();
        age(&path, 3);
        let engine = open(&env, reader.recognition());
        engine.add_root(&root_of(&env)).unwrap();
        assert!(engine.wait_idle(WAIT));
        assert_eq!(reader.calls().len(), 2);
        assert_eq!(found(&engine, "platypus"), ["paper.pdf"]);

        // Replaced by a document that needs no reading.
        std::fs::copy(fixture("../sample.pdf"), &path).unwrap();
        age(&path, 1);
        engine.rescan();
        assert!(engine.wait_idle(WAIT));
        assert_eq!(found(&engine, "platypus"), [] as [&str; 0]);
        assert_eq!(state_of(&engine, "paper.pdf"), ContentState::Indexed);
        assert_eq!(reader.calls().len(), 2);

        // And by another scan.
        std::fs::copy(fixture("mixed.pdf"), &path).unwrap();
        age(&path, 0);
        engine.rescan();
        assert!(engine.wait_idle(WAIT));
        assert_eq!(found(&engine, "platypus"), ["paper.pdf"]);
        assert_eq!(found(&engine, "albatross"), ["paper.pdf"]);
        assert_eq!(reader.calls().len(), 3);
    }
}

#[test]
fn without_a_recogniser_scans_wait_and_typed_pages_are_found() {
    let env = env();
    put(&env, "scan.pdf", 3);
    put(&env, "mixed.pdf", 2);
    put(&env, "note.png", 1);
    let engine = open(&env, Recognition::Off);
    engine.add_root(&root_of(&env)).unwrap();
    assert!(engine.wait_idle(WAIT));
    let status = engine.status();
    assert!(!status.busy);
    assert!(status.ocr.enabled);
    assert_eq!(status.ocr.reader, None);
    assert_eq!(status.ocr.waiting, 3);
    assert!(!status.ocr.reading);
    assert_eq!(status.content_pending, 0);
    assert_eq!(status.content_failed, 0);
    assert_eq!(found(&engine, "albatross"), ["mixed.pdf"]);
    assert_eq!(state_of(&engine, "scan.pdf"), ContentState::Scanned);
    assert_eq!(state_of(&engine, "mixed.pdf"), ContentState::Scanned);
    assert_eq!(state_of(&engine, "note.png"), ContentState::Pending);
}

#[test]
fn an_index_from_before_reads_its_pdfs_again() {
    let env = env();
    put(&env, "scan.pdf", 3);
    put(&env, "mixed.pdf", 2);
    std::fs::write(env.docs.join("plain.txt"), "nothing to see").unwrap();
    age(&env.docs.join("plain.txt"), 1);
    let marker = DataPaths::in_dir(&env.home).data_dir.join("index-format");
    {
        let engine = open(&env, Recognition::Off);
        engine.add_root(&root_of(&env)).unwrap();
        assert!(engine.wait_idle(WAIT));
        assert_eq!(engine.status().files_read, 3);
    }
    assert_eq!(std::fs::read_to_string(&marker).unwrap().trim(), "2");
    // An index of today is left alone.
    {
        let engine = open(&env, Recognition::Off);
        assert!(engine.wait_idle(WAIT));
        assert_eq!(engine.status().files_read, 0);
    }
    // One from before there was a note: the PDF files, and only those.
    std::fs::remove_file(&marker).unwrap();
    {
        let engine = open(&env, Recognition::Off);
        assert!(engine.wait_idle(WAIT));
        let status = engine.status();
        assert_eq!(status.files_read, 2);
        assert_eq!(status.ocr.waiting, 2);
        assert_eq!(found(&engine, "albatross"), ["mixed.pdf"]);
    }
    assert_eq!(std::fs::read_to_string(&marker).unwrap().trim(), "2");
}

/// A recogniser that the program around the engine brought along (as the
/// Android app does) reads in this process, with no program to start: so
/// this runs everywhere.
#[test]
fn a_recogniser_that_was_brought_along_reads_scans_and_pictures() {
    use anything_core::ocr::{FoundWord, GrayPicture, HostRecognizer};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// Reads "platypus" on every page, and counts the pages.
    struct Reads(AtomicUsize);
    impl HostRecognizer for Reads {
        fn recognize(
            &self,
            picture: GrayPicture<'_>,
            _languages: &[String],
        ) -> Result<Vec<Vec<FoundWord>>, String> {
            assert_eq!(
                picture.pixels.len(),
                (picture.width * picture.height) as usize
            );
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(vec![vec![FoundWord {
                text: "platypus".into(),
                left: 10.0,
                top: 10.0,
                width: 80.0,
                height: 20.0,
            }]])
        }
    }

    let env = env();
    let reads = Arc::new(Reads(AtomicUsize::new(0)));
    let recognizer = Recognizer::hosted("Stand-in", vec!["Latin".into()], reads.clone());
    put(&env, "scan.pdf", 3);
    put(&env, "mixed.pdf", 2);
    blank_picture(&env, "whiteboard.bmp", 400, 1);
    let engine = open(&env, Recognition::With(recognizer));
    engine.add_root(&root_of(&env)).unwrap();
    assert!(engine.wait_idle(WAIT));

    // Two scanned pages, the scanned page of the mixed document, and the
    // picture.
    assert_eq!(reads.0.load(Ordering::Relaxed), 4);
    assert_eq!(
        found(&engine, "platypus"),
        ["mixed.pdf", "scan.pdf", "whiteboard.bmp"]
    );
    // What the mixed document has as text is still there.
    assert_eq!(found(&engine, "albatross"), ["mixed.pdf"]);
    let status = engine.status();
    assert_eq!(status.ocr.reader.as_deref(), Some("Stand-in (Latin)"));
    assert_eq!(status.ocr.waiting, 0);
    assert_eq!(status.ocr.pages_read, 4);
    assert!(
        status.recent_errors.is_empty(),
        "{:?}",
        status.recent_errors
    );
}

/// With the recogniser this computer has.
#[test]
fn a_real_recogniser_reads_the_fixtures() {
    let Some(recognizer) = Recognizer::detect() else {
        eprintln!("skipped: no text recognition on this computer");
        return;
    };
    // The fixtures are written in English. Asked for no language the
    // recogniser reads in the language of the computer, which gives these
    // pages back as other words ("Reykj avik" from a Chinese one).
    if recognizer.resolve("en").is_none() {
        eprintln!("skipped: no English text recognition on this computer");
        return;
    }
    let env = env();
    for (name, days) in [
        ("scan.pdf", 6),
        ("mixed.pdf", 5),
        ("note.png", 4),
        ("fax.tif", 3),
        ("photo.jpg", 2),
        // Too small to hold any writing.
        ("icon.png", 1),
    ] {
        put(&env, name, days);
    }
    let engine = open(&env, Recognition::With(recognizer));
    let mut config = engine.config();
    config.ocr_languages = vec!["en".to_string()];
    engine.set_config(config).unwrap();
    engine.add_root(&root_of(&env)).unwrap();
    assert!(engine.wait_idle(WAIT));

    assert_eq!(found(&engine, "Zanzibar"), ["scan.pdf"]);
    // On the second page of the same document.
    assert_eq!(found(&engine, "lighthouse keeper"), ["scan.pdf"]);
    assert_eq!(found(&engine, "albatross"), ["mixed.pdf"]);
    assert_eq!(found(&engine, "Reykjavik"), ["mixed.pdf"]);
    assert_eq!(found(&engine, "walrus exhibition"), ["note.png"]);
    assert_eq!(found(&engine, "cinnamon"), ["fax.tif"]);
    assert_eq!(found(&engine, "harbour master"), ["fax.tif"]);

    for name in ["scan.pdf", "mixed.pdf", "note.png", "fax.tif"] {
        assert_eq!(state_of(&engine, name), ContentState::Indexed, "{name}");
    }
    // A photograph has no words; that is not a failure. (A recogniser may
    // take a shadow for a letter or two, which is none either.)
    let photo = state_of(&engine, "photo.jpg");
    assert!(
        matches!(photo, ContentState::Failed | ContentState::Indexed),
        "{photo:?}"
    );
    assert_eq!(state_of(&engine, "icon.png"), ContentState::None);
    let status = engine.status();
    assert!(!status.busy);
    assert_eq!(
        status.content_indexed,
        4 + usize::from(photo == ContentState::Indexed)
    );
    assert_eq!(status.content_failed, 0);
    assert_eq!(status.ocr.waiting, 0);
    assert!(status.ocr.reader.is_some());
    // 2 + 1 + 1 + 2 pages with writing, and the photograph.
    assert_eq!(status.ocr.pages_read, 7);
    assert!(
        status.recent_errors.is_empty(),
        "{:?}",
        status.recent_errors
    );
}
