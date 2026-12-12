//! End-to-end tests of the engine: scanning, content indexing, incremental
//! updates, persistence and live watching.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use anything_core::config::DataPaths;
use anything_core::engine::{Engine, EngineOptions, FileTables, Recognition, WatchStatus};
use anything_core::query::{SearchMode, SearchOptions};
use anything_core::search::{SearchRequest, SearchResults};
use anything_core::table::ContentState;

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
