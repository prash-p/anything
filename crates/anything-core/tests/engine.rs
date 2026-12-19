//! End-to-end tests of the engine: scanning, content indexing, incremental
//! updates, persistence and live watching.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anything_core::checked::Checked;
use anything_core::config::DataPaths;
use anything_core::engine::{Engine, EngineOptions, FileTables, Recognition, WatchStatus};
use anything_core::query::{SearchMode, SearchOptions};
use anything_core::search::{SearchRequest, SearchResults};
use anything_core::table::ContentState;
use anything_core::watch::FsWatcher;

const WAIT: Option<Duration> = Some(Duration::from_secs(60));

struct Env {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    docs: PathBuf,
}

fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let home = base.join("home");
    let docs = base.join("docs");
    std::fs::create_dir_all(&home).unwrap();
    for dir in [
        "projects/alpha",
        "projects/beta",
        "notes",
        ".secret",
        "node_modules/dep",
    ] {
        std::fs::create_dir_all(docs.join(dir)).unwrap();
    }
    for (file, text) in [
        ("readme.txt", "Welcome to the documentation folder."),
        (
            "projects/alpha/design.md",
            "# Design\nThe flux capacitor requires 1.21 gigawatts.",
        ),
        (
            "projects/alpha/main.rs",
            "fn main() { println!(\"capacitor online\"); }",
        ),
        (
            "projects/beta/report.html",
            "<html><body><h1>Quarterly</h1><p>Revenue rose.</p></body></html>",
        ),
        ("notes/todo.txt", "buy milk\ncall the plumber\n"),
        ("notes/image.png", "\u{89}PNG not really"),
        (".secret/hidden.txt", "classified capacitor"),
        ("node_modules/dep/index.js", "capacitor dependency"),
    ] {
        std::fs::write(docs.join(file), text).unwrap();
    }
    Env {
        _tmp: tmp,
        home,
        docs,
    }
}

fn options(env: &Env, live: bool) -> EngineOptions {
    EngineOptions {
        paths: DataPaths::in_dir(&env.home),
        read_only: false,
        worker_exe: None,
        live,
        check_now: false,
        // Reading scans has its own tests (tests/reading.rs).
        recognition: Recognition::Off,
        file_tables: FileTables::Off,
        online_files: anything_core::engine::OnlineFiles::System,
    }
}

fn open(env: &Env, live: bool) -> Engine {
    Engine::open(options(env, live)).unwrap()
}

fn run(engine: &Engine, text: &str, mode: SearchMode) -> SearchResults {
    let request = SearchRequest {
        text: text.into(),
        options: SearchOptions {
            mode,
            ..Default::default()
        },
        ..Default::default()
    };
    engine.search(&request, &AtomicBool::new(false)).unwrap()
}

fn names(engine: &Engine, text: &str, mode: SearchMode) -> Vec<String> {
    let results = run(engine, text, mode);
    // With live updates an entry can disappear between the search and the
    // lookup; such a hit is simply no longer there.
    let mut names: Vec<String> = results
        .hits
        .iter()
        .filter_map(|h| engine.entry(h.id))
        .map(|info| info.name)
        .collect();
    names.sort();
    names
}

fn all(engine: &Engine, text: &str) -> Vec<String> {
    names(engine, text, SearchMode::All)
}

fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn root_of(env: &Env) -> String {
    env.docs.to_str().unwrap().to_string()
}

#[test]
fn indexes_names_and_contents() {
    let env = env();
    let engine = open(&env, false);
    assert!(!engine.is_read_only());
    assert!(engine.wait_idle(WAIT));
    assert_eq!(engine.status().entries, 0);

    let root = engine.add_root(&root_of(&env)).unwrap();
    assert_eq!(root, root_of(&env));
    assert!(engine.wait_idle(WAIT));

    let status = engine.status();
    assert!(!status.busy);
    // 4 folders (projects, alpha, beta, notes) + 6 files; hidden and
    // excluded trees are skipped.
    assert_eq!(status.entries, 10);
    assert_eq!(status.content_pending, 0);
    assert_eq!(status.content_indexed, 5);
    // image.png is not content-indexed at all.
    assert_eq!(status.content_failed, 0);
    assert_eq!(status.watch, WatchStatus::Off);
    assert!(status.index_bytes > 0);

    assert_eq!(all(&engine, "capacitor"), ["design.md", "main.rs"]);
    assert_eq!(all(&engine, "design"), ["design.md"]);
    assert_eq!(all(&engine, "revenue"), ["report.html"]);
    assert_eq!(all(&engine, "plumber"), ["todo.txt"]);
    assert_eq!(all(&engine, "image"), ["image.png"]);
    assert_eq!(all(&engine, "classified"), Vec::<String>::new());
    assert_eq!(all(&engine, "dependency"), Vec::<String>::new());
    assert_eq!(names(&engine, "alpha", SearchMode::Names), ["alpha"]);
    assert_eq!(all(&engine, "alpha gigawatts"), ["design.md"]);
    assert_eq!(all(&engine, "ext:rs"), ["main.rs"]);

    // Snippets and previews come from the stored text.
    let results = run(&engine, "gigawatts", SearchMode::Contents);
    let id = results.hits[0].id;
    let snippet = engine.snippet(&results.plan, id, 200).unwrap();
    assert!(snippet.text.contains("1.21 gigawatts"));
    assert_eq!(snippet.highlights.len(), 1);
    let preview = engine.preview(&results.plan, id, 1 << 20, 100).unwrap();
    assert!(preview.text.starts_with("# Design"));
    assert!(!preview.truncated);

    let info = engine.entry(id).unwrap();
    assert_eq!(info.name, "design.md");
    assert_eq!(info.content, ContentState::Indexed);
    assert!(Path::new(&info.path()).exists());
    assert!(engine.entry(u64::MAX).is_none());
}

#[test]
fn a_folder_is_searched_alone() {
    let env = env();
    let engine = open(&env, false);
    engine.add_root(&root_of(&env)).unwrap();
    assert!(engine.wait_idle(WAIT));
    // The path of a folder as it is on this system, in quotes for the
    // spaces it may have.
    let folder = |rest: &str| format!("in:\"{}\"", env.docs.join(rest).display());
    let (alpha, projects) = (folder("projects/alpha"), folder("projects"));

    // "capacitor" is in the text of two files, both in projects/alpha.
    assert_eq!(all(&engine, "capacitor"), ["design.md", "main.rs"]);
    assert_eq!(
        all(&engine, &format!("capacitor {alpha}")),
        ["design.md", "main.rs"]
    );
    assert_eq!(
        all(&engine, &format!("capacitor {}", folder("projects/beta"))),
        Vec::<String>::new()
    );
    // What is in a folder: its files, and the folders in it with theirs.
    assert_eq!(
        all(&engine, &projects),
        ["alpha", "beta", "design.md", "main.rs", "report.html"]
    );
    assert_eq!(
        all(&engine, &format!("{projects} ext:rs;html")),
        ["main.rs", "report.html"]
    );
    assert_eq!(
        all(
            &engine,
            &format!("{projects};!{} file:", &alpha["in:".len()..])
        ),
        ["report.html"]
    );
    // Several folders, and all but one.
    assert_eq!(
        all(
            &engine,
            &format!("{alpha};{} file:", &folder("notes")["in:".len()..])
        ),
        ["design.md", "image.png", "main.rs", "todo.txt"]
    );
    assert_eq!(
        all(&engine, &format!("NOT {projects} file:")),
        ["image.png", "readme.txt", "todo.txt"]
    );
    // A folder by the end of its path, wherever it is.
    assert_eq!(all(&engine, "in:alpha/ ext:md"), ["design.md"]);
    assert_eq!(all(&engine, "in:projects/beta"), ["report.html"]);
    // And by its name alone: what is in the folders that are named so.
    assert_eq!(all(&engine, "folder:alph"), ["alpha"]);
    assert_eq!(all(&engine, "in:alph"), ["design.md", "main.rs"]);
    assert_eq!(
        all(&engine, "capacitor in:alpha;beta"),
        ["design.md", "main.rs"]
    );
    assert_eq!(
        all(&engine, "in:projects ext:rs;html"),
        ["main.rs", "report.html"]
    );
    assert_eq!(all(&engine, "in:projects;!alpha file:"), ["report.html"]);
    // Kinds of files next to it.
    assert_eq!(
        all(&engine, &format!("{} type:text;image", folder("notes"))),
        ["image.png", "todo.txt"]
    );
    assert_eq!(
        all(&engine, &format!("{} type:!image", folder("notes"))),
        ["todo.txt"]
    );
    // As a filter under which something is typed.
    let request = SearchRequest {
        text: "capacitor | milk".into(),
        filter: format!("{} ext:!rs", folder("")),
        ..Default::default()
    };
    let results = engine.search(&request, &AtomicBool::new(false)).unwrap();
    let mut found: Vec<String> = results
        .hits
        .iter()
        .filter_map(|hit| engine.entry(hit.id))
        .map(|info| info.name)
        .collect();
    found.sort();
    assert_eq!(found, ["design.md", "todo.txt"]);
}

#[test]
fn rescans_pick_up_changes() {
    let env = env();
    let engine = open(&env, false);
    engine.add_root(&root_of(&env)).unwrap();
    assert!(engine.wait_idle(WAIT));
    let before = engine.change_count();

    // Modify, create, delete, rename.
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(
        env.docs.join("notes/todo.txt"),
        "buy oat milk\ncall the electrician\n",
    )
    .unwrap();
    std::fs::write(
        env.docs.join("notes/new.txt"),
        "a brand new note about zebras",
    )
    .unwrap();
    std::fs::remove_file(env.docs.join("projects/alpha/main.rs")).unwrap();
    std::fs::rename(
        env.docs.join("projects/beta"),
        env.docs.join("projects/gamma"),
    )
    .unwrap();
    std::fs::create_dir_all(env.docs.join("deep/er/est")).unwrap();
    std::fs::write(env.docs.join("deep/er/est/bottom.txt"), "the abyss").unwrap();

    engine.rescan();
    assert!(engine.wait_idle(WAIT));
    assert!(engine.change_count() > before);

    assert_eq!(all(&engine, "plumber"), Vec::<String>::new());
    assert_eq!(all(&engine, "electrician"), ["todo.txt"]);
    assert_eq!(all(&engine, "zebras"), ["new.txt"]);
    assert_eq!(all(&engine, "capacitor"), ["design.md"]);
    assert_eq!(
        names(&engine, "beta", SearchMode::Names),
        Vec::<String>::new()
    );
    assert_eq!(names(&engine, "gamma", SearchMode::Names), ["gamma"]);
    assert_eq!(all(&engine, "revenue"), ["report.html"]);
    assert_eq!(all(&engine, "abyss"), ["bottom.txt"]);
    let status = engine.status();
    assert_eq!(status.content_pending, 0);
    assert_eq!(status.entries, 14);
}

#[test]
fn state_survives_restart_without_reindexing() {
    let env = env();
    {
        let engine = open(&env, false);
        engine.add_root(&root_of(&env)).unwrap();
        assert!(engine.wait_idle(WAIT));
        assert_eq!(all(&engine, "capacitor"), ["design.md", "main.rs"]);
        engine.shutdown();
    }
    // Change one file while the application is not running.
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(env.docs.join("readme.txt"), "Now mentions wombats.").unwrap();
    {
        let engine = open(&env, false);
        // Searchable immediately, before the start-up rescan completes.
        assert_eq!(all(&engine, "capacitor"), ["design.md", "main.rs"]);
        assert_eq!(engine.config().roots, [root_of(&env)]);
        assert!(engine.wait_idle(WAIT));
        assert_eq!(all(&engine, "wombats"), ["readme.txt"]);
        assert_eq!(all(&engine, "documentation"), Vec::<String>::new());
        let status = engine.status();
        assert_eq!(status.content_indexed, 5);
        assert_eq!(status.content_pending, 0);
    }
}

#[test]
fn removing_a_root_removes_its_entries() {
    let env = env();
    let engine = open(&env, false);
    engine.add_root(&root_of(&env)).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert!(!all(&engine, "").is_empty());

    engine.remove_root(&root_of(&env)).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(all(&engine, ""), Vec::<String>::new());
    assert_eq!(all(&engine, "capacitor"), Vec::<String>::new());
    let status = engine.status();
    assert_eq!(status.entries, 0);
    assert_eq!(status.content_indexed, 0);
    assert!(engine.config().roots.is_empty());
}

#[test]
fn configuration_changes_are_applied() {
    let env = env();
    let engine = open(&env, false);
    engine.add_root(&root_of(&env)).unwrap();
    assert!(engine.wait_idle(WAIT));

    // Index hidden files, stop excluding node_modules, exclude notes.
    let mut config = engine.config();
    config.index_hidden = true;
    config.exclude = vec!["notes".into()];
    engine.set_config(config).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(all(&engine, "classified"), ["hidden.txt"]);
    assert_eq!(all(&engine, "dependency"), ["index.js"]);
    assert_eq!(all(&engine, "plumber"), Vec::<String>::new());
    assert_eq!(
        names(&engine, "todo", SearchMode::Names),
        Vec::<String>::new()
    );

    // Names only.
    let mut config = engine.config();
    config.index_contents = false;
    engine.set_config(config).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(all(&engine, "capacitor"), Vec::<String>::new());
    assert_eq!(all(&engine, "design"), ["design.md"]);
    assert_eq!(engine.status().content_indexed, 0);

    // And back.
    let mut config = engine.config();
    config.index_contents = true;
    engine.set_config(config).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(
        all(&engine, "capacitor"),
        ["design.md", "hidden.txt", "index.js", "main.rs"]
    );
}

#[test]
fn a_folder_is_left_out_and_taken_back() {
    let env = env();
    let engine = open(&env, false);
    engine.add_root(&root_of(&env)).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(all(&engine, "capacitor"), ["design.md", "main.rs"]);

    // One folder goes, with everything in it; the one next to it stays.
    let alpha = env.docs.join("projects").join("alpha");
    let alpha = alpha.to_str().unwrap();
    assert_eq!(engine.exclude_folder(alpha).unwrap(), alpha);
    assert!(engine.wait_idle(WAIT));
    assert_eq!(all(&engine, "capacitor"), Vec::<String>::new());
    assert_eq!(
        names(&engine, "alpha", SearchMode::Names),
        Vec::<String>::new()
    );
    assert_eq!(
        names(&engine, "design", SearchMode::Names),
        Vec::<String>::new()
    );
    assert_eq!(all(&engine, "revenue"), ["report.html"]);
    assert_eq!(engine.config().excluded_folders, [alpha]);
    // Asked for twice, it is on the list once.
    engine
        .exclude_folder(&format!("{alpha}{}", std::path::MAIN_SEPARATOR))
        .unwrap();
    assert_eq!(engine.config().excluded_folders, [alpha]);

    // What arrives in it later is not indexed either, …
    std::fs::write(
        Path::new(alpha).join("later.txt"),
        "another capacitor arrives",
    )
    .unwrap();
    engine.paths_changed(vec![Path::new(alpha).join("later.txt")]);
    engine.rescan();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(all(&engine, "capacitor"), Vec::<String>::new());
    // … nor when the program starts again.
    drop(engine);
    let engine = open(&env, false);
    assert!(engine.wait_idle(WAIT));
    assert_eq!(all(&engine, "capacitor"), Vec::<String>::new());
    assert_eq!(all(&engine, "revenue"), ["report.html"]);

    // An indexed folder is indexed: neither it nor a folder that holds it
    // can be left out.
    let itself = engine.exclude_folder(&root_of(&env)).unwrap_err();
    assert!(
        itself.to_string().contains("is an indexed folder"),
        "{itself}"
    );
    let above = env.docs.parent().unwrap().to_str().unwrap();
    let above = engine.exclude_folder(above).unwrap_err();
    assert!(
        above.to_string().contains("holds the indexed folder"),
        "{above}"
    );
    assert_eq!(engine.config().excluded_folders, [alpha]);

    // Taken off the list, the folder is indexed again.
    assert!(engine.include_folder(alpha).unwrap());
    assert!(engine.wait_idle(WAIT));
    assert_eq!(
        all(&engine, "capacitor"),
        ["design.md", "later.txt", "main.rs"]
    );
    assert!(engine.config().excluded_folders.is_empty());
    assert!(!engine.include_folder(alpha).unwrap());
}

#[test]
fn a_folder_that_is_left_out_is_not_followed() {
    let env = env();
    let engine = open(&env, true);
    engine.add_root(&root_of(&env)).unwrap();
    let notes = env.docs.join("notes");
    engine.exclude_folder(notes.to_str().unwrap()).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(all(&engine, "plumber"), Vec::<String>::new());

    // A file in the folder, and one next to the folder that says when the
    // first would have been seen.
    std::fs::write(notes.join("live.txt"), "streaming penguins").unwrap();
    std::fs::create_dir(notes.join("deeper")).unwrap();
    std::fs::write(notes.join("deeper").join("more.txt"), "diving penguins").unwrap();
    std::fs::write(env.docs.join("beside.txt"), "waddling penguins").unwrap();
    wait_for("the file next to the folder", || {
        all(&engine, "penguins") == ["beside.txt"]
    });
    assert!(engine.wait_idle(WAIT));
    assert_eq!(all(&engine, "penguins"), ["beside.txt"]);

    // A folder gone from the disk can still be taken off the list.
    std::fs::remove_dir_all(&notes).unwrap();
    assert!(engine.include_folder(notes.to_str().unwrap()).unwrap());
    assert!(engine.config().excluded_folders.is_empty());
}

#[test]
fn live_updates_follow_the_file_system() {
    let env = env();
    let engine = open(&env, true);
    engine.add_root(&root_of(&env)).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert_ne!(engine.status().watch, WatchStatus::Off);

    // New file.
    std::fs::write(env.docs.join("notes/live.txt"), "streaming penguins").unwrap();
    wait_for("new file by content", || {
        all(&engine, "penguins") == ["live.txt"]
    });

    // Modified file.
    std::fs::write(env.docs.join("notes/live.txt"), "streaming flamingos").unwrap();
    wait_for("modified content", || {
        all(&engine, "flamingos") == ["live.txt"]
    });
    assert_eq!(all(&engine, "penguins"), Vec::<String>::new());

    // Renamed file.
    std::fs::rename(
        env.docs.join("notes/live.txt"),
        env.docs.join("notes/moved.txt"),
    )
    .unwrap();
    wait_for("renamed file", || {
        all(&engine, "flamingos") == ["moved.txt"]
    });

    // New directory tree with files created right after it.
    std::fs::create_dir_all(env.docs.join("fresh/inner")).unwrap();
    std::fs::write(env.docs.join("fresh/inner/owl.txt"), "nocturnal owls").unwrap();
    wait_for("file in new directory", || {
        all(&engine, "owls") == ["owl.txt"]
    });

    // And changes inside that new tree are followed as well.
    std::fs::write(env.docs.join("fresh/inner/bat.txt"), "nocturnal bats").unwrap();
    wait_for("file in watched new directory", || {
        all(&engine, "bats") == ["bat.txt"]
    });

    // Deleted directory.
    std::fs::remove_dir_all(env.docs.join("fresh")).unwrap();
    wait_for("deleted directory", || {
        all(&engine, "nocturnal").is_empty()
            && names(&engine, "fresh", SearchMode::Names).is_empty()
    });

    // Deleted file.
    std::fs::remove_file(env.docs.join("notes/moved.txt")).unwrap();
    wait_for("deleted file", || all(&engine, "flamingos").is_empty());
}

#[test]
fn idle_is_not_reported_while_commands_are_queued() {
    // Two commands sent back to back: `wait_idle` must not return in
    // between, when the first is done and the second not yet looked at.
    for round in 0..20 {
        let env = env();
        let engine = open(&env, false);
        if round % 2 == 0 {
            assert!(engine.wait_idle(WAIT));
        }
        let mut config = engine.config();
        config.index_contents = false;
        engine.set_config(config).unwrap();
        // A different gap each time, to meet the engine at different points.
        std::thread::sleep(Duration::from_micros(round * 150));
        engine.add_root(&root_of(&env)).unwrap();
        assert!(engine.wait_idle(WAIT));
        assert_eq!(engine.status().entries, 10, "round {round}");
        engine.rescan();
        engine.rescan();
        assert!(engine.wait_idle(WAIT));
        assert_eq!(engine.status().entries, 10, "round {round}");
    }
}

#[test]
fn second_instance_opens_read_only() {
    let env = env();
    let first = open(&env, false);
    first.add_root(&root_of(&env)).unwrap();
    assert!(first.wait_idle(WAIT));

    let second = open(&env, false);
    assert!(second.is_read_only());
    assert!(second.status().read_only);
    assert!(second.wait_idle(Some(Duration::from_secs(1))));
    assert_eq!(all(&second, "capacitor"), ["design.md", "main.rs"]);
    assert!(second.add_root(&root_of(&env)).is_err());

    // It can pick up later changes made by the owner.
    std::fs::write(env.docs.join("late.txt"), "tardy tortoise").unwrap();
    first.rescan();
    assert!(first.wait_idle(WAIT));
    second.reload().unwrap();
    assert_eq!(all(&second, "tortoise"), ["late.txt"]);
}

#[test]
fn lost_file_table_rebuilds_everything() {
    let env = env();
    {
        let engine = open(&env, false);
        engine.add_root(&root_of(&env)).unwrap();
        assert!(engine.wait_idle(WAIT));
    }
    std::fs::remove_file(DataPaths::in_dir(&env.home).table_file()).unwrap();
    {
        let engine = open(&env, false);
        assert!(engine.wait_idle(WAIT));
        assert_eq!(all(&engine, "capacitor"), ["design.md", "main.rs"]);
        let status = engine.status();
        assert_eq!(status.entries, 10);
        assert_eq!(status.content_indexed, 5);
    }
}

#[test]
fn lost_content_index_is_rebuilt() {
    let env = env();
    {
        let engine = open(&env, false);
        engine.add_root(&root_of(&env)).unwrap();
        assert!(engine.wait_idle(WAIT));
    }
    std::fs::remove_dir_all(DataPaths::in_dir(&env.home).content_dir()).unwrap();
    {
        let engine = open(&env, false);
        // Names are available at once; contents after re-indexing.
        assert_eq!(names(&engine, "design", SearchMode::Names), ["design.md"]);
        assert!(engine.wait_idle(WAIT));
        assert_eq!(all(&engine, "capacitor"), ["design.md", "main.rs"]);
    }
}

#[test]
fn missing_root_keeps_its_index() {
    let env = env();
    {
        let engine = open(&env, false);
        engine.add_root(&root_of(&env)).unwrap();
        assert!(engine.wait_idle(WAIT));
    }
    // The drive is "unplugged" while the application is closed.
    let parked = env.docs.with_file_name("docs-unplugged");
    std::fs::rename(&env.docs, &parked).unwrap();
    {
        let engine = open(&env, false);
        assert!(engine.wait_idle(WAIT));
        assert_eq!(engine.status().missing_roots, [root_of(&env)]);
        assert_eq!(all(&engine, "capacitor"), ["design.md", "main.rs"]);
    }
    std::fs::rename(&parked, &env.docs).unwrap();
    {
        let engine = open(&env, false);
        assert!(engine.wait_idle(WAIT));
        assert!(engine.status().missing_roots.is_empty());
        assert_eq!(engine.status().content_indexed, 5);
    }
}

#[test]
fn unreadable_and_binary_files_are_counted_as_failed() {
    let env = env();
    std::fs::write(env.docs.join("broken.pdf"), "this is not a pdf").unwrap();
    std::fs::write(env.docs.join("blob.dat"), [0u8, 159, 146, 150, 0, 1, 2, 3]).unwrap();
    let engine = open(&env, false);
    engine.add_root(&root_of(&env)).unwrap();
    assert!(engine.wait_idle(WAIT));
    let status = engine.status();
    assert_eq!(status.content_failed, 2);
    assert_eq!(status.content_indexed, 5);
    // Only the genuinely broken document is reported.
    assert_eq!(status.recent_errors.len(), 1, "{:?}", status.recent_errors);
    assert!(status.recent_errors[0].0.ends_with("broken.pdf"));
    // Still findable by name.
    assert_eq!(all(&engine, "broken"), ["broken.pdf"]);
}

#[test]
fn every_file_is_read_exactly_once() {
    // More files than one queue refill holds, old enough to skip the
    // "still being written" delay.
    let env = env();
    let bulk = env.docs.join("bulk");
    let old = std::time::SystemTime::now() - Duration::from_secs(3600);
    for dir in 0..6 {
        let dir_path = bulk.join(format!("dir{dir}"));
        std::fs::create_dir_all(&dir_path).unwrap();
        for file in 0..1000 {
            let path = dir_path.join(format!("file{file}.txt"));
            std::fs::write(
                &path,
                format!("bulk document number {dir} {file} lorem ipsum"),
            )
            .unwrap();
            let handle = std::fs::File::options().write(true).open(&path).unwrap();
            handle.set_modified(old).unwrap();
        }
    }
    let engine = open(&env, false);
    engine.add_root(&root_of(&env)).unwrap();
    assert!(engine.wait_idle(WAIT));
    let status = engine.status();
    assert_eq!(status.content_pending, 0);
    assert!(status.content_indexed >= 6000, "{status:?}");
    assert_eq!(
        status.files_read as usize,
        status.content_indexed + status.content_failed,
        "{status:?}"
    );
    assert_eq!(all(&engine, "content:\"bulk document number\"").len(), 6000);

    // A rescan with nothing changed reads nothing.
    engine.rescan();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(engine.status().files_read, status.files_read);
}

/// The names found for `text`, best first; with `favor_used`, what was
/// opened before counts.
fn ranked(engine: &Engine, text: &str, favor_used: bool) -> Vec<String> {
    let request = SearchRequest {
        text: text.into(),
        options: SearchOptions {
            favor_used,
            ..Default::default()
        },
        ..Default::default()
    };
    let results = engine.search(&request, &AtomicBool::new(false)).unwrap();
    results
        .hits
        .iter()
        .map(|hit| engine.entry(hit.id).unwrap().name)
        .collect()
}

fn id_of(engine: &Engine, name: &str) -> u64 {
    let results = run(engine, name, SearchMode::Names);
    results
        .hits
        .iter()
        .find(|hit| engine.entry(hit.id).is_some_and(|info| info.name == name))
        .unwrap_or_else(|| panic!("{name} is not in the index"))
        .id
}

/// Three files that match "plan" equally well, the same age.
fn plans(env: &Env) {
    let old = std::time::SystemTime::now() - Duration::from_secs(3 * 86_400);
    for name in ["plan-a.txt", "plan-b.txt", "plan-c.txt"] {
        let path = env.docs.join("notes").join(name);
        std::fs::write(&path, "nothing in particular").unwrap();
        let handle = std::fs::File::options().write(true).open(&path).unwrap();
        handle.set_modified(old).unwrap();
    }
}

#[test]
fn what_was_opened_is_listed_first_and_remembered() {
    let env = env();
    plans(&env);
    let usage_file = DataPaths::in_dir(&env.home).usage_file();
    {
        let engine = open(&env, false);
        engine.add_root(&root_of(&env)).unwrap();
        assert!(engine.wait_idle(WAIT));
        let plain = ["plan-a.txt", "plan-b.txt", "plan-c.txt"];
        assert_eq!(ranked(&engine, "plan", false), plain);
        assert_eq!(ranked(&engine, "plan", true), plain);
        assert_eq!(engine.used_count(), 0);
        // Asking does not make a file.
        assert!(!usage_file.exists());

        engine.record_use(&[id_of(&engine, "plan-c.txt")]).unwrap();
        assert_eq!(engine.used_count(), 1);
        assert!(usage_file.exists());
        assert_eq!(
            ranked(&engine, "plan", true),
            ["plan-c.txt", "plan-a.txt", "plan-b.txt"]
        );
        // Only for those who ask.
        assert_eq!(ranked(&engine, "plan", false), plain);

        // Twice counts for more than once.
        let b = id_of(&engine, "plan-b.txt");
        engine.record_use(&[b]).unwrap();
        engine.record_use(&[b]).unwrap();
        assert_eq!(
            ranked(&engine, "plan", true),
            ["plan-b.txt", "plan-c.txt", "plan-a.txt"]
        );
        // An entry that is gone is passed over.
        engine.record_use(&[u64::MAX]).unwrap();
        engine.record_use(&[]).unwrap();
        assert_eq!(engine.used_count(), 2);
    }
    // The next time the program runs.
    {
        let engine = open(&env, false);
        assert!(engine.wait_idle(WAIT));
        assert_eq!(
            ranked(&engine, "plan", true),
            ["plan-b.txt", "plan-c.txt", "plan-a.txt"]
        );
        // A file that is deleted leaves the results, and nothing breaks.
        std::fs::remove_file(env.docs.join("notes/plan-b.txt")).unwrap();
        engine.rescan();
        assert!(engine.wait_idle(WAIT));
        assert_eq!(ranked(&engine, "plan", true), ["plan-c.txt", "plan-a.txt"]);

        engine.forget_uses().unwrap();
        assert_eq!(engine.used_count(), 0);
        assert!(!usage_file.exists());
        assert_eq!(ranked(&engine, "plan", true), ["plan-a.txt", "plan-c.txt"]);
        // Forgetting twice is not an error.
        engine.forget_uses().unwrap();
    }
}

#[test]
fn what_was_opened_outlives_the_index() {
    let env = env();
    plans(&env);
    let paths = DataPaths::in_dir(&env.home);
    {
        let engine = open(&env, false);
        engine.add_root(&root_of(&env)).unwrap();
        assert!(engine.wait_idle(WAIT));
        engine.record_use(&[id_of(&engine, "plan-c.txt")]).unwrap();
        assert_eq!(ranked(&engine, "plan", true)[0], "plan-c.txt");
    }
    // The index is deleted, as the README says it may be.
    std::fs::remove_dir_all(&paths.data_dir).unwrap();
    let file = paths.usage_file();
    assert!(file.exists());
    // In an index built anew the entries are numbered anew. Which number
    // the file gets is for the file system to say (it decides the order
    // in which a folder is gone through), so the record is given a number
    // here that is certainly not the file's any more: once another file's,
    // once nobody's.
    for stale in [None, Some(123_456_789u64)] {
        let _ = std::fs::remove_dir_all(&paths.data_dir);
        let engine = open(&env, false);
        // Asked before the folders have been gone through again: nothing
        // is found yet, and nothing is lost.
        let _ = ranked(&engine, "plan", true);
        assert!(engine.wait_idle(WAIT));
        let stale = stale.unwrap_or_else(|| id_of(&engine, "plan-a.txt"));
        drop(engine);
        let mut record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let opened = record["opened"].as_array_mut().unwrap();
        assert_eq!(opened.len(), 1);
        assert!(opened[0]["path"].as_str().unwrap().ends_with("plan-c.txt"));
        opened[0]["id"] = stale.into();
        std::fs::write(&file, serde_json::to_vec(&record).unwrap()).unwrap();

        // The file is found by its path, whatever the number says.
        let engine = open(&env, false);
        assert!(engine.wait_idle(WAIT));
        assert_eq!(
            ranked(&engine, "plan", true),
            ["plan-c.txt", "plan-a.txt", "plan-b.txt"],
            "with the number {stale}"
        );
        assert_eq!(engine.used_count(), 1);
    }
}

#[test]
fn a_second_instance_ranks_and_records_as_well() {
    let env = env();
    plans(&env);
    let first = open(&env, false);
    first.add_root(&root_of(&env)).unwrap();
    assert!(first.wait_idle(WAIT));
    first.record_use(&[id_of(&first, "plan-b.txt")]).unwrap();

    let second = open(&env, false);
    assert!(second.is_read_only());
    assert_eq!(
        ranked(&second, "plan", true),
        ["plan-b.txt", "plan-a.txt", "plan-c.txt"]
    );
    // The index is not its own, the record of what was opened is anybody's.
    let c = id_of(&second, "plan-c.txt");
    second.record_use(&[c]).unwrap();
    second.record_use(&[c]).unwrap();
    assert_eq!(
        ranked(&second, "plan", true),
        ["plan-c.txt", "plan-b.txt", "plan-a.txt"]
    );
    // It follows the index of the first as that changes.
    std::fs::remove_file(env.docs.join("notes/plan-a.txt")).unwrap();
    std::fs::write(env.docs.join("notes/plan-d.txt"), "late").unwrap();
    first.rescan();
    assert!(first.wait_idle(WAIT));
    second.reload().unwrap();
    assert_eq!(
        ranked(&second, "plan", true)[..2],
        ["plan-c.txt", "plan-b.txt"]
    );
    assert_eq!(ranked(&second, "plan", true).len(), 3);
}

#[test]
fn a_change_the_caller_knows_of_is_applied_without_a_watcher() {
    let env = env();
    let engine = open(&env, false);
    engine.add_root(&root_of(&env)).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(engine.status().watch, WatchStatus::Off);
    assert_eq!(all(&engine, "plumber"), ["todo.txt"]);

    let gone = env.docs.join("notes/todo.txt");
    std::fs::remove_file(&gone).unwrap();
    let new = env.docs.join("notes/fresh.txt");
    std::fs::write(&new, "a fresh start").unwrap();
    engine.paths_changed(vec![gone, new]);
    wait_for("the change to reach the index", || {
        all(&engine, "plumber").is_empty() && all(&engine, "fresh") == ["fresh.txt"]
    });
    // Paths outside the indexed folders, and none at all, are no matter.
    engine.paths_changed(vec![PathBuf::from("/nowhere/at/all.txt")]);
    engine.paths_changed(Vec::new());
    assert!(engine.wait_idle(WAIT));
    assert_eq!(all(&engine, "capacitor"), ["design.md", "main.rs"]);
}

/// A second folder next to the one every test has: films, with a note
/// among them.
fn films(env: &Env) -> String {
    let films = env.docs.with_file_name("films");
    std::fs::create_dir_all(films.join("2024")).unwrap();
    for (file, text) in [
        ("2024/holiday.mkv", "not really a film"),
        ("2024/credits.txt", "the capacitor was played by a stand-in"),
        ("list.md", "# Films\nholiday, and the one with the penguins"),
    ] {
        std::fs::write(films.join(file), text).unwrap();
    }
    films.to_str().unwrap().to_string()
}

/// A folder is added to be found by name only: said before anything of it
/// is read, nothing of it is.
#[test]
fn a_folder_added_by_name_only_is_not_read() {
    let env = env();
    let films = films(&env);
    let engine = open(&env, false);
    assert_eq!(engine.add_root_reading(&films, false).unwrap(), films);
    assert!(engine.wait_idle(WAIT));
    let status = engine.status();
    // The folder in it and three files.
    assert_eq!(status.entries, 4);
    assert_eq!(status.files_read, 0);
    assert_eq!(status.content_indexed, 0);
    assert_eq!(status.content_pending, 0);
    assert_eq!(
        names(&engine, "credits", SearchMode::Names),
        ["credits.txt"]
    );
    assert_eq!(all(&engine, "stand-in"), Vec::<String>::new());
    assert_eq!(all(&engine, "penguins"), Vec::<String>::new());
    assert_eq!(engine.config().names_only, [films.as_str()]);

    // Next to it a folder whose files are read, as folders are unless it
    // is said: each as it was added.
    engine.add_root(&root_of(&env)).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(all(&engine, "capacitor"), ["design.md", "main.rs"]);
    assert_eq!(engine.config().names_only, [films.as_str()]);
    let read = engine.status().files_read;
    assert!(read > 0);

    // What comes to be in the folder afterwards is not read either: in a
    // folder that was there, and in a new one.
    let late = Path::new(&films).join("2024/late.txt");
    std::fs::write(&late, "a late capacitor").unwrap();
    std::fs::create_dir_all(Path::new(&films).join("2025")).unwrap();
    let later = Path::new(&films).join("2025/later.txt");
    std::fs::write(&later, "a later capacitor").unwrap();
    engine.paths_changed(vec![late, later.clone()]);
    wait_for("the new files to be listed", || {
        names(&engine, "late", SearchMode::Names) == ["late.txt", "later.txt"]
    });
    assert!(engine.wait_idle(WAIT));
    // And a new folder in the other one at the same moment is read.
    std::fs::create_dir_all(env.docs.join("fresh")).unwrap();
    std::fs::write(env.docs.join("fresh/new.txt"), "a new capacitor").unwrap();
    std::fs::create_dir_all(Path::new(&films).join("2026")).unwrap();
    std::fs::write(
        Path::new(&films).join("2026/newest.txt"),
        "the newest capacitor",
    )
    .unwrap();
    engine.paths_changed(vec![env.docs.join("fresh"), Path::new(&films).join("2026")]);
    wait_for("the new folders to be gone through", || {
        all(&engine, "capacitor") == ["design.md", "main.rs", "new.txt"]
            && names(&engine, "newest", SearchMode::Names) == ["newest.txt"]
    });
    assert!(engine.wait_idle(WAIT));
    engine.rescan();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(
        all(&engine, "capacitor"),
        ["design.md", "main.rs", "new.txt"]
    );
    assert_eq!(engine.status().files_read, read + 1);
    assert_eq!(engine.status().content_pending, 0);

    // It is remembered: the engine that starts next reads nothing of it.
    drop(engine);
    let engine = open(&env, false);
    assert!(engine.wait_idle(WAIT));
    assert_eq!(engine.config().names_only, [films.as_str()]);
    // Nor does naming the folder again have it read.
    engine.add_root(&films).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(engine.config().names_only, [films.as_str()]);
    assert_eq!(
        all(&engine, "capacitor"),
        ["design.md", "main.rs", "new.txt"]
    );
    assert_eq!(
        names(&engine, "credits", SearchMode::Names),
        ["credits.txt"]
    );
    assert_eq!(engine.status().content_pending, 0);
}

/// What was said when a folder was added can be said differently later:
/// its files are read then, or what was read of them goes, and the other
/// folders are left alone.
#[test]
fn a_folder_is_read_after_all_and_found_by_name_only_again() {
    let env = env();
    let films = films(&env);
    let engine = open(&env, false);
    engine.add_root(&root_of(&env)).unwrap();
    engine.add_root_reading(&films, false).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(all(&engine, "capacitor"), ["design.md", "main.rs"]);
    let read = engine.status().files_read;

    // Read after all: its two files with text in them, and no other file
    // again.
    assert_eq!(engine.add_root_reading(&films, true).unwrap(), films);
    assert!(engine.wait_idle(WAIT));
    assert!(engine.config().names_only.is_empty());
    assert_eq!(
        all(&engine, "capacitor"),
        ["credits.txt", "design.md", "main.rs"]
    );
    assert_eq!(all(&engine, "penguins"), ["list.md"]);
    assert_eq!(engine.status().files_read, read + 2);

    // By name only again, through the settings this time: what was read
    // is not found any more, the names are, and the other folder is as it
    // was.
    let mut config = engine.config();
    config.set_reads_contents(&films, false);
    engine.set_config(config).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(all(&engine, "capacitor"), ["design.md", "main.rs"]);
    assert_eq!(all(&engine, "penguins"), Vec::<String>::new());
    assert_eq!(names(&engine, "list", SearchMode::Names), ["list.md"]);
    assert_eq!(engine.status().files_read, read + 2);
    assert_eq!(engine.status().content_pending, 0);

    // Saying the same again changes nothing and goes through nothing.
    let changes = engine.change_count();
    engine.add_root_reading(&films, false).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(engine.change_count(), changes);

    // Removed and added again, the folder is read: by name only went with
    // it.
    engine.remove_root(&films).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert!(engine.config().names_only.is_empty());
    engine.add_root(&films).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(
        all(&engine, "capacitor"),
        ["credits.txt", "design.md", "main.rs"]
    );

    // Where no contents are read at all, none are, whatever the folder.
    let mut config = engine.config();
    config.index_contents = false;
    engine.set_config(config).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(all(&engine, "capacitor"), Vec::<String>::new());
    assert_eq!(engine.status().content_indexed, 0);
}

/// When the file table was last written to disk.
fn table_written(env: &Env) -> Option<std::time::SystemTime> {
    let file = DataPaths::in_dir(&env.home).table_file();
    std::fs::metadata(file).and_then(|m| m.modified()).ok()
}

/// Is the file table left as it was written at `written`, for long enough
/// that the engine would have saved it had it meant to? It acts on what it
/// hears of the file system within half a second, and saves as soon as it
/// has nothing else to do.
fn table_is_left_alone(env: &Env, written: std::time::SystemTime) -> bool {
    let until = Instant::now() + Duration::from_millis(2500);
    while Instant::now() < until {
        // (For a moment of a save there may be no telling.)
        if table_written(env).is_some_and(|now| now != written) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    true
}

/// The whole table is written at every save. That is for what changed in
/// it, and not for every word about the file system: of a file that is as
/// it was, or of what is not indexed at all.
#[test]
fn the_table_is_saved_for_a_change_and_not_for_word_of_one() {
    let env = env();
    let engine = open(&env, false);
    engine.add_root(&root_of(&env)).unwrap();
    assert!(engine.wait_idle(WAIT));
    let written = table_written(&env).unwrap();
    let changes = engine.change_count();

    // A file as the index has it, a file in a hidden folder, one in a
    // folder that is left out, and the folder of the index itself.
    engine.paths_changed(vec![
        env.docs.join("notes/todo.txt"),
        env.docs.join(".secret/hidden.txt"),
        env.docs.join("node_modules/dep/index.js"),
        env.home.join("data").join("files.tmp"),
    ]);
    assert!(table_is_left_alone(&env, written));
    assert_eq!(engine.change_count(), changes);
    assert!(!engine.status().busy);

    // Something that did change is saved as before, once.
    let new = env.docs.join("notes/fresh.txt");
    std::fs::write(&new, "a fresh start").unwrap();
    engine.paths_changed(vec![new.clone()]);
    wait_for("the new file to be read", || {
        all(&engine, "fresh") == ["fresh.txt"]
    });
    assert!(engine.wait_idle(WAIT));
    wait_for("the table to be saved", || {
        table_written(&env).is_some_and(|now| now != written)
    });
    assert_ne!(engine.change_count(), changes);
    let mut saved =
        anything_core::table::FileTable::load(&DataPaths::in_dir(&env.home).table_file()).unwrap();
    assert!(saved.find_path(new.to_str().unwrap()).is_some());
    let written = table_written(&env).unwrap();
    assert!(table_is_left_alone(&env, written));

    // And so is something that went away.
    std::fs::remove_file(&new).unwrap();
    engine.paths_changed(vec![new]);
    wait_for("the file to be gone from the index", || {
        all(&engine, "fresh").is_empty()
    });
    assert!(engine.wait_idle(WAIT));
    wait_for("the table to be saved again", || {
        table_written(&env).is_some_and(|now| now != written)
    });
}

/// What one watch over a whole folder tells the engine, where the engine
/// itself has a watch on every folder it indexes and so never hears of the
/// others: on Windows and macOS it has the one watch, which reports
/// everything below the folder, the program's own writes among it.
fn whole_folder_watch(engine: &Arc<Engine>, folder: &Path) -> Option<notify::RecommendedWatcher> {
    use notify::Watcher;
    if !anything_core::watch::PER_DIRECTORY {
        return None;
    }
    let engine = engine.clone();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        if let Ok(event) = event {
            if !matches!(event.kind, notify::EventKind::Access(_)) {
                engine.paths_changed(event.paths);
            }
        }
    })
    .unwrap();
    watcher
        .watch(folder, notify::RecursiveMode::Recursive)
        .unwrap();
    Some(watcher)
}

/// The program on a removable drive, its index next to it, and the drive
/// indexed: the index is inside what is watched. Saving it is a change
/// there, and was taken for a reason to save it: the table was written
/// again and again for as long as the program ran.
#[test]
fn an_index_inside_an_indexed_folder_is_not_saved_over_and_over() {
    let env = env();
    let drive = env.home.parent().unwrap().to_path_buf();
    let engine = Arc::new(open(&env, true));
    engine.add_root(drive.to_str().unwrap()).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert_ne!(engine.status().watch, WatchStatus::Off);
    // The index is not in the index.
    assert_eq!(all(&engine, "capacitor"), ["design.md", "main.rs"]);
    assert!(names(&engine, "files.bin", SearchMode::Names).is_empty());
    let _watch = whole_folder_watch(&engine, &drive);

    // What the program writes for itself, as it does into its log and its
    // settings, and as it did when it saved the table just now.
    let written = table_written(&env).unwrap();
    std::fs::write(env.home.join("data").join("a-note-to-itself"), "noted").unwrap();
    std::fs::write(env.home.join("a-setting.tmp"), "set").unwrap();
    assert!(table_is_left_alone(&env, written));
    assert!(!engine.status().busy);

    // A file on the drive is followed as ever, and saved: once, the save
    // being no reason for another.
    std::fs::write(drive.join("docs/notes/live.txt"), "streaming penguins").unwrap();
    wait_for("the new file to be read", || {
        all(&engine, "penguins") == ["live.txt"]
    });
    assert!(engine.wait_idle(WAIT));
    wait_for("the table to be saved", || {
        table_written(&env).is_some_and(|now| now != written)
    });
    let written = table_written(&env).unwrap();
    assert!(table_is_left_alone(&env, written));
    assert!(!engine.status().busy);
}

/// Windows refuses to replace a file that another program has open, and
/// virus scanners open the files of the index. Short of that passing, the
/// index writer is lost; the engine has to say so, start again, and read
/// once more what the lost writer was given.
#[test]
fn recovers_when_the_content_index_cannot_be_written() {
    let env = env();
    let engine = open(&env, false);
    assert!(engine.wait_idle(WAIT));

    engine.content_faults().refuse(u32::MAX);
    engine.add_root(&root_of(&env)).unwrap();
    wait_for("the failure to be reported", || {
        engine.status().index_error.is_some()
    });
    // Nothing is called searchable that is not in the index.
    assert_eq!(engine.status().content_indexed, 0);
    assert!(names(&engine, "capacitor", SearchMode::Contents).is_empty());

    engine.content_faults().refuse(0);
    wait_for("the contents to be read again", || {
        let status = engine.status();
        status.index_error.is_none() && !status.busy && status.content_pending == 0
    });
    assert_eq!(
        names(&engine, "capacitor", SearchMode::Contents),
        ["design.md", "main.rs"]
    );
    assert_eq!(engine.status().content_indexed, 5);
}

/// A refusal that passes within moments costs nothing.
#[test]
fn a_file_that_is_busy_for_a_moment_does_not_stop_indexing() {
    let env = env();
    let engine = open(&env, false);
    assert!(engine.wait_idle(WAIT));
    engine.content_faults().refuse(3);
    engine.add_root(&root_of(&env)).unwrap();
    assert!(engine.wait_idle(WAIT));
    let status = engine.status();
    assert_eq!(status.index_error, None);
    assert_eq!(status.content_indexed, 5);
    assert_eq!(
        names(&engine, "capacitor", SearchMode::Contents),
        ["design.md", "main.rs"]
    );
}

// ---------------------------------------------------------------------------
// Going through the folders only when asked
// ---------------------------------------------------------------------------

fn options_asking(env: &Env) -> EngineOptions {
    EngineOptions {
        check_now: true,
        ..options(env, false)
    }
}

/// Leave going through the folders to be asked for.
fn only_when_asked(engine: &Engine) {
    let mut config = engine.config();
    config.rescan_automatically = false;
    engine.set_config(config).unwrap();
}

/// Index the documents with going through them left to be asked for, and
/// close the engine again.
fn indexed_to_be_asked(env: &Env) {
    let engine = open(env, false);
    only_when_asked(&engine);
    engine.add_root(&root_of(env)).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(all(&engine, "capacitor"), ["design.md", "main.rs"]);
    let status = engine.status();
    assert!(!status.rescans_automatically);
    assert!(status.last_checked.is_some());
    engine.shutdown();
}

/// What happens to the documents while nobody looks: a file is made, one
/// is changed and one is deleted.
fn change_unseen(env: &Env) {
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(env.docs.join("notes/unseen.txt"), "nocturnal aardvarks").unwrap();
    std::fs::write(env.docs.join("readme.txt"), "Now mentions wombats.").unwrap();
    std::fs::remove_file(env.docs.join("notes/todo.txt")).unwrap();
}

/// [`change_unseen`], and the changes are in the past for whoever starts
/// watching afterwards.
///
/// That takes a moment on macOS: what happens to a file is given its
/// number a little after it happened, a watch starts from the number that
/// was given last, and an engine that opens within that moment is told of
/// the changes as if they had come since. It then knows of them, rightly,
/// which is not what a test of what it does *not* know is after. A watch
/// of the test's own is told of the changes first — of the last of them,
/// a file that went, after all the others.
fn change_unseen_and_over(env: &Env) {
    let told = Arc::new(Mutex::new(HashSet::new()));
    let mut watcher = FsWatcher::new({
        let told = told.clone();
        move |events| {
            let names = events.paths.iter().filter_map(|path| path.file_name());
            told.lock().unwrap().extend(names.map(OsStr::to_os_string));
        }
    })
    .unwrap();
    // (One of the two, by the kind of watching the system has.)
    watcher.watch_root(env.docs.to_str().unwrap());
    for dir in [env.docs.clone(), env.docs.join("notes")] {
        watcher.watch_dir(dir.to_str().unwrap());
    }
    change_unseen(env);
    wait_for("the system to tell of what changed", || {
        let told = told.lock().unwrap();
        ["unseen.txt", "readme.txt", "todo.txt"]
            .iter()
            .all(|name| told.contains(OsStr::new(name)))
    });
}

fn assert_as_it_was(engine: &Engine) {
    assert_eq!(all(engine, "aardvarks"), Vec::<String>::new());
    assert_eq!(all(engine, "wombats"), Vec::<String>::new());
    assert_eq!(all(engine, "documentation"), ["readme.txt"]);
    assert_eq!(all(engine, "plumber"), ["todo.txt"]);
}

fn assert_as_it_is(engine: &Engine) {
    assert_eq!(all(engine, "aardvarks"), ["unseen.txt"]);
    assert_eq!(all(engine, "wombats"), ["readme.txt"]);
    assert_eq!(all(engine, "documentation"), Vec::<String>::new());
    assert_eq!(all(engine, "plumber"), Vec::<String>::new());
}

#[test]
fn folders_are_gone_through_at_every_start_unless_told_otherwise() {
    let env = env();
    {
        let engine = open(&env, false);
        engine.add_root(&root_of(&env)).unwrap();
        assert!(engine.wait_idle(WAIT));
        let status = engine.status();
        assert!(status.rescans_automatically);
        assert!(status.last_checked.is_some());
        engine.shutdown();
    }
    change_unseen(&env);
    let engine = open(&env, false);
    assert!(engine.wait_idle(WAIT));
    assert_as_it_is(&engine);
}

#[test]
fn folders_are_gone_through_only_when_asked() {
    let env = env();
    indexed_to_be_asked(&env);
    let checked_file = DataPaths::in_dir(&env.home).checked_file();
    assert!(checked_file.exists());
    change_unseen(&env);

    let engine = open(&env, false);
    assert!(engine.wait_idle(WAIT));
    // The index is taken as it is: nothing was looked at.
    assert_as_it_was(&engine);
    let before = engine.status();
    assert!(!before.rescans_automatically);
    assert_eq!(before.files_read, 0);
    assert!(before.missing_roots.is_empty());
    let checked = before.last_checked.expect("the folder was gone through");

    // Asked.
    std::thread::sleep(Duration::from_millis(1100));
    engine.rescan();
    assert!(engine.wait_idle(WAIT));
    assert_as_it_is(&engine);
    let after = engine.status();
    assert!(after.last_checked.unwrap() > checked);
    // Only what is new or has changed was read.
    assert_eq!(after.files_read, 2);
    engine.shutdown();

    // And the answer is remembered.
    let engine = open(&env, false);
    assert!(engine.wait_idle(WAIT));
    assert_as_it_is(&engine);
    assert_eq!(engine.status().last_checked, after.last_checked);
    assert_eq!(engine.status().files_read, 0);
}

#[test]
fn opening_the_engine_can_be_the_asking() {
    let env = env();
    indexed_to_be_asked(&env);
    change_unseen(&env);
    let engine = Engine::open(options_asking(&env)).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert_as_it_is(&engine);
}

#[test]
fn switching_it_back_on_goes_through_the_folders() {
    let env = env();
    indexed_to_be_asked(&env);
    change_unseen(&env);
    let engine = open(&env, false);
    assert!(engine.wait_idle(WAIT));
    assert_as_it_was(&engine);
    let mut config = engine.config();
    config.rescan_automatically = true;
    engine.set_config(config).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert_as_it_is(&engine);
}

#[test]
fn a_folder_that_was_never_gone_through_to_the_end_is() {
    let env = env();
    indexed_to_be_asked(&env);
    change_unseen(&env);
    // As after the program was closed in the middle of the first scan:
    // the table has the folder, and nothing says that it has all of it.
    std::fs::remove_file(DataPaths::in_dir(&env.home).checked_file()).unwrap();
    let engine = open(&env, false);
    assert!(engine.wait_idle(WAIT));
    assert_as_it_is(&engine);
    assert!(engine.status().last_checked.is_some());
}

#[test]
fn a_lost_index_is_rebuilt_without_being_asked() {
    let env = env();
    indexed_to_be_asked(&env);
    change_unseen(&env);
    let paths = DataPaths::in_dir(&env.home);
    // The record of the scan outlives the table it was about.
    std::fs::remove_file(paths.table_file()).unwrap();
    assert!(paths.checked_file().exists());
    let engine = open(&env, false);
    assert!(engine.wait_idle(WAIT));
    assert_as_it_is(&engine);
    assert_eq!(engine.status().entries, 10);
}

#[test]
fn a_folder_added_later_is_gone_through_and_the_others_are_not() {
    let env = env();
    indexed_to_be_asked(&env);
    change_unseen(&env);
    let more = env.home.parent().unwrap().join("more");
    std::fs::create_dir_all(&more).unwrap();
    std::fs::write(more.join("extra.txt"), "migrating pelicans").unwrap();

    let engine = open(&env, false);
    assert!(engine.wait_idle(WAIT));
    // One folder has a date, the other has not been gone through yet.
    engine.add_root(more.to_str().unwrap()).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert_eq!(all(&engine, "pelicans"), ["extra.txt"]);
    assert_as_it_was(&engine);
    assert!(engine.status().last_checked.is_some());

    // Taking a folder off the list forgets when it was gone through.
    engine.remove_root(more.to_str().unwrap()).unwrap();
    assert!(engine.wait_idle(WAIT));
    engine.shutdown();
    let record = Checked::load(&DataPaths::in_dir(&env.home).checked_file());
    assert!(record.at(&root_of(&env)).is_some());
    assert!(record.at(more.to_str().unwrap()).is_none());
}

#[test]
fn a_folder_that_is_not_there_is_said_to_be_missing_without_a_scan() {
    let env = env();
    indexed_to_be_asked(&env);
    let away = env.docs.with_file_name("docs-away");
    std::fs::rename(&env.docs, &away).unwrap();
    {
        let engine = open(&env, false);
        assert!(engine.wait_idle(WAIT));
        let status = engine.status();
        assert_eq!(status.missing_roots, [root_of(&env)]);
        // Its index is kept, and it does not count as not gone through.
        assert_eq!(status.entries, 10);
        assert_eq!(status.last_checked, None);
        engine.shutdown();
    }
    std::fs::rename(&away, &env.docs).unwrap();
    let engine = open(&env, false);
    assert!(engine.wait_idle(WAIT));
    assert!(engine.status().missing_roots.is_empty());
    assert_eq!(all(&engine, "capacitor"), ["design.md", "main.rs"]);
}

#[test]
fn changes_are_followed_without_a_scan_at_the_start() {
    let env = env();
    indexed_to_be_asked(&env);
    change_unseen_and_over(&env);
    let engine = open(&env, true);
    assert!(engine.wait_idle(WAIT));
    assert_ne!(engine.status().watch, WatchStatus::Off);
    assert_as_it_was(&engine);

    // In a folder below the indexed one, which is known from the index
    // alone: nothing has listed it in this run.
    let alpha = env.docs.join("projects/alpha");
    wait_for("a new file in a folder of the index", || {
        // Written until it is seen: the watches are set up on the side.
        std::fs::write(alpha.join("live.txt"), "streaming penguins").unwrap();
        names(&engine, "live.txt", SearchMode::Names) == ["live.txt"]
    });
    // Read once it is left alone.
    wait_for("its contents", || all(&engine, "penguins") == ["live.txt"]);
    std::fs::remove_file(alpha.join("design.md")).unwrap();
    wait_for("a deleted file", || {
        all(&engine, "capacitor") == ["main.rs"]
    });
    // What happened elsewhere while nobody looked is still not known.
    assert_eq!(all(&engine, "wombats"), Vec::<String>::new());
}

// ---------------------------------------------------------------------------
// An index that is carried somewhere else
// ---------------------------------------------------------------------------

/// Move a folder that an engine had in use until just now. Windows lets
/// go of the files a moment after they are closed, and does not move a
/// folder before that.
fn moved(from: &Path, to: impl AsRef<Path>) {
    let started = Instant::now();
    while let Err(e) = std::fs::rename(from, to.as_ref()) {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{} does not move: {e}",
            from.display()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Put the settings and the documents into one folder, as on a memory
/// stick, or carry that folder somewhere else: `name` is what it is called
/// from now on.
fn carry(env: &mut Env, name: &str) {
    let base = env._tmp.path().canonicalize().unwrap();
    let to = base.join(name);
    let held = env.home.parent().unwrap().to_path_buf();
    if held == base {
        std::fs::create_dir_all(&to).unwrap();
        moved(&env.home, to.join("home"));
        moved(&env.docs, to.join("docs"));
    } else {
        moved(&held, &to);
    }
    env.home = to.join("home");
    env.docs = to.join("docs");
}

fn paths_of(engine: &Engine, text: &str) -> Vec<String> {
    let mut paths: Vec<String> = run(engine, text, SearchMode::All)
        .hits
        .iter()
        .filter_map(|hit| engine.entry(hit.id))
        .map(|info| info.path())
        .collect();
    paths.sort();
    paths
}

fn in_docs(env: &Env, file: &str) -> String {
    let mut path = env.docs.clone();
    path.extend(file.split('/'));
    path.to_str().unwrap().to_string()
}

#[test]
fn an_index_that_is_carried_elsewhere_takes_its_folders_along() {
    let mut env = env();
    plans(&env);
    carry(&mut env, "at-anns");
    // A folder that is not on the stick.
    let outside = env._tmp.path().canonicalize().unwrap().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("stays.txt"), "sedentary limpets").unwrap();
    let left_out = in_docs(&env, "projects/beta");
    {
        let engine = open(&env, false);
        engine.add_root(&root_of(&env)).unwrap();
        engine.add_root(outside.to_str().unwrap()).unwrap();
        engine.exclude_folder(&left_out).unwrap();
        assert!(engine.wait_idle(WAIT));
        assert_eq!(all(&engine, "capacitor"), ["design.md", "main.rs"]);
        engine.record_use(&[id_of(&engine, "plan-c.txt")]).unwrap();
        engine.shutdown();
    }
    let was = root_of(&env);
    let ids_before = {
        let engine = Engine::open(EngineOptions {
            read_only: true,
            ..options(&env, false)
        })
        .unwrap();
        (id_of(&engine, "design.md"), engine.status().entries)
    };

    carry(&mut env, "at-bens");
    assert_ne!(root_of(&env), was);
    let engine = open(&env, false);
    // Right away, before anything is gone through.
    let mut roots = vec![root_of(&env), outside.to_str().unwrap().to_string()];
    roots.sort();
    assert_eq!(engine.config().roots, roots);
    assert_eq!(
        engine.config().excluded_folders,
        [in_docs(&env, "projects/beta")]
    );
    assert_eq!(
        paths_of(&engine, "capacitor"),
        [
            in_docs(&env, "projects/alpha/design.md"),
            in_docs(&env, "projects/alpha/main.rs")
        ]
    );
    assert!(engine.wait_idle(WAIT));
    let status = engine.status();
    assert!(status.missing_roots.is_empty());
    // The files are the ones they were: none was read again, and each has
    // the row it had.
    assert_eq!(status.files_read, 0);
    assert_eq!((id_of(&engine, "design.md"), status.entries), ids_before);
    assert_eq!(
        paths_of(&engine, "limpets"),
        [outside.join("stays.txt").to_str().unwrap()]
    );
    assert_eq!(all(&engine, "quarterly"), Vec::<String>::new());
    // What was opened is still what comes first.
    assert_eq!(
        ranked(&engine, "plan", true),
        ["plan-c.txt", "plan-a.txt", "plan-b.txt"]
    );
    engine.shutdown();

    // It is all written down: the next start finds nothing to do.
    let paths = DataPaths::in_dir(&env.home);
    let config = std::fs::read_to_string(&paths.config_file).unwrap();
    assert!(
        config.contains("at-bens") && !config.contains("at-anns"),
        "{config}"
    );
    let opened = std::fs::read_to_string(paths.usage_file()).unwrap();
    assert!(
        opened.contains("at-bens") && !opened.contains("at-anns"),
        "{opened}"
    );
    let checked = std::fs::read_to_string(paths.checked_file()).unwrap();
    assert!(
        checked.contains("at-bens") && !checked.contains("at-anns"),
        "{checked}"
    );
    let engine = open(&env, false);
    assert!(engine.wait_idle(WAIT));
    assert_eq!(engine.config().roots, roots);
    assert_eq!(engine.status().files_read, 0);
}

#[test]
fn a_carried_index_is_taken_as_it_is_where_that_is_asked_for() {
    let mut env = env();
    carry(&mut env, "at-anns");
    indexed_to_be_asked(&env);
    carry(&mut env, "at-bens");
    change_unseen(&env);
    let engine = open(&env, false);
    assert!(engine.wait_idle(WAIT));
    // Found where it is now, and not looked at.
    assert_eq!(engine.config().roots, [root_of(&env)]);
    assert_as_it_was(&engine);
    assert_eq!(
        paths_of(&engine, "plumber"),
        [in_docs(&env, "notes/todo.txt")]
    );
    let status = engine.status();
    assert!(status.missing_roots.is_empty());
    assert!(status.last_checked.is_some());
    assert_eq!(status.files_read, 0);
    engine.rescan();
    assert!(engine.wait_idle(WAIT));
    assert_as_it_is(&engine);
}

#[test]
fn an_engine_that_only_reads_follows_in_its_head() {
    let mut env = env();
    carry(&mut env, "at-anns");
    {
        let engine = open(&env, false);
        engine.add_root(&root_of(&env)).unwrap();
        assert!(engine.wait_idle(WAIT));
        engine.shutdown();
    }
    carry(&mut env, "at-bens");
    let paths = DataPaths::in_dir(&env.home);
    let on_disk = |file: &Path| std::fs::read(file).unwrap();
    let before = (
        on_disk(&paths.config_file),
        on_disk(&paths.table_file()),
        on_disk(&paths.place_file()),
    );
    {
        let engine = Engine::open(EngineOptions {
            read_only: true,
            ..options(&env, false)
        })
        .unwrap();
        assert!(engine.is_read_only());
        assert_eq!(engine.config().roots, [root_of(&env)]);
        assert_eq!(
            paths_of(&engine, "capacitor"),
            [
                in_docs(&env, "projects/alpha/design.md"),
                in_docs(&env, "projects/alpha/main.rs")
            ]
        );
        // And again for the table as it is on disk.
        engine.reload().unwrap();
        assert_eq!(
            paths_of(&engine, "plumber"),
            [in_docs(&env, "notes/todo.txt")]
        );
    }
    let after = (
        on_disk(&paths.config_file),
        on_disk(&paths.table_file()),
        on_disk(&paths.place_file()),
    );
    assert!(before == after, "an engine that only reads wrote something");
}

#[test]
fn folders_that_stayed_behind_are_left_as_they_were() {
    let env = env();
    {
        let engine = open(&env, false);
        engine.add_root(&root_of(&env)).unwrap();
        assert!(engine.wait_idle(WAIT));
        engine.shutdown();
    }
    // Only the settings and the index go somewhere else.
    let base = env._tmp.path().canonicalize().unwrap();
    let elsewhere = base.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let home = elsewhere.join("home");
    moved(&env.home, &home);
    let engine = Engine::open(EngineOptions {
        paths: DataPaths::in_dir(&home),
        ..options(&env, false)
    })
    .unwrap();
    assert_eq!(engine.config().roots, [root_of(&env)]);
    assert!(engine.wait_idle(WAIT));
    assert_eq!(engine.status().files_read, 0);
    assert_eq!(all(&engine, "capacitor"), ["design.md", "main.rs"]);
    engine.shutdown();
    // The new place is noted all the same.
    let noted = std::fs::read_to_string(DataPaths::in_dir(&home).place_file()).unwrap();
    assert!(noted.contains("elsewhere"), "{noted}");
}

#[test]
fn settings_from_before_there_was_a_note_stay_as_they_are() {
    let mut env = env();
    carry(&mut env, "at-anns");
    {
        let engine = open(&env, false);
        engine.add_root(&root_of(&env)).unwrap();
        assert!(engine.wait_idle(WAIT));
        engine.shutdown();
    }
    let was = root_of(&env);
    std::fs::remove_file(DataPaths::in_dir(&env.home).place_file()).unwrap();
    carry(&mut env, "at-bens");
    // Nothing says where the settings were: the folder is where it is
    // written, which is nowhere now, and its index is kept.
    let engine = open(&env, false);
    assert!(engine.wait_idle(WAIT));
    assert_eq!(engine.config().roots, std::slice::from_ref(&was));
    assert_eq!(engine.status().missing_roots, [was]);
    assert_eq!(all(&engine, "capacitor"), ["design.md", "main.rs"]);
}

#[test]
fn settings_that_moved_within_an_indexed_folder_leave_it_where_it_is() {
    // The whole stick is indexed, and the settings go into a folder
    // further down on it: where the stick would be by the reckoning is a
    // folder on the stick.
    let mut env = env();
    carry(&mut env, "stick");
    let stick = env.home.parent().unwrap().to_path_buf();
    let root = stick.to_str().unwrap().to_string();
    {
        let engine = open(&env, false);
        engine.add_root(&root).unwrap();
        assert!(engine.wait_idle(WAIT));
        assert_eq!(all(&engine, "capacitor"), ["design.md", "main.rs"]);
        engine.shutdown();
    }
    let tools = stick.join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    moved(&env.home, tools.join("home"));
    env.home = tools.join("home");
    {
        let engine = open(&env, false);
        assert_eq!(engine.config().roots, std::slice::from_ref(&root));
        assert!(engine.wait_idle(WAIT));
        assert_eq!(engine.status().files_read, 0);
        assert_eq!(
            paths_of(&engine, "plumber"),
            [in_docs(&env, "notes/todo.txt")]
        );
        engine.shutdown();
    }
    // And out again.
    moved(&env.home, stick.join("home"));
    env.home = stick.join("home");
    let engine = open(&env, false);
    assert_eq!(engine.config().roots, [root]);
    assert!(engine.wait_idle(WAIT));
    assert_eq!(engine.status().files_read, 0);
}

#[test]
fn of_two_folders_the_one_with_the_indexed_files_is_meant() {
    let mut env = env();
    carry(&mut env, "at-anns");
    {
        let engine = open(&env, false);
        engine.add_root(&root_of(&env)).unwrap();
        assert!(engine.wait_idle(WAIT));
        engine.shutdown();
    }
    let ann = env.docs.clone();

    // Carried to where there is a drive of the old name as well: the
    // folder as it is written is there, and is another folder.
    carry(&mut env, "at-bens");
    std::fs::create_dir_all(ann.join("unrelated")).unwrap();
    std::fs::write(ann.join("other.txt"), "somebody else's capacitor").unwrap();
    {
        let engine = open(&env, false);
        assert_eq!(engine.config().roots, [root_of(&env)]);
        assert!(engine.wait_idle(WAIT));
        assert_eq!(engine.status().files_read, 0);
        assert_eq!(all(&engine, "capacitor"), ["design.md", "main.rs"]);
        engine.shutdown();
    }

    // Only the settings go back, to next to that other folder: the
    // indexed folder is where its files are, and stays.
    let ben = root_of(&env);
    let home = ann.with_file_name("home");
    moved(&env.home, &home);
    env.home = home;
    let engine = open(&env, false);
    assert_eq!(engine.config().roots, [ben]);
    assert!(engine.wait_idle(WAIT));
    assert_eq!(engine.status().files_read, 0);
    assert_eq!(all(&engine, "capacitor"), ["design.md", "main.rs"]);
}

// Windows does not move a folder while something in it is being read, and
// there is no other way to have one go away here.
#[cfg(not(windows))]
#[test]
fn a_drive_that_is_pulled_out_while_it_is_gone_through_keeps_its_index() {
    let env = env();
    // Enough folders for going through them to take a moment.
    for i in 0..3000 {
        let folder = env.docs.join("bulk").join(format!("{i:04}"));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("page.txt"), format!("page {i} of the bulk")).unwrap();
    }
    let engine = open(&env, false);
    engine.add_root(&root_of(&env)).unwrap();
    assert!(engine.wait_idle(WAIT));
    let before = engine.status();
    assert_eq!(before.entries, 10 + 1 + 2 * 3000);

    // Gone at some point of the scan: before it began, in the middle of
    // it, or after it. In none of these was anything deleted.
    let away = env.docs.with_file_name("docs-away");
    engine.rescan();
    std::thread::sleep(Duration::from_millis(3));
    std::fs::rename(&env.docs, &away).unwrap();
    assert!(engine.wait_idle(WAIT));
    let status = engine.status();
    assert_eq!(status.entries, before.entries);
    assert_eq!(status.content_indexed, before.content_indexed);
    assert_eq!(all(&engine, "capacitor"), ["design.md", "main.rs"]);

    // Plugged in again, it is what it was, and nothing is read again.
    std::fs::rename(&away, &env.docs).unwrap();
    engine.rescan();
    assert!(engine.wait_idle(WAIT));
    let status = engine.status();
    assert!(status.missing_roots.is_empty());
    assert_eq!(status.entries, before.entries);
    assert_eq!(status.files_read, before.files_read);
}

/// A folder that is the folder `to` under another name: a symbolic link,
/// or what Windows lets anybody make without asking, a junction.
fn link_folder(to: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(to, link).unwrap();
    #[cfg(windows)]
    {
        // The folders of these tests are spelled with `\\?\` in front,
        // which is not for the command line.
        let plain = |path: &Path| {
            let text = path.to_str().unwrap();
            text.strip_prefix(r"\\?\").unwrap_or(text).to_string()
        };
        let made = std::process::Command::new("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(plain(link))
            .arg(plain(to))
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }
}

/// The program as Scoop installs it: the folder it is in is a junction to
/// the folder of its version, and the folder of its settings and index in
/// there a junction to one that outlives the versions. The program knows
/// its index by the way it came, and the drive has it where it really is:
/// there it was indexed like anything else, and saving it was a change to
/// save it for, without end.
#[test]
fn an_index_behind_a_link_is_not_indexed_where_it_really_is() {
    let env = env();
    let drive = env.home.parent().unwrap().to_path_buf();
    let kept = drive.join("persist").join("anything-data");
    std::fs::create_dir_all(&kept).unwrap();
    let apps = drive.join("apps");
    std::fs::create_dir_all(apps.join("0.9.1")).unwrap();
    link_folder(&apps.join("0.9.1"), &apps.join("current"));
    link_folder(&kept, &apps.join("0.9.1").join("anything-data"));
    let paths = DataPaths::in_dir(&apps.join("current").join("anything-data"));
    let table_written = || {
        std::fs::metadata(kept.join("data").join("files.bin"))
            .and_then(|m| m.modified())
            .ok()
    };

    let engine = Arc::new(
        Engine::open(EngineOptions {
            paths: paths.clone(),
            ..options(&env, true)
        })
        .unwrap(),
    );
    engine.add_root(drive.to_str().unwrap()).unwrap();
    assert!(engine.wait_idle(WAIT));
    assert_ne!(engine.status().watch, WatchStatus::Off);
    // The index is not in the index, by either name.
    assert_eq!(all(&engine, "capacitor"), ["design.md", "main.rs"]);
    assert!(names(&engine, "files.bin", SearchMode::Names).is_empty());
    assert!(names(&engine, "config.json", SearchMode::Names).is_empty());
    let _watch = whole_folder_watch(&engine, &drive);

    // What the program writes for itself is no reason to save the table.
    let written = table_written().unwrap();
    std::fs::write(paths.data_dir.join("a-note-to-itself"), "noted").unwrap();
    std::fs::write(kept.join("a-setting.tmp"), "set").unwrap();
    let until = Instant::now() + Duration::from_millis(2500);
    while Instant::now() < until {
        assert!(table_written().is_none_or(|now| now == written));
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(!engine.status().busy);

    // A file on the drive is followed as ever, and saved once.
    std::fs::write(
        env.docs.join("notes").join("live.txt"),
        "streaming penguins",
    )
    .unwrap();
    wait_for("the new file to be read", || {
        all(&engine, "penguins") == ["live.txt"]
    });
    assert!(engine.wait_idle(WAIT));
    wait_for("the table to be saved", || {
        table_written().is_some_and(|now| now != written)
    });
    let written = table_written().unwrap();
    let until = Instant::now() + Duration::from_millis(2500);
    while Instant::now() < until {
        assert!(table_written().is_none_or(|now| now == written));
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(!engine.status().busy);
}
