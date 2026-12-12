//! Scans that take their list from the file table of a drive: what the
//! engine makes of one, when it asks for one, and what it does without.
//!
//! The first tests hand the engine the table of a volume from
//! `tests/fixtures/ntfs`, which works on every system. The last ones, for
//! Windows only, read the table of the drive the tests run on, which takes
//! the rights of an administrator: without them they say so and pass,
//! unless `ANYTHING_REQUIRE_FILE_TABLE` is set, as it is where the tests
//! are known to run with those rights.

use std::io::{Cursor, Read};
use std::path::{Path, PathBuf, MAIN_SEPARATOR};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anything_core::config::{Config, DataPaths};
use anything_core::engine::{Engine, EngineOptions, FileTables, Recognition, WatchStatus};
use anything_core::ntfs::{read_snapshot, FileTableUse, NtfsError, Place, Snapshot, Volumes};
use anything_core::query::{SearchMode, SearchOptions};
use anything_core::search::SearchRequest;
use anything_core::table::EntryInfo;

const WAIT: Option<Duration> = Some(Duration::from_secs(60));

/// The image of the volume `name` of the fixtures.
fn image(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/ntfs")
        .join(format!("{name}.zip"));
    let mut archive = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    let mut image = Vec::new();
    archive
        .by_name("volume.img")
        .unwrap()
        .read_to_end(&mut image)
        .unwrap();
    image
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Answer {
    /// The table is read.
    Read,
    /// This program may not, and there is nobody to ask.
    Denied,
    /// The person asked said no.
    DeniedUnlessAsked,
}

type Hook = Box<dyn Fn() + Send>;

/// A computer whose one NTFS drive holds the volume of a fixture, with
/// `root` as its root folder.
struct OneDrive {
    root: String,
    image: Vec<u8>,
    answer: Mutex<Answer>,
    /// For every time the table was asked for: whether asking was allowed.
    asked: Mutex<Vec<bool>>,
    /// Run when the table has been read, before it is handed over.
    after_reading: Mutex<Option<Hook>>,
}

impl std::fmt::Debug for OneDrive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "OneDrive({})", self.root)
    }
}

impl OneDrive {
    fn new(root: &Path, answer: Answer) -> Arc<OneDrive> {
        Arc::new(OneDrive {
            root: root.to_str().unwrap().to_string(),
            image: image("ordinary"),
            answer: Mutex::new(answer),
            asked: Mutex::new(Vec::new()),
            after_reading: Mutex::new(None),
        })
    }

    fn asked(&self) -> Vec<bool> {
        self.asked.lock().unwrap().clone()
    }
}

impl Volumes for OneDrive {
    fn place_of(&self, folder: &str) -> Option<Place> {
        let rest = folder.strip_prefix(&self.root)?;
        if !rest.is_empty() && !rest.starts_with(MAIN_SEPARATOR) {
            return None;
        }
        Some(Place {
            drive: 'X',
            below: rest
                .split(MAIN_SEPARATOR)
                .filter(|part| !part.is_empty())
                .map(str::to_string)
                .collect(),
        })
    }

    fn read(&self, drive: char, ask: bool, cancel: &AtomicBool) -> Result<Snapshot, NtfsError> {
        assert_eq!(drive, 'X');
        self.asked.lock().unwrap().push(ask);
        let answer = *self.answer.lock().unwrap();
        match (answer, ask) {
            (Answer::Denied, _) | (Answer::DeniedUnlessAsked, false) => Err(NtfsError::Denied),
            (Answer::DeniedUnlessAsked, true) => Err(NtfsError::Unavailable(
                "the permission Windows asked for was not given".into(),
            )),
            (Answer::Read, _) => {
                let snapshot = read_snapshot(&mut Cursor::new(&self.image), cancel)?;
                if let Some(hook) = &*self.after_reading.lock().unwrap() {
                    hook();
                }
                Ok(snapshot)
            }
        }
    }
}

struct Env {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    root: PathBuf,
}

fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let (home, root) = (base.join("home"), base.join("drive"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&root).unwrap();
    Env {
        _tmp: tmp,
        home,
        root,
    }
}

fn open(env: &Env, file_tables: FileTables, live: bool) -> Engine {
    let engine = Engine::open(EngineOptions {
        paths: DataPaths::in_dir(&env.home),
        read_only: false,
        worker_exe: None,
        live,
        recognition: Recognition::Off,
        file_tables,
        online_files: anything_core::engine::OnlineFiles::System,
    })
    .unwrap();
    // What it does at start-up, it does by itself; what the tests then
    // tell it to do is asked for.
    assert!(engine.wait_idle(WAIT));
    engine
}

/// Names only: the files of the fixture are not on any disk.
fn config(roots: &[&Path], from_table: bool) -> Config {
    Config {
        roots: roots
            .iter()
            .map(|root| root.to_str().unwrap().to_string())
            .collect(),
        index_contents: false,
        ntfs_fast_scan: from_table,
        ..Config::default()
    }
}

/// What a search for `text` in names finds, by path.
fn found(engine: &Engine, text: &str) -> Vec<EntryInfo> {
    let request = SearchRequest {
        text: text.into(),
        options: SearchOptions {
            mode: SearchMode::Names,
            ..Default::default()
        },
        ..Default::default()
    };
    let results = engine.search(&request, &AtomicBool::new(false)).unwrap();
    let mut entries: Vec<EntryInfo> = results
        .hits
        .iter()
        .filter_map(|hit| engine.entry(hit.id))
        .collect();
    entries.sort_by_key(|entry| entry.path());
    entries
}

fn paths(engine: &Engine, text: &str) -> Vec<String> {
    found(engine, text).iter().map(EntryInfo::path).collect()
}

fn below(root: &Path, path: &str) -> String {
    path.split('/')
        .fold(root.to_path_buf(), |a, b| a.join(b))
        .to_str()
        .unwrap()
        .to_string()
}

fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_scan_takes_its_list_from_the_file_table() {
    let env = env();
    let drive = OneDrive::new(&env.root, Answer::Read);
    let engine = open(&env, FileTables::With(drive.clone()), false);
    engine.set_config(config(&[&env.root], true)).unwrap();
    assert!(engine.wait_idle(WAIT));

    // Nothing of this is on a disk: it is all from the table.
    let status = engine.status();
    assert_eq!(status.file_table, FileTableUse::Used);
    let thesis = found(&engine, "thesis");
    assert_eq!(thesis.len(), 1);
    assert_eq!(thesis[0].path(), below(&env.root, "Documents/thesis.docx"));
    assert_eq!(thesis[0].size, 300_000);
    assert_eq!(thesis[0].mtime, 1_700_259_200_000_000_000);
    assert!(!thesis[0].is_dir);
    assert_eq!(
        paths(&engine, "tax return"),
        [below(&env.root, "Documents/Letters/2023/tax return.pdf")]
    );
    let letters = found(&engine, "Letters");
    assert!(letters.iter().any(|entry| entry.is_dir));
    // As for any scan: what is hidden or excluded is left out, …
    assert!(paths(&engine, "inside.txt").is_empty());
    assert!(paths(&engine, "desktop.ini").is_empty());
    // … and of a link the file system has the say, which knows of none
    // here.
    assert!(paths(&engine, "link to the letter").is_empty());
    assert_eq!(paths(&engine, "file 250.txt").len(), 1);
    assert_eq!(paths(&engine, "another name for the same file").len(), 40);
    // The person using the program set this up: asking was allowed.
    assert_eq!(drive.asked(), [true]);

    // Only a part of the drive: what is below the folder, and nothing else.
    let part = env.root.join("Documents").join("Letters");
    std::fs::create_dir_all(&part).unwrap();
    engine.set_config(config(&[&part], true)).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert!(paths(&engine, "thesis").is_empty());
    assert_eq!(
        paths(&engine, "tax return"),
        [below(&env.root, "Documents/Letters/2023/tax return.pdf")]
    );
    assert_eq!(engine.status().file_table, FileTableUse::Used);
}

#[test]
fn without_the_table_the_folders_are_gone_through() {
    let env = env();
    std::fs::create_dir_all(env.root.join("real")).unwrap();
    std::fs::write(env.root.join("real").join("on the disk.txt"), "here").unwrap();
    let second = env.root.join("real");
    let drive = OneDrive::new(&env.root, Answer::Denied);
    config(&[&env.root, &second], true)
        .save(&DataPaths::in_dir(&env.home).config_file)
        .unwrap();

    // At start-up nobody is asked; without the rights it is the folders.
    let engine = open(&env, FileTables::With(drive.clone()), false);
    assert_eq!(
        paths(&engine, "on the disk"),
        [below(&env.root, "real/on the disk.txt")]
    );
    assert!(paths(&engine, "thesis").is_empty());
    assert_eq!(
        engine.status().file_table,
        FileTableUse::Unavailable(
            "only an administrator may read the file table of a drive".into()
        )
    );
    // Once for the two folders, which are on the one drive.
    assert_eq!(drive.asked(), [false]);

    // A scan that was asked for may ask; with nobody to answer, each
    // folder tries for itself and gets the same reply.
    engine.rescan();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(drive.asked(), [false, true]);
    assert_eq!(paths(&engine, "on the disk").len(), 1);

    // Somebody who answers no is not asked a second time for the second
    // folder; the next time a scan is asked for, again.
    *drive.answer.lock().unwrap() = Answer::DeniedUnlessAsked;
    engine.rescan();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(drive.asked(), [false, true, true]);
    assert_eq!(
        engine.status().file_table,
        FileTableUse::Unavailable("the permission Windows asked for was not given".into())
    );
    assert_eq!(paths(&engine, "on the disk").len(), 1);

    // With the rights: one reading for both folders, and what the table
    // lists replaces what the folders held.
    *drive.answer.lock().unwrap() = Answer::Read;
    engine.rescan();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(drive.asked(), [false, true, true, true]);
    assert_eq!(engine.status().file_table, FileTableUse::Used);
    assert_eq!(paths(&engine, "thesis").len(), 1);
    assert!(paths(&engine, "on the disk").is_empty());

    // Switched off: the folders again, and nobody is asked.
    engine
        .set_config(config(&[&env.root, &second], false))
        .unwrap();
    engine.rescan();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(drive.asked().len(), 4);
    assert_eq!(engine.status().file_table, FileTableUse::Off);
    assert_eq!(paths(&engine, "on the disk").len(), 1);
    assert!(paths(&engine, "thesis").is_empty());
}

#[test]
fn what_changes_while_a_table_is_in_use_is_looked_at_again() {
    // A table shows the volume as it was when the table was read. Here the
    // folder Documents changes right after: whatever the table says of
    // it, in the end the index must hold what is on the disk.
    let env = env();
    let documents = env.root.join("Documents");
    std::fs::create_dir_all(&documents).unwrap();
    std::fs::write(documents.join("kept.txt"), "kept").unwrap();
    // Windows also reports a change of the folder Documents itself, which
    // has the folder above it looked at again; what the table alone knows
    // there is gone then. Projects is on the disk too, so it stays.
    std::fs::create_dir_all(env.root.join("Projects")).unwrap();
    let drive = OneDrive::new(&env.root, Answer::Read);
    let engine = open(&env, FileTables::With(drive.clone()), true);

    // First through the folders, which also has them watched.
    engine.set_config(config(&[&env.root], false)).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert_ne!(engine.status().watch, WatchStatus::Off);
    assert_eq!(
        paths(&engine, "kept.txt"),
        [below(&env.root, "Documents/kept.txt")]
    );

    let changing = documents.clone();
    *drive.after_reading.lock().unwrap() = Some(Box::new(move || {
        std::fs::write(changing.join("new.txt"), "new").unwrap();
        // Long enough for the change to be noticed and dealt with before
        // the listings from the table arrive.
        std::thread::sleep(Duration::from_millis(1500));
    }));
    engine.set_config(config(&[&env.root], true)).unwrap();
    engine.rescan();
    wait_for("the folder as it is on the disk", || {
        engine.status().file_table == FileTableUse::Used
            && paths(&engine, "thesis").is_empty()
            && paths(&engine, "new.txt").len() == 1
            && paths(&engine, "kept.txt").len() == 1
    });
    assert!(engine.wait_idle(WAIT));
    // The folder that changed is as on the disk, with nothing left of
    // what the table said was in it …
    assert!(paths(&engine, "thesis").is_empty());
    assert!(paths(&engine, "tax return").is_empty());
    assert_eq!(
        paths(&engine, "new.txt"),
        [below(&env.root, "Documents/new.txt")]
    );
    assert_eq!(
        paths(&engine, "kept.txt"),
        [below(&env.root, "Documents/kept.txt")]
    );
    // … and inside a folder where nothing changed, the table has the say.
    assert_eq!(
        paths(&engine, "README.MD"),
        [below(&env.root, "Projects/README.MD")]
    );
}

// -- the drive the tests run on ------------------------------------------------

#[cfg(windows)]
mod this_computer {
    use super::*;
    use anything_core::ntfs::windows::{place_of, read_volume, SystemVolumes};

    /// Whether file tables can be read here. Where that is known to be so,
    /// not being able to is a failure.
    fn tables_can_be_read(folder: &Path) -> bool {
        let required =
            std::env::var_os("ANYTHING_REQUIRE_FILE_TABLE").is_some_and(|value| !value.is_empty());
        let Some(place) = place_of(folder.to_str().unwrap()) else {
            assert!(!required, "{} is not on an NTFS drive", folder.display());
            eprintln!("skipped: {} is not on an NTFS drive", folder.display());
            return false;
        };
        if required {
            // The test itself fails if the table cannot be read; a whole
            // drive is not read twice to find that out.
            return true;
        }
        match read_volume(place.drive, &AtomicBool::new(false)) {
            Ok(_) => true,
            Err(e) => {
                eprintln!("skipped: the file table cannot be read: {e}");
                false
            }
        }
    }

    /// A folder with a little of everything, every name with the same word
    /// in it.
    fn populate(root: &Path) {
        for folder in [
            "zebra one/zebra deep/zebra deeper",
            "zebra two",
            "zebra empty",
        ] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        let files: [(&str, Vec<u8>); 7] = [
            ("zebra plain.txt", b"a few words".to_vec()),
            ("zebra empty.txt", Vec::new()),
            // Too large for the record of the file.
            ("zebra large.bin", vec![7u8; 300_000]),
            (
                "zebra one/zebra caf\u{e9} \u{65e5}\u{672c}.txt",
                b"names".to_vec(),
            ),
            (
                "zebra one/zebra deep/zebra \u{1F389}.md",
                b"# party".to_vec(),
            ),
            (
                "zebra one/zebra deep/zebra deeper/zebra bottom.txt",
                b"deep".to_vec(),
            ),
            ("zebra two/.zebra dotfile", b"hidden by its name".to_vec()),
        ];
        for (path, data) in files {
            std::fs::write(root.join(path), data).unwrap();
        }
        for number in 0..200 {
            let data = vec![b'x'; number % 9];
            std::fs::write(
                root.join("zebra two")
                    .join(format!("zebra {number:03}.txt")),
                data,
            )
            .unwrap();
        }
        // A second name for a file, a hidden file, a junction, and
        // something that is gone again.
        std::fs::hard_link(
            root.join("zebra plain.txt"),
            root.join("zebra two").join("zebra second name.txt"),
        )
        .unwrap();
        std::fs::write(root.join("zebra hidden.txt"), "hidden").unwrap();
        let attrib = std::process::Command::new("attrib")
            .arg("+h")
            .arg(root.join("zebra hidden.txt"))
            .status();
        assert!(attrib.is_ok_and(|status| status.success()));
        let junction = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(root.join("zebra junction"))
            .arg(root.join("zebra one"))
            .output();
        assert!(junction.is_ok_and(|output| output.status.success()));
        std::fs::write(root.join("zebra gone.txt"), "gone").unwrap();
        std::fs::remove_file(root.join("zebra gone.txt")).unwrap();
    }

    /// Everything the index holds of the folder, folders without their
    /// dates: those the two ways of listing learn from different places,
    /// which Windows does not keep equally fresh.
    fn everything(engine: &Engine) -> Vec<(String, bool, u64, i64)> {
        found(engine, "zebra")
            .into_iter()
            .map(|entry| {
                let mtime = if entry.is_dir { 0 } else { entry.mtime };
                (entry.path(), entry.is_dir, entry.size, mtime)
            })
            .collect()
    }

    #[test]
    fn the_table_of_a_real_drive_lists_what_the_folders_hold() {
        let env = env();
        if !tables_can_be_read(&env.root) {
            return;
        }
        populate(&env.root);
        for hidden in [false, true] {
            let config = Config {
                index_hidden: hidden,
                ..config(&[&env.root], false)
            };
            // Through the folders.
            let engine = open(&env, FileTables::Off, false);
            engine.set_config(config.clone()).unwrap();
            assert!(engine.wait_idle(WAIT));
            let from_folders = everything(&engine);
            assert_eq!(engine.status().file_table, FileTableUse::Off);
            assert!(from_folders.len() > 200);
            engine.set_config(Config::default()).unwrap();
            assert!(engine.wait_idle(WAIT));
            assert!(everything(&engine).is_empty());

            // From the table of the drive.
            engine.shutdown();
            drop(engine);
            let tables = FileTables::System { helper: None };
            let engine = open(&env, tables, false);
            engine
                .set_config(Config {
                    ntfs_fast_scan: true,
                    ..config
                })
                .unwrap();
            assert!(engine.wait_idle(WAIT));
            assert_eq!(engine.status().file_table, FileTableUse::Used);
            let from_table = everything(&engine);
            assert_eq!(from_table, from_folders, "hidden: {hidden}");

            let names: Vec<&str> = from_table
                .iter()
                .map(|(path, ..)| path.rsplit('\\').next().unwrap())
                .collect();
            assert!(names.contains(&"zebra second name.txt"));
            assert!(names.contains(&"zebra bottom.txt"));
            assert!(!names.contains(&"zebra gone.txt"));
            // The junction is not followed: what is behind it is listed
            // once, where it is.
            assert_eq!(
                names
                    .iter()
                    .filter(|name| **name == "zebra bottom.txt")
                    .count(),
                1
            );
            assert_eq!(names.contains(&"zebra hidden.txt"), hidden);
            assert_eq!(names.contains(&".zebra dotfile"), hidden);
            engine.set_config(Config::default()).unwrap();
            assert!(engine.wait_idle(WAIT));
            engine.shutdown();
        }
    }

    #[test]
    fn a_file_made_a_moment_ago_is_in_the_table() {
        // What Windows has not written to the disk yet is asked to be
        // written before the table is read.
        let env = env();
        if !tables_can_be_read(&env.root) {
            return;
        }
        let volumes = SystemVolumes { helper: None };
        for round in 0..2 {
            let name = format!("zebra just now {round}.txt");
            std::fs::write(env.root.join(&name), "fresh").unwrap();
            let place = volumes.place_of(env.root.to_str().unwrap()).unwrap();
            let snapshot = volumes
                .read(place.drive, false, &AtomicBool::new(false))
                .unwrap();
            let folder = snapshot
                .find_dir(place.below.iter().map(String::as_str))
                .expect("the folder of the test");
            let entry = snapshot.children(folder).find(|entry| entry.name == name);
            assert_eq!(entry.map(|entry| entry.size), Some(5), "{name}");
        }
    }

    #[test]
    fn folders_that_are_somewhere_else_are_found_where_they_are() {
        let env = env();
        if !tables_can_be_read(&env.root) {
            return;
        }
        populate(&env.root);
        // Through a junction, the folder is where the junction leads.
        let direct = place_of(env.root.join("zebra one").to_str().unwrap()).unwrap();
        let through = place_of(env.root.join("zebra junction").to_str().unwrap()).unwrap();
        assert_eq!(through, direct);
        // A scan of the junction itself as a folder to index lists what
        // is behind it, under the name it was asked by.
        let junction = env.root.join("zebra junction");
        let engine = open(&env, FileTables::System { helper: None }, false);
        engine.set_config(config(&[&junction], true)).unwrap();
        assert!(engine.wait_idle(WAIT));
        assert_eq!(engine.status().file_table, FileTableUse::Used);
        assert_eq!(
            paths(&engine, "zebra bottom"),
            [below(&junction, "zebra deep/zebra deeper/zebra bottom.txt")]
        );
    }
}
