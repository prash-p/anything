//! End-to-end tests of the command line tool. These run the real binary, so
//! document formats go through the extraction worker subprocess exactly as
//! they do in production.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_anything-cli");

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../anything-core/tests/fixtures")
}

struct Sandbox {
    _tmp: tempfile::TempDir,
    data: PathBuf,
    docs: PathBuf,
}

impl Sandbox {
    /// A scratch data directory plus a copy of the fixture documents.
    fn new() -> Sandbox {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let data = root.join("data");
        let docs = root.join("docs");
        std::fs::create_dir_all(docs.join("nested/deeper")).unwrap();
        for entry in std::fs::read_dir(fixtures()).unwrap() {
            let entry = entry.unwrap();
            // The scans have a folder and a test of their own.
            if entry.file_type().unwrap().is_file() {
                std::fs::copy(entry.path(), docs.join(entry.file_name())).unwrap();
            }
        }
        std::fs::write(
            docs.join("nested/deeper/Meeting Notes 2024.txt"),
            "Agenda\nDiscuss the walrus migration plan.\nAction items follow.\n",
        )
        .unwrap();
        Sandbox {
            _tmp: tmp,
            data,
            docs,
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(BIN)
            .arg("--data-dir")
            .arg(&self.data)
            .args(args)
            .output()
            .expect("failed to run anything-cli")
    }

    fn ok(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(
            output.status.success(),
            "anything-cli {args:?} failed ({}):\n{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        String::from_utf8(output.stdout).unwrap()
    }

    fn index(&self) -> String {
        self.ok(&["index", self.docs.to_str().unwrap()])
    }

    /// File names (without directory) found by a `--paths-only` search.
    fn names(&self, args: &[&str]) -> Vec<String> {
        let mut full = vec!["search", "--paths-only", "--limit", "0"];
        full.extend_from_slice(args);
        let output = self.run(&full);
        let code = output.status.code();
        assert!(
            code == Some(0) || code == Some(1),
            "search {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let mut names: Vec<String> = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| {
                Path::new(line)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }
}

#[test]
fn indexes_and_finds_every_document_format() {
    let sandbox = Sandbox::new();
    let summary = sandbox.index();
    assert!(summary.contains("files and folders indexed"), "{summary}");

    // One distinctive word per format, found through the worker subprocess.
    let cases: &[(&str, &[&str])] = &[
        (
            "marmalade",
            &["sample.doc", "sample.docx", "sample.odt", "sample.pdf"],
        ),
        ("platypus", &["sample.odp", "sample.ppt", "sample.pptx"]),
        (
            "sprocketwidget",
            &["sample.ods", "sample.xls", "sample.xlsx"],
        ),
        ("rtftokenfoo", &["sample.rtf"]),
        ("epubtokensecond", &["sample.epub"]),
        ("htmlbodytoken", &["page.html"]),
        ("latinonetoken", &["latin1.txt"]),
        ("sixteenle", &["utf16le.txt"]),
        ("sixteenbe", &["utf16be.txt"]),
        ("bomtoken", &["utf8bom.txt"]),
        ("東京都", &["sjis.txt"]),
        ("csvtokenbob", &["data.csv"]),
        ("jsontokenvalue", &["data.json"]),
        ("rustsourcetoken", &["main.rs"]),
        ("markdowntoken", &["notes.md"]),
        ("walrus", &["Meeting Notes 2024.txt"]),
    ];
    for (query, expected) in cases {
        assert_eq!(
            sandbox.names(&["--contents", query]),
            *expected,
            "query {query}"
        );
    }
}

#[test]
fn search_options() {
    let sandbox = Sandbox::new();
    sandbox.index();

    // Names only / contents only.
    assert_eq!(
        sandbox.names(&["--names", "meeting"]),
        ["Meeting Notes 2024.txt"]
    );
    assert!(sandbox.names(&["--names", "walrus"]).is_empty());
    assert!(sandbox.names(&["--contents", "meeting"]).is_empty());

    // Prefix matching and whole words.
    assert_eq!(sandbox.names(&["-c", "marmal"]).len(), 4);
    assert!(sandbox.names(&["-c", "-w", "marmal"]).is_empty());

    // Case sensitivity.
    assert_eq!(sandbox.names(&["-c", "-s", "Paddington"]).len(), 4);
    assert!(sandbox.names(&["-c", "-s", "paddington"]).is_empty());

    // Phrases: a shell-quoted argument is a phrase.
    assert_eq!(
        sandbox.names(&["-c", "walrus migration"]),
        ["Meeting Notes 2024.txt"]
    );
    assert_eq!(
        sandbox.names(&["-c", "migration", "walrus", "plan"]).len(),
        1
    );
    assert!(sandbox.names(&["-c", "migration walrus"]).is_empty());
    assert!(sandbox.names(&["-c", "\"migration walrus\""]).is_empty());

    // Filters, boolean operators, wildcards.
    assert_eq!(sandbox.names(&["ext:pdf"]), ["sample.pdf"]);
    assert_eq!(sandbox.names(&["marmalade", "ext:docx"]), ["sample.docx"]);
    assert_eq!(
        sandbox.names(&["-c", "--", "marmalade", "-ext:pdf", "-ext:doc"]),
        ["sample.docx", "sample.odt"]
    );
    assert_eq!(
        sandbox.names(&["-c", "marmalade", "!ext:pdf", "!ext:doc"]),
        ["sample.docx", "sample.odt"]
    );
    assert_eq!(
        sandbox.names(&["-c", "rtftokenfoo | epubtokenfirst"]),
        ["sample.epub", "sample.rtf"]
    );
    assert_eq!(
        sandbox.names(&["-n", "utf16*.txt"]),
        ["utf16be.txt", "utf16le.txt"]
    );
    assert_eq!(sandbox.names(&["type:folder"]), ["deeper", "nested"]);
    assert_eq!(
        sandbox.names(&["path:nested", "file:"]),
        ["Meeting Notes 2024.txt"]
    );

    // Regular expressions over contents.
    assert_eq!(
        sandbox.names(&["-c", "-e", r"csvtoken(alice|carol)"]),
        ["data.csv"]
    );

    // Mixed: one term in the name, the other in the text.
    assert_eq!(
        sandbox.names(&["notes", "walrus"]),
        ["Meeting Notes 2024.txt"]
    );
}

#[test]
fn a_quoted_argument_with_an_excluded_word_is_no_phrase() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let sandbox = Sandbox {
        _tmp: tmp,
        data: root.join("data"),
        docs: root.join("docs"),
    };
    std::fs::create_dir_all(&sandbox.docs).unwrap();
    for (name, text) in [
        ("a.txt", "renovation plan with invoice"),
        ("b.txt", "renovation of the kitchen"),
        ("renovation.txt", "nothing here"),
    ] {
        std::fs::write(sandbox.docs.join(name), text).unwrap();
    }
    sandbox.index();

    assert_eq!(
        sandbox.names(&["renovation"]),
        ["a.txt", "b.txt", "renovation.txt"]
    );
    assert_eq!(
        sandbox.names(&["--", "-invoice"]),
        ["b.txt", "renovation.txt"]
    );
    // The whole search in one argument, as one would type it in the window,
    // and word by word: the word anywhere, the excluded word nowhere.
    let both: &[&[&str]] = &[
        &["--", "renovation -invoice"],
        &["renovation !invoice"],
        &["--", "-invoice renovation"],
        &["--", "renovation", "-invoice"],
        &["renovation", "!invoice"],
        &["--", "renovation -invoice ext:txt"],
        &["--", "renovation -content:invoice"],
    ];
    for args in both {
        assert_eq!(sandbox.names(args), ["b.txt", "renovation.txt"], "{args:?}");
    }
    assert_eq!(
        sandbox.names(&["--", "content:renovation -invoice"]),
        ["b.txt"]
    );
    assert_eq!(
        sandbox.names(&["--", "name:renovation -plan"]),
        ["renovation.txt"]
    );
    // Words alone are still a phrase, and so is what is typed in quotes.
    assert_eq!(sandbox.names(&["renovation plan"]), ["a.txt"]);
    assert!(sandbox.names(&["plan renovation"]).is_empty());
    assert!(sandbox.names(&["--", "\"renovation -invoice\""]).is_empty());
}

#[test]
fn a_quoted_argument_with_alternatives_or_wildcards_is_no_phrase() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let sandbox = Sandbox {
        _tmp: tmp,
        data: root.join("data"),
        docs: root.join("docs"),
    };
    std::fs::create_dir_all(&sandbox.docs).unwrap();
    for (name, text) in [
        ("Budget 2026.txt", "figures for the year"),
        ("forecast.txt", "the budget of next year"),
        ("invoice 14.txt", "cabinets for the kitchen"),
        ("costs.csv", "kitchen renovation costs"),
        ("notes.md", "kitchen invoice paid"),
        ("IMG_4417.txt", "a picture"),
        ("IMG_4521.txt", "another picture"),
    ] {
        std::fs::write(sandbox.docs.join(name), text).unwrap();
    }
    sandbox.index();

    // Alternatives, in one argument as one would type them in the window
    // and word by word.
    let either: &[&[&str]] = &[
        &["budget OR invoice"],
        &["budget | invoice"],
        &["budget", "OR", "invoice"],
        &["budget", "|", "invoice"],
        &["bud* OR inv*"],
        &["bud*", "|", "inv*"],
    ];
    for args in either {
        assert_eq!(
            sandbox.names(args),
            [
                "Budget 2026.txt",
                "forecast.txt",
                "invoice 14.txt",
                "notes.md"
            ],
            "{args:?}"
        );
    }
    // A word or a filter, alone and with a word that all have to have.
    for args in [&["invoice | *.csv"], &["invoice OR ext:csv"]] {
        assert_eq!(
            sandbox.names(args),
            ["costs.csv", "invoice 14.txt", "notes.md"],
            "{args:?}"
        );
    }
    for args in [&["kitchen invoice | *.csv"], &["kitchen paid OR ext:csv"]] {
        let expected: &[&str] = if args[0].contains("paid") {
            &["costs.csv", "notes.md"]
        } else {
            &["costs.csv", "invoice 14.txt", "notes.md"]
        };
        assert_eq!(sandbox.names(args), expected, "{args:?}");
    }
    assert_eq!(sandbox.names(&["kitchen *.csv"]), ["costs.csv"]);
    // Wildcards: a word of the name or of the text, or the name without
    // its extension.
    assert_eq!(
        sandbox.names(&["b?dget"]),
        ["Budget 2026.txt", "forecast.txt"]
    );
    assert_eq!(sandbox.names(&["b?dget 2026"]), ["Budget 2026.txt"]);
    assert_eq!(sandbox.names(&["name:b?dget"]), ["Budget 2026.txt"]);
    assert_eq!(sandbox.names(&["kitchen ren*tion"]), ["costs.csv"]);
    assert_eq!(sandbox.names(&["IMG_44??"]), ["IMG_4417.txt"]);
    assert_eq!(sandbox.names(&["picture IMG_45??"]), ["IMG_4521.txt"]);
    // Words alone are still a phrase, a lowercase "or" is a word, and a
    // question is no wildcard.
    assert_eq!(sandbox.names(&["budget of next"]), ["forecast.txt"]);
    assert!(sandbox.names(&["budget or invoice"]).is_empty());
    assert!(sandbox.names(&["invoice kitchen?"]).is_empty());
    assert_eq!(sandbox.names(&["kitchen invoice paid?"]), ["notes.md"]);
}

#[test]
fn misspelt_words_find_their_neighbours() {
    let sandbox = Sandbox::new();
    sandbox.index();

    // Nothing contains "marmelade"; "marmalade" is one letter away.
    let output = sandbox.run(&["search", "--paths-only", "-c", "marmelade"]);
    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout).lines().count(), 4);
    let notes = String::from_utf8_lossy(&output.stderr);
    assert!(
        notes.contains("nothing found for \"marmelade\"; showing results for \"marmalade\""),
        "{notes}"
    );

    // Unless asked to take the words as typed.
    for exact in [
        &["search", "--exact", "marmelade"][..],
        &["search", "\"marmelade\""][..],
    ] {
        let output = sandbox.run(exact);
        assert_eq!(output.status.code(), Some(1));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("showing results"));
    }

    // File names are corrected too, and the other words keep applying.
    assert_eq!(
        sandbox.names(&["-n", "meetnig"]),
        ["Meeting Notes 2024.txt"]
    );
    assert_eq!(
        sandbox.names(&["meetnig", "walrus"]),
        ["Meeting Notes 2024.txt"]
    );
    assert!(sandbox.names(&["meetnig", "marmalade"]).is_empty());
}

#[test]
fn rare_spellings_get_a_suggestion() {
    let sandbox = Sandbox::new();
    for i in 0..24 {
        std::fs::write(
            sandbox.docs.join(format!("nested/letter-{i}.txt")),
            format!("Letter {i}: we will receive the parcel on Monday.\n"),
        )
        .unwrap();
    }
    std::fs::write(
        sandbox.docs.join("nested/hasty.txt"),
        "Did you recieve my letter?\n",
    )
    .unwrap();
    sandbox.index();

    // The misspelling exists once, so it is found as typed, and the common
    // spelling is offered.
    let output = sandbox.run(&["search", "--paths-only", "recieve"]);
    assert!(output.status.success());
    let found = String::from_utf8_lossy(&output.stdout);
    assert_eq!(found.lines().count(), 1, "{found}");
    assert!(found.trim_end().ends_with("hasty.txt"), "{found}");
    let notes = String::from_utf8_lossy(&output.stderr);
    assert!(
        notes.contains("did you mean: receive  (24 results)"),
        "{notes}"
    );

    // No suggestion for exact searches or for the common spelling.
    for args in [
        &["search", "--exact", "recieve"][..],
        &["search", "receive"][..],
    ] {
        let output = sandbox.run(args);
        assert!(output.status.success());
        let notes = String::from_utf8_lossy(&output.stderr);
        assert!(!notes.contains("did you mean"), "{notes}");
    }

    // Together with a word the misspelt file lacks nothing is found, so the
    // search is corrected right away.
    let output = sandbox.run(&["search", "--paths-only", "recieve", "parcel"]);
    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout).lines().count(), 24);
    let notes = String::from_utf8_lossy(&output.stderr);
    assert!(
        notes.contains("nothing found for \"recieve\"; showing results for \"receive\""),
        "{notes}"
    );
}

#[test]
fn output_formats() {
    let sandbox = Sandbox::new();
    sandbox.index();

    // Human readable output shows the matching line with its number.
    let text = sandbox.ok(&["search", "--color", "never", "-c", "walrus"]);
    assert!(text.contains("Meeting Notes 2024.txt"), "{text}");
    assert!(
        text.contains("  2: Discuss the walrus migration plan."),
        "{text}"
    );
    assert!(
        text.contains("1 result (0 by name, 1 by content)"),
        "{text}"
    );

    // Colors can be forced.
    let colored = sandbox.ok(&["search", "--color", "always", "-c", "walrus"]);
    assert!(colored.contains("\x1b["), "{colored:?}");

    // JSON lines.
    let json = sandbox.ok(&["search", "--json", "-c", "walrus"]);
    let value: serde_json::Value = serde_json::from_str(json.lines().next().unwrap()).unwrap();
    assert_eq!(value["name"], "Meeting Notes 2024.txt");
    assert_eq!(value["folder"], false);
    assert_eq!(value["content_match"], true);
    assert_eq!(value["name_match"], false);
    assert_eq!(value["lines"][0]["line"], 2);
    assert_eq!(value["size"], 63);
    assert!(value["path"]
        .as_str()
        .unwrap()
        .ends_with("Meeting Notes 2024.txt"));

    // --limit and --sort.
    let limited = sandbox.ok(&["search", "-p", "-l", "2", "--sort", "name", "sample"]);
    let names: Vec<&str> = limited.lines().collect();
    assert_eq!(names.len(), 2);
    assert!(
        names[0].ends_with("sample.doc") && names[1].ends_with("sample.docx"),
        "{names:?}"
    );
    let reversed = sandbox.ok(&["search", "-p", "-l", "1", "--sort", "name", "-r", "sample"]);
    assert!(reversed.trim_end().ends_with("sample.xlsx"), "{reversed}");

    // No results: exit code 1.
    let none = sandbox.run(&["search", "nosuchthinganywhere"]);
    assert_eq!(none.status.code(), Some(1));
}

#[test]
fn incremental_reindex_and_roots() {
    let sandbox = Sandbox::new();
    sandbox.index();

    let status = sandbox.ok(&["status"]);
    assert!(status.contains(sandbox.docs.to_str().unwrap()), "{status}");
    assert!(status.contains("without text"), "{status}");
    assert_eq!(
        sandbox.ok(&["roots"]).trim(),
        sandbox.docs.to_str().unwrap()
    );

    // Changes on disk are picked up by the next `index` run.
    std::fs::remove_file(sandbox.docs.join("sample.pdf")).unwrap();
    std::fs::write(sandbox.docs.join("fresh.txt"), "a brand new capybara file").unwrap();
    std::fs::write(
        sandbox.docs.join("nested/deeper/Meeting Notes 2024.txt"),
        "Rewritten: the walrus was replaced by an ocelot. Longer than before.",
    )
    .unwrap();
    sandbox.ok(&["index"]);
    assert_eq!(sandbox.names(&["-c", "capybara"]), ["fresh.txt"]);
    assert_eq!(sandbox.names(&["-c", "ocelot"]), ["Meeting Notes 2024.txt"]);
    assert!(sandbox.names(&["-c", "migration"]).is_empty());
    assert_eq!(
        sandbox.names(&["-c", "marmalade"]),
        ["sample.doc", "sample.docx", "sample.odt"]
    );

    // Removing the root empties the index.
    sandbox.ok(&["roots", "remove", sandbox.docs.to_str().unwrap()]);
    assert_eq!(sandbox.ok(&["roots"]).trim(), "");
    let after = sandbox.run(&["search", "marmalade"]);
    assert_ne!(after.status.code(), Some(0));
}

#[test]
fn folders_are_left_out_and_indexed_again() {
    let sandbox = Sandbox::new();
    sandbox.index();
    assert_eq!(sandbox.names(&["walrus"]), ["Meeting Notes 2024.txt"]);
    assert_eq!(sandbox.ok(&["exclude"]).trim(), "");

    // One folder is left out, with what is in it.
    let nested = sandbox.docs.join("nested");
    let nested = nested.to_str().unwrap();
    let output = sandbox.run(&["exclude", "add", nested]);
    assert!(output.status.success());
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(said.contains(&format!("leaving out {nested}")), "{said}");
    assert_eq!(sandbox.ok(&["exclude"]).trim(), nested);
    assert_eq!(sandbox.names(&["walrus"]), Vec::<String>::new());
    assert_eq!(sandbox.names(&["-n", "deeper"]), Vec::<String>::new());
    assert!(!sandbox.names(&["marmalade"]).is_empty());
    let status = sandbox.ok(&["status"]);
    assert!(
        status.contains(&format!("Left out:       {nested}")),
        "{status}"
    );
    // It stays out when the index is brought up to date.
    sandbox.index();
    assert_eq!(sandbox.names(&["walrus"]), Vec::<String>::new());

    // What cannot be left out, and what is not left out, is said.
    let docs = sandbox.docs.to_str().unwrap();
    let indexed = sandbox.run(&["exclude", "add", docs]);
    assert_eq!(indexed.status.code(), Some(2));
    let said = String::from_utf8_lossy(&indexed.stderr);
    assert!(said.contains("is an indexed folder"), "{said}");
    let not_there = sandbox.run(&["exclude", "remove", docs]);
    assert_eq!(not_there.status.code(), Some(2));
    let said = String::from_utf8_lossy(&not_there.stderr);
    assert!(said.contains("is not left out"), "{said}");
    assert_eq!(sandbox.ok(&["exclude"]).trim(), nested);

    // Taken off the list, it is indexed again.
    sandbox.ok(&["exclude", "remove", nested]);
    assert_eq!(sandbox.ok(&["exclude"]).trim(), "");
    assert_eq!(sandbox.names(&["walrus"]), ["Meeting Notes 2024.txt"]);
}

#[test]
fn a_folder_is_left_out_from_the_start() {
    let sandbox = Sandbox::new();
    let nested = sandbox.docs.join("nested");
    let nested = nested.to_str().unwrap();
    let output = sandbox.run(&["index", sandbox.docs.to_str().unwrap(), "--exclude", nested]);
    assert!(output.status.success());
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(said.contains(&format!("leaving out {nested}")), "{said}");
    assert_eq!(sandbox.ok(&["exclude"]).trim(), nested);
    assert_eq!(sandbox.names(&["walrus"]), Vec::<String>::new());
    assert!(!sandbox.names(&["marmalade"]).is_empty());
}

#[test]
fn names_only_index_skips_contents() {
    let sandbox = Sandbox::new();
    sandbox.ok(&["index", "--names-only", sandbox.docs.to_str().unwrap()]);
    assert_eq!(sandbox.names(&["sample.pdf"]), ["sample.pdf"]);
    assert!(sandbox.names(&["marmalade"]).is_empty());
}

/// Files that cloud storage keeps online: what the engine does with them
/// has tests of its own, with a cloud to go with them; here, the command.
#[test]
fn reading_online_files_is_turned_on_and_off() {
    let sandbox = Sandbox::new();
    sandbox.index();
    let shown = sandbox.ok(&["cloud"]);
    assert!(
        shown.contains("Reading files that are kept online: off"),
        "{shown}"
    );
    assert!(shown.contains("cloud on"), "{shown}");
    assert!(!sandbox.ok(&["status"]).contains("Online files"));

    sandbox.ok(&["cloud", "on", "--max-size", "20"]);
    let shown = sandbox.ok(&["cloud"]);
    assert!(
        shown.contains("Reading files that are kept online: on"),
        "{shown}"
    );
    assert!(shown.contains("up to 20 MB each"), "{shown}");
    let status = sandbox.ok(&["status"]);
    assert!(status.contains("Online files:"), "{status}");
    // Nothing here is kept online, and everything is found as before.
    assert_eq!(sandbox.names(&["marmalade", "ext:docx"]), ["sample.docx"]);
    let json = sandbox.ok(&["search", "--json", "walrus"]);
    assert!(json.contains(r#""online":false"#), "{json}");

    let none = sandbox.run(&["cloud", "on", "--max-size", "0"]);
    assert_eq!(none.status.code(), Some(2));

    sandbox.ok(&["cloud", "off"]);
    let shown = sandbox.ok(&["cloud"]);
    assert!(
        shown.contains("Reading files that are kept online: off"),
        "{shown}"
    );
    // The size is remembered for the next time.
    sandbox.ok(&["cloud", "on"]);
    assert!(sandbox.ok(&["cloud"]).contains("up to 20 MB each"));
}

#[test]
fn helpful_errors() {
    let sandbox = Sandbox::new();
    // Nothing indexed yet.
    let search = sandbox.run(&["search", "anything"]);
    assert_eq!(search.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&search.stderr).contains("index <folder>"));

    let index = sandbox.run(&["index"]);
    assert_eq!(index.status.code(), Some(2));

    let missing = sandbox.run(&["index", "/definitely/not/a/real/folder"]);
    assert_eq!(missing.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("cannot add"));
}

#[test]
fn extract_and_syntax() {
    let sandbox = Sandbox::new();
    let pdf = sandbox.docs.join("sample.pdf");
    let text = sandbox.ok(&["extract", pdf.to_str().unwrap()]);
    assert!(text.contains("Quarterly Zebrafish Report"), "{text}");

    let short = sandbox.ok(&["extract", "--max-bytes", "9", pdf.to_str().unwrap()]);
    assert_eq!(short.trim(), "Quarterly");

    let binary = sandbox.run(&["extract", sandbox.docs.join("binary.txt").to_str().unwrap()]);
    assert_eq!(binary.status.code(), Some(2));

    assert!(sandbox.ok(&["syntax"]).contains("ext:pdf"));
}

/// Scanned documents and pictures, read by whatever recogniser this
/// computer has, through the worker subprocess.
#[test]
fn scans_and_pictures_are_read() {
    let sandbox = Sandbox::new();
    for name in ["scan.pdf", "mixed.pdf", "note.png", "fax.tif", "photo.jpg"] {
        std::fs::copy(fixtures().join("ocr").join(name), sandbox.docs.join(name)).unwrap();
    }
    let scan = sandbox.docs.join("scan.pdf");
    let scan = scan.to_str().unwrap();

    // Left for later on request: the typed page is found, the scans wait.
    let summary = sandbox.ok(&["index", "--no-ocr", sandbox.docs.to_str().unwrap()]);
    assert!(
        summary.contains("5 scanned documents and pictures wait for text recognition"),
        "{summary}"
    );
    assert_eq!(sandbox.names(&["-c", "albatross"]), ["mixed.pdf"]);
    assert_eq!(sandbox.names(&["-c", "zanzibar"]), [] as [&str; 0]);
    let unread = sandbox.ok(&["extract", "--no-ocr", scan]);
    assert_eq!(unread.trim_matches(|c: char| c.is_whitespace()), "");

    if anything_core::ocr::Recognizer::detect().is_none() {
        eprintln!("skipped: no text recognition on this computer");
        let summary = sandbox.ok(&["index"]);
        assert!(summary.contains("no text recognition found"), "{summary}");
        let status = sandbox.ok(&["status"]);
        assert!(status.contains("no text recognition found"), "{status}");
        return;
    }

    let summary = sandbox.ok(&["index"]);
    // Two pages of the scan, one of the mixed document, the note, two
    // sheets of the fax, and the photograph.
    assert!(
        summary.contains("text recognised on 7 pages with "),
        "{summary}"
    );
    assert!(!summary.contains("wait for text recognition"), "{summary}");
    assert_eq!(sandbox.names(&["-c", "zanzibar"]), ["scan.pdf"]);
    assert_eq!(sandbox.names(&["-c", "reykjavik"]), ["mixed.pdf"]);
    assert_eq!(sandbox.names(&["-c", "walrus exhibition"]), ["note.png"]);
    assert_eq!(sandbox.names(&["-c", "harbour master"]), ["fax.tif"]);

    // Matches in documents with pages say which page they are on.
    let text = sandbox.ok(&["search", "--color", "never", "-c", "lighthouse keeper"]);
    assert!(text.contains("scan.pdf"), "{text}");
    assert!(text.contains("  p. 2: "), "{text}");
    let json = sandbox.ok(&["search", "--json", "-c", "lighthouse keeper"]);
    let value: serde_json::Value = serde_json::from_str(json.lines().next().unwrap()).unwrap();
    assert_eq!(value["name"], "scan.pdf");
    assert_eq!(value["lines"][0]["page"], 2);
    let json = sandbox.ok(&["search", "--json", "-c", "harbour master"]);
    let value: serde_json::Value = serde_json::from_str(json.lines().next().unwrap()).unwrap();
    assert_eq!(value["lines"][0]["page"], 2);
    // Other files keep their line numbers.
    let json = sandbox.ok(&["search", "--json", "-c", "walrus migration"]);
    let value: serde_json::Value = serde_json::from_str(json.lines().next().unwrap()).unwrap();
    assert_eq!(value["lines"][0]["line"], 2);
    assert!(value["lines"][0].get("page").is_none(), "{value}");

    // A second run has nothing left to read.
    let summary = sandbox.ok(&["index"]);
    assert!(!summary.contains("text recognised"), "{summary}");

    let status = sandbox.ok(&["status"]);
    assert!(status.contains("Scans:          read with "), "{status}");
    assert!(!status.contains("pictures waiting"), "{status}");

    // One file at a time, pages apart as `pdftotext` has them.
    let output = sandbox.run(&["extract", scan]);
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let pages: Vec<&str> = text.split('\u{c}').collect();
    assert_eq!(pages.len(), 2, "{text}");
    assert!(pages[0].contains("Zanzibar"), "{text}");
    assert!(pages[1].contains("lighthouse keeper"), "{text}");
    let notes = String::from_utf8_lossy(&output.stderr);
    assert!(notes.contains("2 scanned pages read with "), "{notes}");
    let note = sandbox.docs.join("note.png");
    let text = sandbox.ok(&["extract", note.to_str().unwrap()]);
    assert!(text.contains("walrus exhibition"), "{text}");
}
