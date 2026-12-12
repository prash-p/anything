//! `anything-cli` — command line front end of the Anything desktop search.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anstyle::{AnsiColor, Style};
use clap::{ArgAction, Args, Parser, Subcommand, ValueEnum};

use anything_core::config::{path_is_within, Config, DataPaths};
use anything_core::engine::{Engine, EngineOptions, FileTables, Recognition, Status};
use anything_core::extract::{extract_document, ExtractError, ExtractOptions};
use anything_core::filetypes::{content_kind_for_name, is_ocr_image_name, ContentKind};
use anything_core::ntfs::FileTableUse;
use anything_core::ocr::{self, Recognizer};
use anything_core::query::{SearchMode, SearchOptions};
use anything_core::search::{highlight_name, SearchRequest, SortKey};
use anything_core::table::EntryInfo;
use anything_core::text::{format_count, format_size};
use anything_core::textmatch::match_lines;

#[derive(Parser)]
#[command(
    name = "anything-cli",
    version,
    about = "Find files by name and by content, instantly.",
    after_help = "Run `anything-cli syntax` for the search syntax."
)]
struct Cli {
    /// Keep configuration and index in DIR instead of the default location
    #[arg(long, global = true, value_name = "DIR")]
    data_dir: Option<PathBuf>,

    /// Print diagnostic messages (repeat for more)
    #[arg(short, long, global = true, action = ArgAction::Count)]
    verbose: u8,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Add folders to the index (if given) and bring the index up to date
    Index {
        /// Folders to add
        paths: Vec<String>,
        /// Leave this folder out, with everything in it (may be repeated);
        /// `anything-cli exclude` shows and changes the list afterwards
        #[arg(long, value_name = "FOLDER")]
        exclude: Vec<String>,
        /// Index file names only, not contents
        #[arg(long)]
        names_only: bool,
        /// Leave scanned documents and pictures for later: do not run
        /// text recognition now
        #[arg(long)]
        no_ocr: bool,
    },
    /// Search the index
    Search(SearchArgs),
    /// Show what is indexed
    Status,
    /// List the indexed folders, or add/remove one
    Roots {
        #[command(subcommand)]
        action: Option<RootsAction>,
    },
    /// List the folders that are left out of the index, or add/remove some
    Exclude {
        #[command(subcommand)]
        action: Option<ExcludeAction>,
    },
    /// Show what is done about files that cloud storage keeps online, or
    /// have their contents read: each is fetched once, read, and given
    /// back to the cloud
    Cloud {
        #[command(subcommand)]
        action: Option<CloudAction>,
    },
    /// Keep the index up to date until interrupted (Ctrl-C)
    Watch,
    /// Print the text Anything extracts from a file
    Extract {
        file: PathBuf,
        /// Maximum number of bytes of text to print
        #[arg(long, default_value_t = 16 << 20)]
        max_bytes: usize,
        /// Do not read scanned pages and pictures (text recognition)
        #[arg(long)]
        no_ocr: bool,
    },
    /// Describe the search syntax
    Syntax,
}

#[derive(Subcommand)]
enum RootsAction {
    /// Add a folder
    Add { path: String },
    /// Remove a folder and everything indexed under it
    Remove { path: String },
}

#[derive(Subcommand)]
enum CloudAction {
    /// Read the contents of files that are kept online (OneDrive, Google
    /// Drive, iCloud Drive, Dropbox…), now and from now on: one file at a
    /// time is fetched, read, and given back, so that it takes up no
    /// space on this computer afterwards. This uses the internet
    /// connection.
    On {
        /// Leave files larger than this online (they are still found by
        /// name)
        #[arg(long, value_name = "MB")]
        max_size: Option<u64>,
    },
    /// Fetch nothing any more. What was read stays searchable.
    Off,
}

#[derive(Subcommand)]
enum ExcludeAction {
    /// Leave folders out: nothing in them is indexed, so nothing in them
    /// is found
    Add {
        #[arg(required = true, value_name = "FOLDER")]
        paths: Vec<String>,
    },
    /// Index folders again that were left out
    Remove {
        #[arg(required = true, value_name = "FOLDER")]
        paths: Vec<String>,
    },
}

#[derive(Copy, Clone, ValueEnum)]
enum SortArg {
    Relevance,
    Name,
    Path,
    Size,
    Modified,
    Type,
}

#[derive(Copy, Clone, PartialEq, ValueEnum)]
enum ColorArg {
    Auto,
    Always,
    Never,
}

#[derive(Args)]
struct SearchArgs {
    /// Search terms; several arguments are combined with AND
    ///
    /// An argument of several words — quoted in the shell — is searched for
    /// as a phrase, unless it uses search syntax itself: quotes, a filter
    /// such as `ext:pdf`, `|` or `OR`, an excluded word (`-draft`, `!draft`)
    /// or a wildcard (`rep*t`, `b?dget`).
    #[arg(required = true)]
    query: Vec<String>,

    /// Match file names and paths only
    #[arg(short = 'n', long, conflicts_with = "contents")]
    names: bool,

    /// Match file contents only
    #[arg(short = 'c', long)]
    contents: bool,

    /// Match upper/lower case exactly
    #[arg(short = 's', long)]
    case_sensitive: bool,

    /// Match whole words only
    #[arg(short = 'w', long)]
    word: bool,

    /// Treat the query as one regular expression
    #[arg(short = 'e', long)]
    regex: bool,

    /// Search for the words exactly as typed: do not try similar words when
    /// nothing is found
    #[arg(short = 'x', long)]
    exact: bool,

    /// Maximum number of results (0 = no limit)
    #[arg(short = 'l', long, default_value_t = 50, value_name = "N")]
    limit: usize,

    /// Result order
    #[arg(long, value_enum, default_value_t = SortArg::Relevance)]
    sort: SortArg,

    /// Reverse the order
    #[arg(short, long)]
    reverse: bool,

    /// Matching lines shown per file (0 = none)
    #[arg(short = 'm', long, default_value_t = 3, value_name = "N")]
    max_lines: usize,

    /// Print only the paths
    #[arg(short = 'p', long)]
    paths_only: bool,

    /// Print one JSON object per result
    #[arg(long, conflicts_with = "paths_only")]
    json: bool,

    /// Colored output
    #[arg(long, value_enum, default_value_t = ColorArg::Auto, value_name = "WHEN")]
    color: ColorArg,
}

const SYNTAX: &str = "\
SEARCH SYNTAX

  report 2023            both terms, anywhere in the name, folder or text
  \"annual report\"        exact phrase
  budget | forecast      either term (also: budget OR forecast); a filter
                         can be an alternative too: invoice | ext:xlsx
  report -draft          exclude a term (also: !draft); on the command line
                         write `--` first: anything-cli search -- report -draft
  rep*t  b?dget  *.pdf   wildcards: * any characters, ? one character;
                         matched against a whole word or a whole file name
  src/main               a term with a path separator matches the full path

FILTERS

  ext:pdf  ext:doc;docx          file extension(s)
  type:document                  kind: folder, document, pdf, spreadsheet,
                                 presentation, text, code, image, audio,
                                 video, archive, executable, ebook
  name:invoice                   file name only
  path:projects   in:projects    anywhere in the full path
  content:invoice text:invoice   file contents only
  regex:^IMG_\\d+                 regular expression
  folder:  file:                 only folders / only files
  size:>10mb  size:1kb..5mb      size (also: empty, tiny, small, medium,
                                 large, huge, gigantic)
  modified:today  dm:7d          modification date: today, yesterday,
  modified:2024-03               thisweek, lastmonth, 3d, 2w, 6m, 1y,
  modified:2024-01..2024-06      a date, or a range with ..  <  >

Words match by prefix while you type: `repo` finds `report`. Use quotes or
--word for exact words. Matching ignores case and accents unless
--case-sensitive is given.

A search that finds nothing is tried again with misspelt words replaced by
similar words that occur in your files: `recieve` finds `receive`, and a note
says so. Words in quotes are never replaced, and --exact switches this off.
";

fn main() -> ExitCode {
    // Must come first: the same executable serves as the helper that
    // reads the file table of a drive, and as extraction worker.
    anything_core::ntfs::run_if_helper();
    anything_core::worker::run_if_worker();

    let cli = Cli::parse();
    let level = match cli.verbose {
        0 => log::LevelFilter::Warn,
        1 => log::LevelFilter::Info,
        _ => log::LevelFilter::Debug,
    };
    anything_core::logging::init(level, None, true);

    let paths = match &cli.data_dir {
        Some(dir) => DataPaths::in_dir(dir),
        None => DataPaths::default_locations(),
    };
    let result = match cli.command {
        Command::Index {
            paths: roots,
            exclude,
            names_only,
            no_ocr,
        } => cmd_index(paths, roots, exclude, names_only, no_ocr),
        Command::Search(args) => cmd_search(paths, args),
        Command::Status => cmd_status(paths),
        Command::Roots { action } => cmd_roots(paths, action),
        Command::Exclude { action } => cmd_exclude(paths, action),
        Command::Cloud { action } => cmd_cloud(paths, action),
        Command::Watch => cmd_watch(paths),
        Command::Extract {
            file,
            max_bytes,
            no_ocr,
        } => cmd_extract(&paths, &file, max_bytes, no_ocr),
        Command::Syntax => {
            print!("{SYNTAX}");
            Ok(ExitCode::SUCCESS)
        }
    };
    match result {
        Ok(code) => code,
        Err(message) => {
            eprintln!("anything-cli: {message}");
            ExitCode::from(2)
        }
    }
}

type CmdResult = Result<ExitCode, String>;

fn open(paths: DataPaths, read_only: bool, live: bool) -> Result<Engine, String> {
    open_with(paths, read_only, live, Recognition::Detect)
}

fn open_with(
    paths: DataPaths,
    read_only: bool,
    live: bool,
    recognition: Recognition,
) -> Result<Engine, String> {
    Engine::open(EngineOptions {
        paths,
        read_only,
        worker_exe: std::env::current_exe().ok(),
        live,
        recognition,
        // Read when this is run by an administrator; a command never asks
        // to become one.
        file_tables: FileTables::System { helper: None },
        online_files: anything_core::engine::OnlineFiles::System,
    })
    .map_err(|e| format!("cannot open the index: {e}"))
}

const OWNED_ELSEWHERE: &str = "the index is in use by another running instance of Anything, \
                               which keeps it up to date; change folders there";

// ---------------------------------------------------------------------------
// index / watch
// ---------------------------------------------------------------------------

fn progress_line(status: &Status) -> String {
    let mut parts = Vec::new();
    if let Some(root) = &status.scanning {
        parts.push(format!(
            "{} {root} ({} entries)",
            if status.scanning_cloud {
                "listing cloud folders in"
            } else {
                "scanning"
            },
            format_count(status.scanned_entries)
        ));
    }
    let total = status.content_pending + status.content_indexed + status.content_failed;
    if status.content_pending > 0 {
        let done = total - status.content_pending;
        let mut text = format!(
            "reading contents {}/{}",
            format_count(done as u64),
            format_count(total as u64)
        );
        if let Some(file) = &status.current_file {
            text.push_str(&format!(" · {file}"));
        }
        parts.push(text);
    }
    if status.ocr.reading {
        let mut text = format!(
            "recognising text, {} to go",
            format_count(status.ocr.waiting as u64)
        );
        if let Some((name, page, pages)) = &status.ocr.current {
            text.push_str(&format!(" · {name}"));
            if *pages > 1 {
                text.push_str(&format!(" (page {page} of {pages})"));
            }
        }
        parts.push(text);
    }
    if status.online.reading {
        let mut text = format!(
            "fetching files kept online, {} to go",
            format_count(online_to_go(status) as u64)
        );
        if let Some(name) = &status.online.current {
            text.push_str(&format!(" · {name}"));
        }
        parts.push(text);
    }
    if parts.is_empty() {
        parts.push(format!("{} entries", format_count(status.entries as u64)));
    }
    parts.join(" · ")
}

/// Files kept online that are going to be fetched.
fn online_to_go(status: &Status) -> usize {
    let online = &status.online;
    let scans = if status.ocr.enabled && status.ocr.reader.is_some() {
        online.scans
    } else {
        0
    };
    (online.unread + scans).saturating_sub(online.too_large)
}

/// What became of the files that are kept online, and what is left.
fn print_online_summary(status: &Status, config: &Config) {
    let online = &status.online;
    if online.files_read > 0 {
        println!(
            "{} files that are kept online were fetched ({}){}",
            format_count(online.files_read),
            format_size(online.bytes_read),
            // A mount has nothing to be given back to.
            if cfg!(target_os = "linux") {
                " and read"
            } else {
                ", read, and given back"
            }
        );
    }
    if let Some(problem) = &online.problem {
        println!("warning: {problem}");
    }
    let unread = online.unread + online.scans;
    if unread == 0 {
        return;
    }
    let files = format!("{} files that are kept online", format_count(unread as u64));
    if !config.index_contents {
        // Nothing is read: nothing to say about these in particular.
    } else if !online.enabled {
        println!("{files} are found by name only; `anything-cli cloud on` has their contents read");
    } else {
        if online.too_large > 0 {
            println!(
                "{} files that are kept online are larger than {} MB and found by name only \
                 (see `anything-cli cloud on --max-size`)",
                format_count(online.too_large as u64),
                config.cloud_max_file_size_mb
            );
        }
        let rest = unread - online.too_large.min(unread);
        let to_go = online_to_go(status).min(rest);
        if rest > to_go {
            println!(
                "{} scanned documents and pictures that are kept online wait for text \
                 recognition",
                format_count((rest - to_go) as u64)
            );
        }
        if to_go > 0 {
            println!(
                "{} files that are kept online are still to be read; run `anything-cli \
                 index` to go on",
                format_count(to_go as u64)
            );
        }
    }
}

/// Show progress until the engine is idle or `stop` is set.
fn follow_progress(engine: &Engine, stop: &AtomicBool) {
    let tty = std::io::stderr().is_terminal();
    let mut last_line = String::new();
    let mut last_print = Instant::now();
    loop {
        let idle = engine.wait_idle(Some(Duration::from_millis(150)));
        if idle || stop.load(Ordering::Relaxed) {
            break;
        }
        let mut line = progress_line(&engine.status());
        if tty {
            let width = 100;
            if line.chars().count() > width {
                line = line.chars().take(width - 1).collect::<String>() + "…";
            }
            if line != last_line {
                eprint!("\r\x1b[2K{line}");
                let _ = std::io::stderr().flush();
                last_line = line;
            }
        } else if last_print.elapsed() >= Duration::from_secs(5) {
            eprintln!("{line}");
            last_print = Instant::now();
        }
    }
    if tty && !last_line.is_empty() {
        eprint!("\r\x1b[2K");
        let _ = std::io::stderr().flush();
    }
}

/// `ocr_skipped`: text recognition was left out of this run on request.
fn print_summary(status: &Status, config: &Config, ocr_skipped: bool) {
    println!(
        "{} files and folders indexed; contents of {} files searchable",
        format_count(status.entries as u64),
        format_count(status.content_indexed as u64),
    );
    if status.content_failed > 0 {
        println!(
            "{} files have no extractable text (encrypted or damaged documents, binary data, scans without legible writing)",
            format_count(status.content_failed as u64)
        );
    }
    if status.ocr.pages_read > 0 {
        println!(
            "text recognised on {} pages{}",
            format_count(status.ocr.pages_read),
            status
                .ocr
                .reader
                .as_ref()
                .map(|reader| format!(" with {reader}"))
                .unwrap_or_default()
        );
    }
    if status.ocr.waiting > 0 {
        let waiting = format!(
            "{} scanned documents and pictures",
            format_count(status.ocr.waiting as u64)
        );
        if !status.ocr.enabled {
            println!("{waiting} are not read: text recognition is turned off");
        } else if status.ocr.reader.is_none() && !ocr_skipped {
            println!(
                "{waiting} cannot be read: no text recognition found. {}",
                ocr::how_to_get_one()
            );
        } else {
            println!("{waiting} wait for text recognition; run `anything-cli index` to read them");
        }
    }
    print_online_summary(status, config);
    match &status.file_table {
        FileTableUse::Off => {}
        FileTableUse::Used => println!("the list of files came from the file table of the drive"),
        FileTableUse::Unavailable(why) => {
            println!("the folders were gone through one by one: {why}")
        }
    }
    for root in &status.missing_roots {
        println!("warning: folder not available, keeping its previous index: {root}");
    }
}

fn install_interrupt_flag() -> Arc<AtomicBool> {
    let flag = Arc::new(AtomicBool::new(false));
    let handler_flag = flag.clone();
    let _ = ctrlc::set_handler(move || {
        if handler_flag.swap(true, Ordering::SeqCst) {
            // Second Ctrl-C: give up waiting.
            std::process::exit(130);
        }
    });
    flag
}

fn cmd_index(
    paths: DataPaths,
    roots: Vec<String>,
    exclude: Vec<String>,
    names_only: bool,
    no_ocr: bool,
) -> CmdResult {
    let recognition = if no_ocr {
        Recognition::Off
    } else {
        Recognition::Detect
    };
    let engine = open_with(paths, false, false, recognition)?;
    if engine.is_read_only() {
        return Err(OWNED_ELSEWHERE.into());
    }
    if names_only {
        let mut config = engine.config();
        config.index_contents = false;
        engine.set_config(config).map_err(|e| e.to_string())?;
    }
    for root in &roots {
        let added = engine
            .add_root(root)
            .map_err(|e| format!("cannot add {root}: {e}"))?;
        eprintln!("indexing {added}");
    }
    for folder in &exclude {
        let left_out = engine
            .exclude_folder(folder)
            .map_err(|e| format!("cannot leave out {folder}: {e}"))?;
        eprintln!("leaving out {left_out}");
    }
    if engine.config().roots.is_empty() {
        return Err(
            "nothing to index: give at least one folder, e.g. `anything-cli index ~/Documents`"
                .into(),
        );
    }
    let started = Instant::now();
    let interrupted = install_interrupt_flag();
    follow_progress(&engine, &interrupted);
    let was_interrupted = interrupted.load(Ordering::Relaxed);
    engine.shutdown();
    let status = engine.status();
    if was_interrupted {
        println!("interrupted; progress so far is saved");
    }
    print_summary(&status, &engine.config(), no_ocr);
    println!("done in {:.1} s", started.elapsed().as_secs_f64());
    Ok(if was_interrupted {
        ExitCode::from(130)
    } else {
        ExitCode::SUCCESS
    })
}

fn cmd_watch(paths: DataPaths) -> CmdResult {
    let engine = open(paths, false, true)?;
    if engine.is_read_only() {
        return Err(OWNED_ELSEWHERE.into());
    }
    if engine.config().roots.is_empty() {
        return Err("no folders are indexed yet; run `anything-cli index <folder>` first".into());
    }
    let interrupted = install_interrupt_flag();
    eprintln!(
        "watching {} folder(s); press Ctrl-C to stop",
        engine.config().roots.len()
    );
    while !interrupted.load(Ordering::Relaxed) {
        follow_progress(&engine, &interrupted);
        std::thread::sleep(Duration::from_millis(200));
    }
    engine.shutdown();
    print_summary(&engine.status(), &engine.config(), false);
    Ok(ExitCode::SUCCESS)
}

// ---------------------------------------------------------------------------
// status / roots
// ---------------------------------------------------------------------------

fn cmd_status(paths: DataPaths) -> CmdResult {
    let config_file = paths.config_file.clone();
    let data_dir = paths.data_dir.clone();
    let engine = open(paths, true, false)?;
    let status = engine.status();
    let config = engine.config();
    println!("Configuration:  {}", config_file.display());
    println!("Index:          {}", data_dir.display());
    if config.roots.is_empty() {
        println!("Folders:        (none — run `anything-cli index <folder>`)");
    }
    for (i, root) in config.roots.iter().enumerate() {
        let label = if i == 0 { "Folders:" } else { "" };
        println!("{label:<15} {root}");
    }
    for (i, folder) in config.excluded_folders.iter().enumerate() {
        let label = if i == 0 { "Left out:" } else { "" };
        println!("{label:<15} {folder}");
    }
    println!(
        "Entries:        {} files and folders",
        format_count(status.entries as u64)
    );
    println!(
        "Contents:       {} files indexed, {} waiting, {} without text",
        format_count(status.content_indexed as u64),
        format_count(status.content_pending as u64),
        format_count(status.content_failed as u64),
    );
    let waiting = if status.ocr.waiting > 0 {
        format!(
            "; {} scanned documents and pictures waiting",
            format_count(status.ocr.waiting as u64)
        )
    } else {
        String::new()
    };
    if !(config.index_contents && config.ocr) {
        println!("Scans:          text recognition is turned off{waiting}");
    } else {
        match Recognizer::detect() {
            Some(recognizer) => println!(
                "Scans:          read with {}{waiting}",
                recognizer.describe(&recognizer.languages(&config.ocr_languages))
            ),
            None => println!(
                "Scans:          no text recognition found{waiting}\n                {}",
                ocr::how_to_get_one()
            ),
        }
    }
    if status.online.files > 0 || config.cloud_read {
        println!("Online files:   {}", online_line(&status, &config));
    }
    println!("Index size:     {}", format_size(status.index_bytes));
    if let Some(error) = &status.index_error {
        println!("Index problem:  cannot be written at the moment ({error})");
    }
    Ok(ExitCode::SUCCESS)
}

/// One line on the files that cloud storage keeps online.
fn online_line(status: &Status, config: &Config) -> String {
    let online = &status.online;
    let unread = online.unread + online.scans;
    let mut line = if online.files == 0 {
        "none in the indexed folders".to_string()
    } else {
        format!(
            "{} files, contents of {} not read",
            format_count(online.files as u64),
            format_count(unread as u64)
        )
    };
    if online.files == 0 && !config.cloud_read {
        // Nothing to be done about nothing.
    } else if !config.index_contents {
        line.push_str(" (contents are not indexed)");
    } else if !config.cloud_read {
        line.push_str(" (found by name only; `anything-cli cloud on` has them read)");
    } else {
        line.push_str(&format!(
            "; fetched to be read, up to {} MB each",
            config.cloud_max_file_size_mb
        ));
        if online.too_large > 0 {
            line.push_str(&format!(
                " ({} are larger)",
                format_count(online.too_large as u64)
            ));
        }
    }
    line
}

// ---------------------------------------------------------------------------
// cloud
// ---------------------------------------------------------------------------

fn cmd_cloud(paths: DataPaths, action: Option<CloudAction>) -> CmdResult {
    let Some(action) = action else {
        let engine = open(paths, true, false)?;
        let status = engine.status();
        let config = engine.config();
        println!(
            "Reading files that are kept online: {}",
            if config.cloud_read { "on" } else { "off" }
        );
        println!("Files kept online: {}", online_line(&status, &config));
        let folders = anything_core::cloudfolders::folders();
        if !folders.is_empty() {
            println!("\nCloud storage on this computer:");
        }
        for folder in &folders {
            let path = folder.path.display().to_string();
            let indexed = config.roots.iter().any(|root| path_is_within(&path, root));
            println!(
                "  {}: {path}{}",
                folder.name,
                if indexed {
                    ""
                } else {
                    "  (not indexed; `anything-cli index <folder>` adds it)"
                }
            );
        }
        if !config.cloud_read {
            println!(
                "\nFiles that cloud storage keeps online are found by their names, sizes and \
                 dates,\nwhich are on this computer. With `anything-cli cloud on` their \
                 contents are\nread as well: one file at a time is fetched, read, and given \
                 back to the\ncloud, so that it takes up no space here afterwards. What was \
                 read stays\nsearchable for as long as the file does not change."
            );
        }
        return Ok(ExitCode::SUCCESS);
    };
    let engine = open(paths, false, false)?;
    if engine.is_read_only() {
        return Err(OWNED_ELSEWHERE.into());
    }
    let mut config = engine.config();
    match action {
        CloudAction::On { max_size } => {
            if let Some(megabytes) = max_size {
                if megabytes == 0 {
                    return Err("--max-size: at least 1 (MB)".into());
                }
                config.cloud_max_file_size_mb = megabytes;
            }
            config.cloud_read = true;
            if !config.index_contents {
                eprintln!(
                    "note: contents are not indexed (the index was made with --names-only), \
                     so nothing is fetched"
                );
            }
        }
        CloudAction::Off => config.cloud_read = false,
    }
    let reads = config.cloud_read;
    engine.set_config(config).map_err(|e| e.to_string())?;
    if reads {
        eprintln!(
            "reading files that are kept online, up to {} MB each",
            engine.config().cloud_max_file_size_mb
        );
    } else {
        eprintln!("files that are kept online are not fetched any more");
    }
    let interrupted = install_interrupt_flag();
    follow_progress(&engine, &interrupted);
    let was_interrupted = interrupted.load(Ordering::Relaxed);
    engine.shutdown();
    if was_interrupted {
        println!("interrupted; progress so far is saved");
    }
    print_summary(&engine.status(), &engine.config(), false);
    Ok(if was_interrupted {
        ExitCode::from(130)
    } else {
        ExitCode::SUCCESS
    })
}

fn cmd_roots(paths: DataPaths, action: Option<RootsAction>) -> CmdResult {
    match action {
        None => {
            let engine = open(paths, true, false)?;
            for root in engine.config().roots {
                println!("{root}");
            }
        }
        Some(action) => {
            let engine = open(paths, false, false)?;
            if engine.is_read_only() {
                return Err(OWNED_ELSEWHERE.into());
            }
            let interrupted = install_interrupt_flag();
            match action {
                RootsAction::Add { path } => {
                    let root = engine
                        .add_root(&path)
                        .map_err(|e| format!("cannot add {path}: {e}"))?;
                    eprintln!("indexing {root}");
                }
                RootsAction::Remove { path } => {
                    engine.remove_root(&path).map_err(|e| e.to_string())?;
                }
            }
            follow_progress(&engine, &interrupted);
            engine.shutdown();
            print_summary(&engine.status(), &engine.config(), false);
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_exclude(paths: DataPaths, action: Option<ExcludeAction>) -> CmdResult {
    let Some(action) = action else {
        let engine = open(paths, true, false)?;
        for folder in engine.config().excluded_folders {
            println!("{folder}");
        }
        return Ok(ExitCode::SUCCESS);
    };
    let engine = open(paths, false, false)?;
    if engine.is_read_only() {
        return Err(OWNED_ELSEWHERE.into());
    }
    let interrupted = install_interrupt_flag();
    // Each folder for itself: one that cannot be done does not keep the
    // others from being done, and the index follows what was.
    let mut failed = None;
    match action {
        ExcludeAction::Add { paths } => {
            for path in paths {
                match engine.exclude_folder(&path) {
                    Ok(folder) => eprintln!("leaving out {folder}"),
                    Err(e) => failed = Some(format!("cannot leave out {path}: {e}")),
                }
            }
        }
        ExcludeAction::Remove { paths } => {
            for path in paths {
                match engine.include_folder(&path) {
                    Ok(true) => eprintln!("indexing {path} again"),
                    Ok(false) => failed = Some(format!("{path} is not left out")),
                    Err(e) => failed = Some(format!("cannot index {path} again: {e}")),
                }
            }
        }
    }
    follow_progress(&engine, &interrupted);
    engine.shutdown();
    print_summary(&engine.status(), &engine.config(), false);
    match failed {
        Some(message) => Err(message),
        None => Ok(ExitCode::SUCCESS),
    }
}

// ---------------------------------------------------------------------------
// search
// ---------------------------------------------------------------------------

struct Palette {
    path: Style,
    name: Style,
    hit: Style,
    line_number: Style,
    dim: Style,
}

impl Palette {
    fn new(enabled: bool) -> Palette {
        if !enabled {
            let plain = Style::new();
            return Palette {
                path: plain,
                name: plain,
                hit: plain,
                line_number: plain,
                dim: plain,
            };
        }
        Palette {
            path: AnsiColor::Magenta.on_default(),
            name: AnsiColor::Magenta.on_default().bold(),
            hit: AnsiColor::Red.on_default().bold(),
            line_number: AnsiColor::Green.on_default(),
            dim: Style::new().dimmed(),
        }
    }
}

/// Write `text` with the byte `ranges` in `accent` and the rest in `base`.
fn write_marked(
    out: &mut dyn Write,
    text: &str,
    ranges: &[(usize, usize)],
    base: Style,
    accent: Style,
) -> std::io::Result<()> {
    let mut pos = 0;
    for &(start, end) in ranges {
        if start > pos {
            write!(out, "{base}{}{base:#}", &text[pos..start])?;
        }
        write!(out, "{accent}{}{accent:#}", &text[start..end])?;
        pos = end;
    }
    if pos < text.len() {
        write!(out, "{base}{}{base:#}", &text[pos..])?;
    }
    Ok(())
}

/// Does an argument of several words use search syntax of its own: quotes,
/// a filter, alternatives (`|`, `OR`), an excluded word (`-draft`, `!draft`)
/// or a wildcard (`rep*t`, `b?dget`)?
fn uses_search_syntax(arg: &str) -> bool {
    // A question mark that ends the argument ends a question; anywhere else
    // it stands for a character.
    let arg = arg.trim_end();
    let before_last = arg.strip_suffix('?').unwrap_or(arg);
    arg.contains(['"', ':', '|'])
        || before_last.contains('?')
        || arg.split_whitespace().any(|word| {
            word == "OR"
                // As the query parser has it: a lone `-` or `!` excludes
                // nothing, and a lone `*` stands for nothing.
                || (word.starts_with(['-', '!']) && word.chars().nth(1).is_some())
                || (word.contains('*') && word.chars().any(|c| c != '*'))
        })
}

fn build_query(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            // An argument with spaces was quoted in the shell: treat it as a
            // phrase unless it already uses search syntax.
            if arg.contains(char::is_whitespace) && !uses_search_syntax(arg) {
                format!("\"{arg}\"")
            } else {
                arg.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn modified_text(info: &EntryInfo) -> String {
    let secs = info.mtime.div_euclid(1_000_000_000);
    let nanos = info.mtime.rem_euclid(1_000_000_000) as u32;
    chrono::DateTime::from_timestamp(secs, nanos)
        .map(|utc| {
            utc.with_timezone(&chrono::Local)
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
        })
        .unwrap_or_default()
}

fn cmd_search(paths: DataPaths, args: SearchArgs) -> CmdResult {
    let engine = open(paths, true, false)?;
    if engine.config().roots.is_empty() && engine.status().entries == 0 {
        return Err("nothing is indexed yet; run `anything-cli index <folder>` first".into());
    }
    let options = SearchOptions {
        mode: if args.names {
            SearchMode::Names
        } else if args.contents {
            SearchMode::Contents
        } else {
            SearchMode::All
        },
        match_case: args.case_sensitive,
        whole_word: args.word,
        regex: args.regex,
        no_fuzzy: args.exact,
        // The order of what a script reads does not depend on what was
        // opened in the window.
        favor_used: false,
    };
    let text = if args.regex {
        args.query.join(" ")
    } else {
        build_query(&args.query)
    };
    let request = SearchRequest {
        text,
        options,
        sort: match args.sort {
            SortArg::Relevance => SortKey::Relevance,
            SortArg::Name => SortKey::Name,
            SortArg::Path => SortKey::Path,
            SortArg::Size => SortKey::Size,
            SortArg::Modified => SortKey::Modified,
            SortArg::Type => SortKey::Type,
        },
        reverse: args.reverse,
    };
    let cancel = AtomicBool::new(false);
    let results = engine
        .search(&request, &cancel)
        .map_err(|e| format!("search failed: {e}"))?;
    for warning in &results.warnings {
        eprintln!("warning: {warning}");
    }
    for correction in &results.corrections {
        eprintln!(
            "note: nothing found for \"{}\"; showing results for {}",
            correction.typed,
            correction
                .used
                .iter()
                .map(|word| format!("\"{word}\""))
                .collect::<Vec<_>>()
                .join(", "),
        );
    }

    let color = match args.color {
        ColorArg::Always => true,
        ColorArg::Never => false,
        ColorArg::Auto => std::io::stdout().is_terminal(),
    };
    let palette = Palette::new(color);
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(anstream::AutoStream::new(
        stdout.lock(),
        if color {
            anstream::ColorChoice::Always
        } else {
            anstream::ColorChoice::Never
        },
    ));

    let limit = if args.limit == 0 {
        usize::MAX
    } else {
        args.limit
    };
    let shown = results.hits.len().min(limit);
    let print = |out: &mut dyn Write| -> std::io::Result<()> {
        for hit in results.hits.iter().take(limit) {
            let Some(info) = engine.entry(hit.id) else {
                continue;
            };
            let path = info.path();
            // The lines with matches and, for documents that have pages, the
            // page each is on.
            let mut lines = Vec::new();
            let mut pages: Vec<Option<usize>> = Vec::new();
            if hit.content_match() && args.max_lines > 0 && !args.paths_only {
                if let Some(p) = engine.preview(&results.plan, hit.id, 8 << 20, 2000) {
                    lines = match_lines(&p.text, &p.highlights, args.max_lines, 240);
                    let paged = info.kind == Some(ContentKind::Pdf) || !p.page_starts.is_empty();
                    pages = lines
                        .iter()
                        .map(|line| paged.then(|| p.page_at(line.start)))
                        .collect();
                }
            }
            if args.json {
                let object = serde_json::json!({
                    "path": path,
                    "name": info.name,
                    "folder": info.is_dir,
                    "online": info.online,
                    "size": info.size,
                    "modified": modified_text(&info),
                    "score": hit.score,
                    "name_match": hit.name_match(),
                    "content_match": hit.content_match(),
                    "lines": lines.iter().zip(&pages).map(|(l, page)| {
                        let mut line = serde_json::json!({
                            "line": l.number,
                            "text": l.text,
                        });
                        if let Some(page) = page {
                            line["page"] = serde_json::json!(page);
                        }
                        line
                    }).collect::<Vec<_>>(),
                });
                writeln!(out, "{object}")?;
                continue;
            }
            if args.paths_only {
                writeln!(out, "{path}")?;
                continue;
            }
            // Directory part plain, file name emphasised with matches marked.
            let name_start = path.len() - info.name.len();
            write!(
                out,
                "{}{}{:#}",
                palette.path,
                &path[..name_start],
                palette.path
            )?;
            let marks = if hit.name_match() {
                highlight_name(
                    &info.name,
                    &results.name_terms,
                    &results.name_globs,
                    options.match_case,
                )
            } else {
                Vec::new()
            };
            write_marked(out, &info.name, &marks, palette.name, palette.hit)?;
            writeln!(out)?;
            for (line, page) in lines.iter().zip(&pages) {
                // Where in the document: the page for those that have
                // pages, the line for the rest.
                let place = match page {
                    Some(page) => format!("p. {page}"),
                    None => line.number.to_string(),
                };
                write!(
                    out,
                    "  {}{place}{:#}: ",
                    palette.line_number, palette.line_number
                )?;
                write_marked(out, &line.text, &line.highlights, Style::new(), palette.hit)?;
                writeln!(out)?;
            }
        }
        if !args.json && !args.paths_only {
            let mut summary = format!(
                "{} result{} ({} by name, {} by content) in {:.1} ms",
                format_count(results.hits.len() as u64),
                if results.hits.len() == 1 { "" } else { "s" },
                format_count(results.name_hits as u64),
                format_count(results.content_hits as u64),
                results.elapsed.as_secs_f64() * 1000.0,
            );
            if shown < results.hits.len() {
                summary.push_str(&format!("; showing the first {shown} (use --limit)"));
            }
            writeln!(out, "{}{summary}{:#}", palette.dim, palette.dim)?;
        }
        out.flush()
    };
    // A closed pipe (`| head`) is not an error.
    let _ = print(&mut out);
    drop(out);
    if results.corrections.is_empty() {
        if let Some(suggestion) = engine.suggest(&request, results.hits.len(), &cancel) {
            eprintln!(
                "note: did you mean: {}  ({} result{})",
                suggestion.text,
                format_count(suggestion.hits as u64),
                if suggestion.hits == 1 { "" } else { "s" },
            );
        }
    }
    Ok(if results.hits.is_empty() {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    })
}

// ---------------------------------------------------------------------------
// extract
// ---------------------------------------------------------------------------

fn cmd_extract(paths: &DataPaths, file: &Path, max_bytes: usize, no_ocr: bool) -> CmdResult {
    let name = file
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("invalid file name")?;
    let kind = content_kind_for_name(name)
        .or_else(|| is_ocr_image_name(name).then_some(ContentKind::Image))
        .unwrap_or(ContentKind::Text);
    let options = ExtractOptions {
        max_text_bytes: max_bytes,
    };
    let failed = |e: ExtractError| format!("{}: {e}", file.display());
    let document = extract_document(file, kind, &options).map_err(failed)?;
    let mut text = document.text;
    let scans = document.scanned_pages.len();
    if scans > 0 && !no_ocr {
        let what = if kind == ContentKind::Image {
            "a picture".to_string()
        } else {
            format!("{scans} scanned page{}", if scans == 1 { "" } else { "s" })
        };
        match Recognizer::detect() {
            None => eprintln!(
                "note: {what} not read: no text recognition found. {}",
                ocr::how_to_get_one()
            ),
            Some(recognizer) => {
                // The languages chosen in the settings, as for the index.
                let wanted = Config::load(&paths.config_file).ocr_languages;
                let languages = recognizer.languages(&wanted);
                let tty = std::io::stderr().is_terminal();
                let progress = |page: u32, pages: u32| {
                    if tty {
                        eprint!("\r\x1b[2Krecognising text: page {page} of {pages}");
                        let _ = std::io::stderr().flush();
                    }
                };
                let read = ocr::read_file(file, kind, &options, &recognizer, &languages, progress);
                if tty {
                    eprint!("\r\x1b[2K");
                    let _ = std::io::stderr().flush();
                }
                let (with_scans, pages) = read.map_err(failed)?;
                text = with_scans;
                eprintln!(
                    "note: {what} read with {} ({pages} page{} recognised)",
                    recognizer.describe(&languages),
                    if pages == 1 { "" } else { "s" }
                );
            }
        }
    }
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(text.as_bytes());
    if !text.ends_with('\n') {
        let _ = out.write_all(b"\n");
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_quoted_arguments_become_phrases() {
        let args = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(build_query(&args(&["quick", "fox"])), "quick fox");
        assert_eq!(
            build_query(&args(&["quick brown", "fox"])),
            "\"quick brown\" fox"
        );
        assert_eq!(build_query(&args(&["a | b"])), "a | b");
        assert_eq!(build_query(&args(&["ext:pdf report"])), "ext:pdf report");
        // An excluded word is search syntax as well: such an argument is a
        // search typed as in the window, not a phrase.
        for typed in [
            "renovation -invoice",
            "renovation !invoice",
            "-invoice renovation",
            "quick brown\t-fox",
        ] {
            assert_eq!(build_query(&args(&[typed])), typed);
        }
        assert_eq!(
            build_query(&args(&["quick brown", "-fox"])),
            "\"quick brown\" -fox"
        );
        // So are `OR` and wildcards.
        for typed in [
            "budget OR invoice",
            "bud* OR inv*",
            "kitchen ren*tion",
            "b?dget 2026",
            "holiday IMG_44??",
            "kitchen *.xlsx",
        ] {
            assert_eq!(build_query(&args(&[typed])), typed);
        }
        // A hyphen or an exclamation mark anywhere else is punctuation, as
        // are a lowercase "or", the question mark that ends a question and
        // an asterisk that stands alone.
        for phrase in [
            "well-known fact",
            "hello world!",
            "this - that",
            "oh ! well",
            "now or never",
            "is it ready?",
            "is it ready? ",
            "five * three",
        ] {
            assert_eq!(build_query(&args(&[phrase])), format!("\"{phrase}\""));
        }
    }

    #[test]
    fn marked_output() {
        let mut out = Vec::new();
        write_marked(
            &mut out,
            "hello world",
            &[(6, 11)],
            Style::new(),
            Style::new(),
        )
        .unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "hello world");
    }

    #[test]
    fn cli_definition_is_consistent() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }
}
