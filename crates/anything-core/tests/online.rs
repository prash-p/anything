//! End-to-end tests of the engine's third lane: files that cloud storage
//! keeps online are found by name without being fetched, and, where the
//! configuration asks for it, fetched one at a time, read, and given back.
//!
//! The cloud is a stand-in: the files are ordinary files in a temporary
//! folder, and the stand-in says which of them are "kept online", notes
//! every fetch and every release, and can be told to misbehave. What the
//! system's own cloud files do is tested where they exist (see
//! `cloud.rs`).

use std::collections::HashSet;
use std::fs::{File, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use anything_core::cloud::{CloudFiles, Released};
use anything_core::config::DataPaths;
use anything_core::engine::{Engine, EngineOptions, FileTables, OnlineFiles, Recognition};
use anything_core::query::SearchOptions;
use anything_core::search::SearchRequest;
use anything_core::table::{ContentState, EntryInfo};
use parking_lot::Mutex;

const WAIT: Option<Duration> = Some(Duration::from_secs(600));
const DAY: Duration = Duration::from_secs(86_400);

/// A cloud that is none. Files are told apart by their names.
#[derive(Debug, Default)]
struct Cloud {
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    /// Files whose contents are "kept online".
    online: HashSet<String>,
    /// Files the person wants on the computer whatever happens.
    pinned: HashSet<String>,
    /// "fetch <name>" and "release <name>", as they happened.
    log: Vec<String>,
    /// Files that are on the computer because they were fetched.
    here: HashSet<String>,
    /// The most there ever were of those.
    most_here: usize,
    /// The provider takes nothing back.
    refuses: bool,
    /// There is no connection: nothing can be fetched.
    unreachable: bool,
    /// How much room the disk has.
    free: Option<u64>,
    /// A file that somebody writes to in the moment it is fetched.
    written_to: Option<String>,
    /// A folder that is a cloud drive, mounted: all in it is kept online,
    /// and listing it is a question to a server.
    drive: Option<PathBuf>,
    /// The server does not answer for now.
    drive_is_slow: bool,
}

fn name_of(path: &Path) -> String {
    path.file_name().unwrap().to_str().unwrap().to_string()
}

impl Cloud {
    fn keep_online(&self, path: &Path) {
        self.state.lock().online.insert(name_of(path));
    }

    fn bring_here(&self, path: &Path) {
        self.state.lock().online.remove(&name_of(path));
    }

    fn pin(&self, path: &Path) {
        self.state.lock().pinned.insert(name_of(path));
    }

    fn is_online(&self, path: &Path) -> bool {
        self.state.lock().online.contains(&name_of(path))
    }

    fn log(&self) -> Vec<String> {
        self.state.lock().log.clone()
    }

    /// The names of the files that were fetched, in that order.
    fn fetched(&self) -> Vec<String> {
        self.log()
            .iter()
            .filter_map(|line| line.strip_prefix("fetch "))
            .map(str::to_string)
            .collect()
    }

    fn set(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state.lock());
    }
}

impl CloudFiles for Cloud {
    fn is_online(&self, path: &Path, _: &Metadata) -> bool {
        if self.is_far(path) {
            // The answer about a file of the drive comes when the server
            // gives it.
            while self.state.lock().drive_is_slow {
                std::thread::sleep(Duration::from_millis(5));
            }
            return true;
        }
        Cloud::is_online(self, path)
    }

    fn is_far(&self, dir: &Path) -> bool {
        let state = self.state.lock();
        state
            .drive
            .as_ref()
            .is_some_and(|drive| dir.starts_with(drive))
    }

    fn open(&self, path: &Path) -> io::Result<File> {
        let name = name_of(path);
        let mut state = self.state.lock();
        if state.unreachable {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the cloud cannot be reached",
            ));
        }
        state.log.push(format!("fetch {name}"));
        if state.written_to.as_deref() == Some(name.as_str()) {
            state.written_to = None;
            let mut text = std::fs::read_to_string(path)?;
            text.push_str(" and a quokka");
            std::fs::write(path, text)?;
        }
        // Reading it brings it to the computer.
        if state.online.remove(&name) {
            state.here.insert(name);
            state.most_here = state.most_here.max(state.here.len());
        }
        File::open(path)
    }

    fn release(&self, path: &Path) -> io::Result<Released> {
        let name = name_of(path);
        let mut state = self.state.lock();
        if state.refuses {
            return Err(io::Error::other("the provider takes nothing back"));
        }
        if state.pinned.contains(&name) {
            return Ok(Released::Wanted("it is pinned"));
        }
        state.log.push(format!("release {name}"));
        state.here.remove(&name);
        state.online.insert(name);
        Ok(Released::Yes)
    }

    fn free_space(&self, _: &Path) -> Option<u64> {
        Some(self.state.lock().free.unwrap_or(u64::MAX))
    }
}

struct Env {
    _tmp: tempfile::TempDir,
    #[cfg_attr(not(unix), allow(dead_code))]
    base: PathBuf,
    home: PathBuf,
    docs: PathBuf,
    cloud: Arc<Cloud>,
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
        cloud: Arc::new(Cloud::default()),
    }
}

impl Env {
    fn open(&self) -> Engine {
        self.open_with(Recognition::Off)
    }

    fn open_with(&self, recognition: Recognition) -> Engine {
        let started = Instant::now();
        loop {
            let engine = Engine::open(EngineOptions {
                paths: DataPaths::in_dir(&self.home),
                read_only: false,
                worker_exe: None,
                live: false,
                recognition: recognition.clone(),
                file_tables: FileTables::Off,
                online_files: OnlineFiles::With(self.cloud.clone()),
            })
            .unwrap();
            // The lock of an engine that was closed a moment ago can be
            // held for an instant longer: by a process that another test
            // is starting just now, which has everything that was open
            // when it was made until it becomes the program it is to be.
            if !engine.is_read_only() {
                return engine;
            }
            assert!(
                started.elapsed() < Duration::from_secs(30),
                "the index stays locked"
            );
            drop(engine);
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn root(&self) -> String {
        self.docs.to_str().unwrap().to_string()
    }

    /// A file with this text that was last written `days` days ago, on
    /// the computer.
    fn here(&self, name: &str, text: &str, days: u32) -> PathBuf {
        let path = self.docs.join(name);
        std::fs::write(&path, text).unwrap();
        age(&path, days);
        path
    }

    /// The same, kept online.
    fn online(&self, name: &str, text: &str, days: u32) -> PathBuf {
        let path = self.here(name, text, days);
        self.cloud.keep_online(&path);
        path
    }

    /// A fixture, kept online.
    fn online_fixture(&self, fixture: &str, days: u32) -> PathBuf {
        let from = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(fixture);
        let path = self.docs.join(Path::new(fixture).file_name().unwrap());
        std::fs::copy(from, &path).unwrap();
        age(&path, days);
        self.cloud.keep_online(&path);
        path
    }

    /// The copies the engine has of fetched files at the moment.
    fn copies(&self) -> Vec<String> {
        let dir = DataPaths::in_dir(&self.home).fetch_dir();
        std::fs::read_dir(dir)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// Make `path` look as if it was last written `days` days ago, which also
/// spares the test the wait for files that may still be written.
fn age(path: &Path, days: u32) {
    let file = File::options().write(true).open(path).unwrap();
    file.set_modified(SystemTime::now() - DAY * days).unwrap();
}

/// Have online files read.
fn read_online(engine: &Engine) {
    let mut config = engine.config();
    config.cloud_read = true;
    engine.set_config(config).unwrap();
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

fn entry(engine: &Engine, name: &str) -> EntryInfo {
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
}

fn state_of(engine: &Engine, name: &str) -> ContentState {
    entry(engine, name).content
}

/// Wait for something that the engine gets to in its own time.
fn eventually(what: &str, mut is_so: impl FnMut() -> bool) {
    let started = Instant::now();
    while !is_so() {
        assert!(
            started.elapsed() < Duration::from_secs(120),
            "never happened: {what}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn names_are_found_and_nothing_is_fetched_unless_asked() {
    let env = env();
    env.here("minutes.txt", "the aardvark agreed", 2);
    let away = env.online("budget.txt", "the wombat objected", 1);
    let engine = env.open();
    engine.add_root(&env.root()).unwrap();
    assert!(engine.wait_idle(WAIT));

    // By name, with its size and date, like any other file.
    let info = entry(&engine, "budget.txt");
    assert!(info.online);
    assert_eq!(info.size, "the wombat objected".len() as u64);
    assert!(!entry(&engine, "minutes.txt").online);
    // By contents, only what is on the computer.
    assert_eq!(found(&engine, "aardvark"), ["minutes.txt"]);
    assert!(found(&engine, "wombat").is_empty());
    assert_eq!(state_of(&engine, "budget.txt"), ContentState::Pending);

    // Nobody touched it, and nobody waits for it.
    assert!(env.cloud.log().is_empty());
    assert!(env.cloud.is_online(&away));
    let status = engine.status();
    assert!(!status.busy);
    assert_eq!(status.content_pending, 0);
    assert_eq!(status.content_indexed, 1);
    assert!(!status.online.enabled);
    assert_eq!(status.online.files, 1);
    assert_eq!(status.online.unread, 1);
    assert!(!status.online.reading);
    assert_eq!(status.online.files_read, 0);
    assert_eq!(status.online.problem, None);

    // Not on a second look either.
    engine.rescan();
    assert!(engine.wait_idle(WAIT));
    assert!(env.cloud.log().is_empty());
}

/// A cloud drive that is mounted in the middle of the folders, and slow
/// to answer, as they are: a folder is a question to a server there.
#[test]
fn a_slow_cloud_drive_keeps_nothing_of_the_disk_waiting() {
    let env = env();
    // Folders on both sides of the drive, in whatever order they come.
    for n in 0..30 {
        let dir = env.docs.join(format!("{}-{n}", ["aaa", "zzz"][n % 2]));
        std::fs::create_dir_all(dir.join("deeper")).unwrap();
        for (file, text) in [("note.txt", "quokka"), ("deeper/more.txt", "numbat")] {
            let path = dir.join(file);
            std::fs::write(&path, format!("the {text} of folder {n}")).unwrap();
            age(&path, 2);
        }
    }
    let drive = env.docs.join("Drive");
    for (dir, file) in [
        ("", "budget1.txt"),
        ("2023", "budget2.txt"),
        ("2024/reports", "budget3.txt"),
    ] {
        let dir = drive.join(dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(file);
        std::fs::write(&path, "the wombat objected").unwrap();
        age(&path, 2);
    }
    env.cloud.set(|state| {
        state.drive = Some(drive.clone());
        state.drive_is_slow = true;
    });
    let engine = env.open();
    // However this test ends, the drive answers in the end.
    struct Answers(Arc<Cloud>);
    impl Drop for Answers {
        fn drop(&mut self) {
            self.0.set(|state| state.drive_is_slow = false);
        }
    }
    let answers = Answers(env.cloud.clone());
    engine.add_root(&env.root()).unwrap();

    // All that is on the disk is listed, read, and found, while the
    // drive has not said a thing.
    eventually("what is on the disk is found by its contents", || {
        found(&engine, "quokka").len() == 30 && found(&engine, "numbat").len() == 30
    });
    let status = engine.status();
    assert!(status.busy);
    assert!(status.scanning.is_some(), "{status:?}");
    assert_eq!(status.content_indexed, 60);
    assert_eq!(status.online.files, 0);
    assert!(found(&engine, "budget").is_empty());
    // And the index says how large it is by now, not how large it was
    // when it was begun.
    assert!(status.index_bytes > 1_000, "{}", status.index_bytes);

    // The drive answers: its files are found by name, kept online.
    drop(answers);
    assert!(engine.wait_idle(WAIT));
    assert_eq!(found(&engine, "budget").len(), 3);
    assert!(entry(&engine, "budget3.txt").online);
    assert!(found(&engine, "wombat").is_empty());
    let status = engine.status();
    assert_eq!(status.online.files, 3);
    assert_eq!(status.content_indexed, 60);
    assert!(env.cloud.log().is_empty());
}

#[test]
fn online_files_are_read_one_at_a_time_and_given_back() {
    let env = env();
    env.here("minutes.txt", "the aardvark agreed", 9);
    let files = [
        env.online("oldest.txt", "the wombat objected", 5),
        env.online("newest.md", "the numbat abstained", 1),
        env.online_fixture("sample.docx", 3),
        env.online_fixture("sample.pdf", 4),
        // Nothing in it that anybody could read.
        env.online_fixture("binary.txt", 2),
    ];
    let engine = env.open();
    engine.add_root(&env.root()).unwrap();
    read_online(&engine);
    assert!(engine.wait_idle(WAIT));

    assert_eq!(found(&engine, "wombat"), ["oldest.txt"]);
    assert_eq!(found(&engine, "numbat"), ["newest.md"]);
    for name in ["oldest.txt", "newest.md", "sample.docx", "sample.pdf"] {
        assert_eq!(state_of(&engine, name), ContentState::Indexed, "{name}");
        assert!(entry(&engine, name).online, "{name}");
    }
    assert_eq!(state_of(&engine, "binary.txt"), ContentState::Failed);

    // Newest first; each fetched once and given back before the next.
    assert_eq!(
        env.cloud.log(),
        [
            "fetch newest.md",
            "release newest.md",
            "fetch binary.txt",
            "release binary.txt",
            "fetch sample.docx",
            "release sample.docx",
            "fetch sample.pdf",
            "release sample.pdf",
            "fetch oldest.txt",
            "release oldest.txt",
        ]
    );
    assert_eq!(env.cloud.state.lock().most_here, 1);
    for file in &files {
        assert!(env.cloud.is_online(file), "{}", file.display());
    }
    // Nothing of them is left behind.
    assert!(env.copies().is_empty(), "{:?}", env.copies());

    let status = engine.status();
    assert!(!status.busy);
    assert!(status.online.enabled);
    assert_eq!(status.online.files, 5);
    assert_eq!(status.online.unread, 0);
    assert_eq!(status.online.scans, 0);
    assert_eq!(status.online.too_large, 0);
    assert!(!status.online.reading);
    assert_eq!(status.online.current, None);
    assert_eq!(status.online.files_read, 5);
    let bytes: u64 = files
        .iter()
        .map(|file| std::fs::metadata(file).unwrap().len())
        .sum();
    assert_eq!(status.online.bytes_read, bytes);
    assert_eq!(status.online.problem, None);
    assert_eq!(status.content_pending, 0);
    assert_eq!(status.content_indexed, 5);
    assert_eq!(status.content_failed, 1);
    assert!(
        status.recent_errors.is_empty(),
        "{:?}",
        status.recent_errors
    );
}

#[test]
fn what_was_read_is_not_fetched_again_until_it_changes() {
    let env = env();
    let report = env.online("report.txt", "the wombat objected", 3);
    env.online("letter.txt", "the numbat abstained", 2);
    {
        let engine = env.open();
        engine.add_root(&env.root()).unwrap();
        read_online(&engine);
        assert!(engine.wait_idle(WAIT));
        assert_eq!(env.cloud.fetched(), ["letter.txt", "report.txt"]);
    }
    // Another run, another look: everything is known.
    let engine = env.open();
    assert!(engine.wait_idle(WAIT));
    engine.rescan();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(env.cloud.fetched().len(), 2);
    assert_eq!(engine.status().online.files_read, 0);
    assert_eq!(found(&engine, "wombat"), ["report.txt"]);
    assert_eq!(found(&engine, "numbat"), ["letter.txt"]);

    // Somebody changed it elsewhere, and the placeholder says so.
    std::fs::write(&report, "the wombat gave in to the echidna").unwrap();
    age(&report, 1);
    engine.rescan();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(
        env.cloud.fetched(),
        ["letter.txt", "report.txt", "report.txt"]
    );
    assert_eq!(found(&engine, "echidna"), ["report.txt"]);
    assert!(found(&engine, "objected").is_empty());
    assert!(env.cloud.is_online(&report));

    // Gone from the cloud: gone from the index.
    std::fs::remove_file(&report).unwrap();
    engine.rescan();
    assert!(engine.wait_idle(WAIT));
    assert!(found(&engine, "echidna").is_empty());
    assert_eq!(engine.status().online.files, 1);
}

#[test]
fn what_was_read_stays_when_the_space_is_given_back() {
    let env = env();
    let report = env.here("report.txt", "the wombat objected", 3);
    let engine = env.open();
    engine.add_root(&env.root()).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(found(&engine, "wombat"), ["report.txt"]);

    // "Free up space": the same file, with its contents elsewhere.
    env.cloud.keep_online(&report);
    engine.rescan();
    assert!(engine.wait_idle(WAIT));
    assert!(entry(&engine, "report.txt").online);
    assert_eq!(state_of(&engine, "report.txt"), ContentState::Indexed);
    assert_eq!(found(&engine, "wombat"), ["report.txt"]);
    let status = engine.status();
    assert_eq!(status.online.files, 1);
    assert_eq!(status.online.unread, 0);
    assert_eq!(status.content_indexed, 1);

    // Nor is it fetched to find that out, when files are fetched.
    read_online(&engine);
    assert!(engine.wait_idle(WAIT));
    engine.rescan();
    assert!(engine.wait_idle(WAIT));
    assert!(env.cloud.log().is_empty());
    assert_eq!(found(&engine, "wombat"), ["report.txt"]);
}

#[test]
fn a_file_that_came_to_the_computer_is_read_like_any_other() {
    let env = env();
    let report = env.online("report.txt", "the wombat objected", 3);
    let letter = env.online("letter.txt", "the numbat abstained", 2);
    let engine = env.open();
    engine.add_root(&env.root()).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert!(found(&engine, "wombat").is_empty());

    // Its owner opened it, and a look at the folder shows that.
    env.cloud.bring_here(&report);
    engine.rescan();
    assert!(engine.wait_idle(WAIT));
    assert!(!entry(&engine, "report.txt").online);
    assert_eq!(found(&engine, "wombat"), ["report.txt"]);
    assert_eq!(engine.status().online.files, 1);

    // The other one was opened without anybody looking at the folder
    // since: found out when it is to be fetched.
    env.cloud.bring_here(&letter);
    read_online(&engine);
    assert!(engine.wait_idle(WAIT));
    assert!(!entry(&engine, "letter.txt").online);
    assert_eq!(found(&engine, "numbat"), ["letter.txt"]);
    let status = engine.status();
    assert_eq!(status.online.files, 0);
    assert_eq!(status.online.files_read, 0);
    assert_eq!(status.content_indexed, 2);

    // Neither was fetched, or taken from its owner.
    assert!(env.cloud.log().is_empty());
    assert!(!env.cloud.is_online(&report) && !env.cloud.is_online(&letter));
}

#[test]
fn a_file_that_is_wanted_on_the_computer_stays_there() {
    let env = env();
    let pinned = env.online("pinned.txt", "the wombat objected", 1);
    let other = env.online("other.txt", "the numbat abstained", 2);
    // Pinned in the moment between being listed and being read.
    env.cloud.pin(&pinned);
    let engine = env.open();
    engine.add_root(&env.root()).unwrap();
    read_online(&engine);
    assert!(engine.wait_idle(WAIT));

    assert_eq!(found(&engine, "wombat"), ["pinned.txt"]);
    assert_eq!(found(&engine, "numbat"), ["other.txt"]);
    assert_eq!(
        env.cloud.log(),
        ["fetch pinned.txt", "fetch other.txt", "release other.txt"]
    );
    assert!(!env.cloud.is_online(&pinned));
    assert!(env.cloud.is_online(&other));
    // Nothing is wrong with that.
    let status = engine.status();
    assert_eq!(status.online.problem, None);
    assert!(status.recent_errors.is_empty());

    // The next look at the folder finds it on the computer.
    engine.rescan();
    assert!(engine.wait_idle(WAIT));
    assert!(!entry(&engine, "pinned.txt").online);
    assert_eq!(state_of(&engine, "pinned.txt"), ContentState::Indexed);
    assert_eq!(env.cloud.fetched().len(), 2);
}

#[test]
fn a_provider_that_takes_nothing_back_is_left_alone() {
    let env = env();
    env.online("a.txt", "the wombat objected", 1);
    env.online("b.txt", "the numbat abstained", 2);
    env.online("c.txt", "the bilby left early", 3);
    env.cloud.set(|state| state.refuses = true);
    let engine = env.open();
    engine.add_root(&env.root()).unwrap();
    read_online(&engine);
    assert!(engine.wait_idle(WAIT));

    // One file is on the computer now, and that is where it ends.
    assert_eq!(env.cloud.log(), ["fetch a.txt"]);
    assert_eq!(found(&engine, "wombat"), ["a.txt"]);
    assert!(found(&engine, "numbat").is_empty());
    let status = engine.status();
    assert!(!status.busy);
    assert_eq!(status.online.unread, 2);
    let problem = status.online.problem.expect("a problem is reported");
    assert!(problem.contains("given back"), "{problem}");
    assert!(problem.contains(&env.root()), "{problem}");
    assert!(status
        .recent_errors
        .iter()
        .any(|(path, _)| path.ends_with("a.txt")));

    // Looking again without being told to changes nothing.
    assert!(engine.wait_idle(WAIT));
    assert_eq!(env.cloud.fetched().len(), 1);

    // "Rescan" means "try again".
    env.cloud.set(|state| state.refuses = false);
    engine.rescan();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(found(&engine, "numbat"), ["b.txt"]);
    assert_eq!(found(&engine, "bilby"), ["c.txt"]);
    let status = engine.status();
    assert_eq!(status.online.unread, 0);
    assert_eq!(status.online.problem, None);
}

#[test]
fn fetching_waits_while_the_cloud_cannot_be_reached() {
    let env = env();
    env.online("a.txt", "the wombat objected", 1);
    env.online("b.txt", "the numbat abstained", 2);
    env.cloud.set(|state| state.unreachable = true);
    let engine = env.open();
    engine.add_root(&env.root()).unwrap();
    read_online(&engine);
    assert!(engine.wait_idle(WAIT));

    // One file was tried, not all of them, and the engine is at rest.
    let status = engine.status();
    assert!(!status.busy);
    assert_eq!(status.online.unread, 2);
    assert!(!status.online.reading);
    let problem = status.online.problem.expect("a problem is reported");
    assert!(problem.contains("a.txt"), "{problem}");
    assert!(problem.contains("cannot be reached"), "{problem}");
    assert_eq!(status.recent_errors.len(), 1, "{:?}", status.recent_errors);
    // Not read is not "nothing to read".
    assert_eq!(state_of(&engine, "a.txt"), ContentState::Pending);
    assert!(env.cloud.log().is_empty());
    assert!(env.copies().is_empty(), "{:?}", env.copies());

    // Saving the settings means "try again".
    env.cloud.set(|state| state.unreachable = false);
    engine.set_config(engine.config()).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(found(&engine, "wombat"), ["a.txt"]);
    assert_eq!(found(&engine, "numbat"), ["b.txt"]);
    let status = engine.status();
    assert_eq!(status.online.unread, 0);
    assert_eq!(status.online.problem, None);
}

#[test]
fn nothing_is_fetched_onto_a_disk_that_is_nearly_full() {
    let env = env();
    env.online("a.txt", "the wombat objected", 1);
    env.cloud.set(|state| state.free = Some(200 << 20));
    let engine = env.open();
    engine.add_root(&env.root()).unwrap();
    read_online(&engine);
    assert!(engine.wait_idle(WAIT));

    assert!(env.cloud.log().is_empty());
    let status = engine.status();
    assert_eq!(status.online.unread, 1);
    let problem = status.online.problem.expect("a problem is reported");
    assert!(problem.contains("not enough room"), "{problem}");

    env.cloud.set(|state| state.free = None);
    engine.rescan();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(found(&engine, "wombat"), ["a.txt"]);
}

#[test]
fn large_files_stay_online() {
    let env = env();
    env.online("small.txt", "the wombat objected", 2);
    let mut text = "the numbat abstained\n".to_string();
    while text.len() < (1 << 20) + 1000 {
        text.push_str("and nobody else had anything to add to that\n");
    }
    env.online("large.txt", &text, 1);
    let engine = env.open();
    engine.add_root(&env.root()).unwrap();
    let mut config = engine.config();
    config.cloud_read = true;
    config.cloud_max_file_size_mb = 1;
    engine.set_config(config).unwrap();
    assert!(engine.wait_idle(WAIT));

    assert_eq!(env.cloud.fetched(), ["small.txt"]);
    assert_eq!(found(&engine, "wombat"), ["small.txt"]);
    assert!(found(&engine, "numbat").is_empty());
    // Still found by its name.
    assert!(entry(&engine, "large.txt").online);
    let status = engine.status();
    assert!(!status.busy);
    assert_eq!(status.online.unread, 1);
    assert_eq!(status.online.too_large, 1);
    assert_eq!(status.online.problem, None);

    // The limit is raised.
    let mut config = engine.config();
    config.cloud_max_file_size_mb = 2;
    engine.set_config(config).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(env.cloud.fetched(), ["small.txt", "large.txt"]);
    assert_eq!(found(&engine, "numbat"), ["large.txt"]);
    let status = engine.status();
    assert_eq!(status.online.unread, 0);
    assert_eq!(status.online.too_large, 0);
}

#[test]
fn a_file_that_is_written_while_it_is_fetched_is_left_to_its_writer() {
    let env = env();
    let report = env.online("report.txt", "the wombat objected", 1);
    env.cloud
        .set(|state| state.written_to = Some("report.txt".into()));
    let engine = env.open();
    engine.add_root(&env.root()).unwrap();
    read_online(&engine);

    // What was fetched is not the file that was listed, and is not what
    // gets into the index: the file is looked at again, and read as it
    // is then.
    eventually("the file is read as it is now", || {
        found(&engine, "quokka") == ["report.txt"]
    });
    assert!(engine.wait_idle(WAIT));
    assert_eq!(found(&engine, "wombat"), ["report.txt"]);
    // It is on the computer, where somebody is working on it, and not
    // ours to send away: what was written may not be in the cloud yet.
    assert_eq!(env.cloud.log(), ["fetch report.txt"]);
    assert!(!env.cloud.is_online(&report));
    assert!(!entry(&engine, "report.txt").online);
    assert!(env.copies().is_empty(), "{:?}", env.copies());
    let status = engine.status();
    assert_eq!(status.online.unread, 0);
    assert_eq!(status.online.problem, None);
    assert!(
        status.recent_errors.is_empty(),
        "{:?}",
        status.recent_errors
    );
}

#[test]
fn turning_it_off_leaves_what_was_read() {
    let env = env();
    env.online("a.txt", "the wombat objected", 1);
    let engine = env.open();
    engine.add_root(&env.root()).unwrap();
    read_online(&engine);
    assert!(engine.wait_idle(WAIT));
    assert_eq!(found(&engine, "wombat"), ["a.txt"]);

    let mut config = engine.config();
    config.cloud_read = false;
    engine.set_config(config).unwrap();
    env.online("b.txt", "the numbat abstained", 0);
    engine.rescan();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(found(&engine, "wombat"), ["a.txt"]);
    assert!(found(&engine, "numbat").is_empty());
    assert_eq!(env.cloud.fetched(), ["a.txt"]);
    let status = engine.status();
    assert!(!status.online.enabled);
    assert_eq!(status.online.unread, 1);
    assert_eq!(status.online.problem, None);
}

#[test]
fn nothing_is_fetched_without_a_content_index() {
    let env = env();
    env.online("a.txt", "the wombat objected", 1);
    let engine = env.open();
    let mut config = engine.config();
    config.index_contents = false;
    config.cloud_read = true;
    engine.set_config(config).unwrap();
    engine.add_root(&env.root()).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert!(env.cloud.log().is_empty());
    assert!(entry(&engine, "a.txt").online);
    assert!(!engine.status().online.enabled);
}

/// With a stand-in for the Tesseract program as well: scans and pictures
/// that are kept online.
#[cfg(unix)]
mod scans {
    use super::*;
    use anything_core::ocr::Recognizer;

    /// "Reads" the word platypus on every page, and notes each call.
    struct Reader {
        recognizer: Recognizer,
        log: PathBuf,
    }

    impl Reader {
        fn calls(&self) -> usize {
            std::fs::read_to_string(&self.log)
                .unwrap_or_default()
                .lines()
                .count()
        }

        fn recognition(&self) -> Recognition {
            Recognition::With(self.recognizer.clone())
        }
    }

    fn reader(env: &Env) -> Reader {
        use std::os::unix::fs::PermissionsExt;
        let script = env.base.join("tesseract");
        let log = env.base.join("calls.log");
        let text = format!(
            r#"#!/bin/sh
case "$1" in
--version) echo "tesseract 5.9.9"; exit 0 ;;
--list-langs) echo "List of available languages (1):"; echo eng; exit 0 ;;
esac
bytes=$(wc -c)
echo "$bytes" >> "{log}"
printf 'level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n'
printf '5\t1\t1\t1\t1\t1\t10\t10\t80\t20\t96.0\tplatypus\n'
"#,
            log = log.display(),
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
        Reader { recognizer, log }
    }

    fn scans(env: &Env) -> [PathBuf; 3] {
        let picture = env.docs.join("whiteboard.bmp");
        image::GrayImage::from_pixel(400, 120, image::Luma([255]))
            .save(&picture)
            .unwrap();
        age(&picture, 1);
        env.cloud.keep_online(&picture);
        [
            env.online_fixture("ocr/scan.pdf", 3),
            env.online_fixture("ocr/mixed.pdf", 2),
            picture,
        ]
    }

    #[test]
    fn scans_that_are_kept_online_are_read_while_they_are_here() {
        let env = env();
        let reader = reader(&env);
        let files = scans(&env);
        let engine = env.open_with(reader.recognition());
        engine.add_root(&env.root()).unwrap();
        read_online(&engine);
        assert!(engine.wait_idle(WAIT));

        // Two scanned pages, the scanned page of the mixed document, and
        // the picture.
        assert_eq!(reader.calls(), 4);
        assert_eq!(
            found(&engine, "platypus"),
            ["mixed.pdf", "scan.pdf", "whiteboard.bmp"]
        );
        assert_eq!(found(&engine, "albatross"), ["mixed.pdf"]);
        // Each of them was fetched once, for its text and its pages.
        assert_eq!(
            env.cloud.fetched(),
            ["whiteboard.bmp", "mixed.pdf", "scan.pdf"]
        );
        for file in &files {
            assert!(env.cloud.is_online(file), "{}", file.display());
            let name = name_of(file);
            assert_eq!(state_of(&engine, &name), ContentState::Indexed, "{name}");
        }
        assert!(env.copies().is_empty(), "{:?}", env.copies());
        let status = engine.status();
        assert!(!status.busy);
        assert_eq!(status.online.unread, 0);
        assert_eq!(status.online.scans, 0);
        assert_eq!(status.ocr.waiting, 0);
        assert_eq!(status.ocr.pages_read, 4);
        assert_eq!(status.content_indexed, 3);
        assert!(
            status.recent_errors.is_empty(),
            "{:?}",
            status.recent_errors
        );
    }

    #[test]
    fn scans_wait_online_until_somebody_can_read_them() {
        let env = env();
        let files = scans(&env);
        {
            // Nobody on this computer reads pictures.
            let engine = env.open();
            engine.add_root(&env.root()).unwrap();
            read_online(&engine);
            assert!(engine.wait_idle(WAIT));
            // The documents were fetched for what they have as text; a
            // picture has none, and stays where it is.
            assert_eq!(env.cloud.fetched(), ["mixed.pdf", "scan.pdf"]);
            assert_eq!(found(&engine, "albatross"), ["mixed.pdf"]);
            assert_eq!(state_of(&engine, "mixed.pdf"), ContentState::Scanned);
            assert_eq!(state_of(&engine, "scan.pdf"), ContentState::Scanned);
            assert_eq!(state_of(&engine, "whiteboard.bmp"), ContentState::Pending);
            let status = engine.status();
            assert!(!status.busy);
            assert_eq!(status.online.unread, 0);
            assert_eq!(status.online.scans, 3);
            // Nothing that waits on the computer.
            assert_eq!(status.ocr.waiting, 0);
            assert_eq!(status.content_pending, 0);

            // And they are not fetched over and over for nothing.
            engine.rescan();
            assert!(engine.wait_idle(WAIT));
            assert_eq!(env.cloud.fetched().len(), 2);
        }
        // A recogniser was installed.
        let reader = reader(&env);
        let engine = env.open_with(reader.recognition());
        assert!(engine.wait_idle(WAIT));
        assert_eq!(reader.calls(), 4);
        assert_eq!(
            found(&engine, "platypus"),
            ["mixed.pdf", "scan.pdf", "whiteboard.bmp"]
        );
        assert_eq!(found(&engine, "albatross"), ["mixed.pdf"]);
        assert_eq!(
            env.cloud.fetched()[2..],
            ["whiteboard.bmp", "mixed.pdf", "scan.pdf"]
        );
        for file in &files {
            assert!(env.cloud.is_online(file), "{}", file.display());
        }
        let status = engine.status();
        assert_eq!(status.online.scans, 0);
        assert_eq!(status.content_indexed, 3);
    }

    #[test]
    fn what_was_read_of_a_scan_is_remembered_wherever_it_is_kept() {
        let env = env();
        let reader = reader(&env);
        let [scan, ..] = scans(&env);
        // On the computer when it is first read.
        env.cloud.bring_here(&scan);
        {
            let engine = env.open_with(reader.recognition());
            engine.add_root(&env.root()).unwrap();
            read_online(&engine);
            assert!(engine.wait_idle(WAIT));
            assert_eq!(reader.calls(), 4);
            assert_eq!(env.cloud.fetched(), ["whiteboard.bmp", "mixed.pdf"]);
        }
        // Written anew elsewhere with what it had before, and kept
        // online: fetched, but its pages are known.
        age(&scan, 0);
        env.cloud.keep_online(&scan);
        let engine = env.open_with(reader.recognition());
        engine.rescan();
        assert!(engine.wait_idle(WAIT));
        assert_eq!(
            env.cloud.fetched(),
            ["whiteboard.bmp", "mixed.pdf", "scan.pdf"]
        );
        assert_eq!(reader.calls(), 4);
        assert_eq!(
            found(&engine, "platypus"),
            ["mixed.pdf", "scan.pdf", "whiteboard.bmp"]
        );
        assert!(env.cloud.is_online(&scan));
    }
}
