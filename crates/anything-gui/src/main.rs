//! Anything — instant desktop search for file names and file contents.
// No console window on Windows for the release build.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod appimage;
mod complete;
mod cutclip;
mod desktop;
mod dragout;
#[cfg(all(unix, not(target_os = "macos")))]
mod fileclip;
mod help;
mod icons;
mod moving;
mod openpage;
mod openwith;
mod platform;
mod preview;
mod recall;
mod renderer;
mod results;
mod selection;
mod settings;
mod theme;
mod update;
mod workers;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use anything_core::config::DataPaths;
use anything_core::engine::{Engine, EngineOptions, FileTables, Recognition};
use eframe::egui;

use desktop::ipc::{self, Message};
use desktop::{Activation, Command, Desktop};

const RENDERER_VAR: &str = "ANYTHING_RENDERER";

const USAGE: &str = "\
Anything — find files by name and by content, instantly.

Usage: anything [OPTIONS] [QUERY]

Options:
      --background      Start without a window: keep the index up to date
                        and wait for the shortcut or the tray icon
      --toggle          Show the window, or hide it if it has the keyboard
                        (for a keyboard shortcut of your desktop)
      --quit            Stop the Anything that is running
      --data-dir <DIR>  Keep configuration and index in DIR
      --portable        Keep configuration and index in the folder
                        anything-data next to this program, and make that
                        folder if it is not there. Once it is there it is
                        used without this: the program can be carried
                        about with its index, on a memory stick for one
  -v, --verbose         Also write log messages to the terminal
  -h, --help            Show this help
  -V, --version         Show the version

Only one Anything runs per index: starting it again brings its window back.
Use anything-cli to search and index from the command line.
";

/// What this start of the program is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    /// Show the window.
    Show,
    /// Run without a window until asked.
    Background,
    Toggle,
    Quit,
}

struct Args {
    data_dir: Option<PathBuf>,
    /// Make the folder next to the program that makes it portable.
    portable: bool,
    query: Option<String>,
    verbose: bool,
    action: Action,
}

enum Parsed {
    Run(Args),
    /// Print this and exit successfully.
    Print(String),
}

fn parse_args(args: impl Iterator<Item = String>) -> Result<Parsed, String> {
    let mut parsed = Args {
        data_dir: None,
        portable: false,
        query: None,
        verbose: false,
        action: Action::Show,
    };
    let mut words: Vec<String> = Vec::new();
    let mut args = args;
    let mut only_words = false;
    while let Some(arg) = args.next() {
        if only_words {
            words.push(arg);
            continue;
        }
        match arg.as_str() {
            "--" => only_words = true,
            "-h" | "--help" => return Ok(Parsed::Print(USAGE.to_string())),
            "-V" | "--version" => {
                return Ok(Parsed::Print(format!(
                    "anything {}\n",
                    env!("CARGO_PKG_VERSION")
                )))
            }
            "-v" | "--verbose" => parsed.verbose = true,
            desktop::autostart::BACKGROUND_FLAG => parsed.action = Action::Background,
            "--toggle" => parsed.action = Action::Toggle,
            "--quit" => parsed.action = Action::Quit,
            "--portable" => parsed.portable = true,
            "--data-dir" => {
                let dir = args.next().ok_or("--data-dir needs a folder")?;
                parsed.data_dir = Some(PathBuf::from(dir));
            }
            other => {
                if let Some(dir) = other.strip_prefix("--data-dir=") {
                    parsed.data_dir = Some(PathBuf::from(dir));
                } else if other.starts_with("--") {
                    return Err(format!("unknown option {other}"));
                } else {
                    words.push(arg);
                }
            }
        }
    }
    if parsed.portable && parsed.data_dir.is_some() {
        return Err("--portable and --data-dir name two places; give one".into());
    }
    if !words.is_empty() {
        if parsed.action != Action::Show {
            return Err("a search cannot be combined with --background, --toggle or --quit".into());
        }
        parsed.query = Some(words.join(" "));
    }
    Ok(Parsed::Run(parsed))
}

/// The desktop's proof that the user started this program, which lets a
/// window take the keyboard. It is handed to this program in its
/// environment and is good for one use.
fn launch_token() -> Option<String> {
    ["XDG_ACTIVATION_TOKEN", "DESKTOP_STARTUP_ID"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|token| !token.is_empty())
}

/// What a token from [`launch_token`] proves.
fn activation(token: Option<String>) -> Activation {
    // X11 start-up ids end in the time of the user's action.
    let x11_time = token
        .as_deref()
        .and_then(|token| token.rsplit_once("_TIME"))
        .and_then(|(_, time)| time.parse().ok())
        .filter(|time| *time != 0);
    Activation { x11_time, token }
}

/// Pass this start's request to the Anything that already runs for the
/// same index. `true` if there is one, and it took the request.
fn hand_over(endpoint: &ipc::Endpoint, args: &Args) -> bool {
    let message = match args.action {
        Action::Show => Message::Show {
            query: args.query.clone(),
            token: launch_token(),
        },
        Action::Toggle => Message::Toggle {
            token: launch_token(),
        },
        Action::Quit => Message::Quit,
        // It is running; that is all that was asked.
        Action::Background => Message::Ping,
    };
    ipc::send(endpoint, &message).is_ok()
}

/// What another instance asks becomes a request to the window.
fn on_message(desktop: &Desktop, message: Message) {
    match message {
        Message::Show { query, token } => {
            desktop.send_with(Command::Show { query }, activation(token));
        }
        Message::Toggle { token } => desktop.send_with(Command::Toggle, activation(token)),
        Message::Quit => desktop.send(Command::Quit),
        Message::Ping => {}
    }
}

/// Tell the user about a problem that prevents the program from starting.
/// Where configuration and index are: where the command line says, else in
/// the folder next to the program that makes it portable, else where the
/// system has such things. Next to the program is next to the AppImage for
/// a program that came out of one, and next to the application bundle on a
/// Mac.
fn data_paths(args: &Args) -> Result<DataPaths, String> {
    if let Some(dir) = &args.data_dir {
        return Ok(DataPaths::in_dir(dir));
    }
    let program = match appimage::image() {
        Some(image) => Some(image.path.clone()),
        None => std::env::current_exe().ok(),
    };
    if args.portable {
        let folder = program
            .as_deref()
            .and_then(anything_core::config::portable_folder)
            .ok_or("--portable: cannot tell where this program is")?;
        std::fs::create_dir_all(&folder)
            .map_err(|e| format!("--portable: cannot make {}: {e}", folder.display()))?;
        return Ok(DataPaths::in_dir(&folder));
    }
    Ok(DataPaths::for_program(program.as_deref()))
}

fn fatal(message: &str) {
    log::error!("{message}");
    eprintln!("anything: {message}");
    rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title("Anything")
        .set_description(message)
        .show();
}

fn main() -> ExitCode {
    // Must come first: the same executable serves as the helper that
    // reads the file table of a drive, and as extraction worker.
    anything_core::ntfs::run_if_helper();
    anything_core::worker::run_if_worker();
    // Before there are threads: it changes the environment.
    appimage::take_note();

    let raw_args: Vec<String> = std::env::args()
        .skip(1)
        // Old versions of macOS pass programs started from the Finder
        // their process serial number.
        .filter(|arg| !(cfg!(target_os = "macos") && arg.starts_with("-psn_")))
        .collect();
    let args = match parse_args(raw_args.iter().cloned()) {
        Ok(Parsed::Run(args)) => args,
        Ok(Parsed::Print(text)) => {
            print!("{text}");
            return ExitCode::SUCCESS;
        }
        Err(message) => {
            eprintln!("anything: {message}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let paths = match data_paths(&args) {
        Ok(paths) => paths,
        Err(message) => {
            fatal(&message);
            return ExitCode::from(2);
        }
    };

    // One Anything per index: if it is running, it gets the request.
    let endpoint = ipc::Endpoint::for_data_dir(&paths.data_dir);
    if hand_over(&endpoint, &args) {
        return ExitCode::SUCCESS;
    }
    if args.action == Action::Quit {
        // Nothing to stop.
        return ExitCode::SUCCESS;
    }

    anything_core::logging::init(
        if args.verbose {
            log::LevelFilter::Debug
        } else {
            log::LevelFilter::Info
        },
        Some(&paths.log_file()),
        args.verbose || cfg!(debug_assertions),
    );
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!("panic: {info}");
        default_hook(info);
    }));
    log::info!("Anything {} starting", env!("CARGO_PKG_VERSION"));
    // Before the window is made, which asks for them.
    appimage::bring_libraries();
    // What the window cannot be made without is said here, in words: the
    // window toolkit ends the program over it, and says so to nobody who
    // did not start the program in a terminal.
    if let Some(missing) = platform::missing_for_the_window() {
        fatal(&missing);
        return ExitCode::FAILURE;
    }

    // An index in a place of its own is found again by naming that place.
    let program_args = match &args.data_dir {
        Some(dir) => {
            let dir = std::path::absolute(dir).unwrap_or_else(|_| dir.clone());
            vec!["--data-dir".to_string(), dir.to_string_lossy().into_owned()]
        }
        None => Vec::new(),
    };
    let desktop = Desktop::new(
        paths.config_file.with_file_name("background.json"),
        program_args,
    );
    let listener = desktop.clone();
    match ipc::serve(&endpoint, move |message| on_message(&listener, message)) {
        Ok(()) => {}
        Err(ipc::ServeError::AlreadyRunning) => {
            // Two were started at the same moment, and the other one won.
            for _ in 0..20 {
                if hand_over(&endpoint, &args) {
                    return ExitCode::SUCCESS;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            fatal("Anything is already running, but it does not answer.");
            return ExitCode::FAILURE;
        }
        // Not being reachable for a second start is no reason not to run.
        Err(ipc::ServeError::Io(e)) => log::warn!("cannot listen for other instances: {e}"),
    }

    let updater = {
        let (window, program) = (desktop.clone(), desktop.clone());
        update::Updater::for_program(
            paths.config_file.with_file_name("update.json"),
            paths.data_dir.join("updates"),
            desktop
                .program()
                .map(|program| program.args().to_vec())
                .unwrap_or_default(),
            Arc::new(move || window.wake()),
            // A new version waits for this program to end.
            Arc::new(move || program.send(Command::Quit)),
        )
    };
    let window_state = paths.config_file.with_file_name("window.ron");
    let engine = match Engine::open(EngineOptions {
        paths,
        read_only: false,
        worker_exe: std::env::current_exe().ok(),
        live: true,
        check_now: false,
        recognition: Recognition::Detect,
        file_tables: FileTables::System {
            helper: std::env::current_exe().ok(),
        },
        online_files: anything_core::engine::OnlineFiles::System,
    }) {
        Ok(engine) => Arc::new(engine),
        Err(e) => {
            ipc::cleanup(&endpoint);
            fatal(&format!("Anything cannot open its index.\n\n{e}"));
            return ExitCode::FAILURE;
        }
    };
    desktop.at_the_end({
        let (updater, endpoint, engine) = (updater.clone(), endpoint.clone(), engine.clone());
        move || {
            updater.stop();
            ipc::cleanup(&endpoint);
            engine.shutdown();
        }
    });
    desktop.start();
    updater.start();

    let first = match args.action {
        // On a Mac the icon in the menu bar and the shortcut need the
        // window system's loop, and that comes with a window: the program
        // has one from the start, and keeps it off the screen.
        Action::Background if cfg!(target_os = "macos") => Some(app::Start {
            hidden: true,
            ..Default::default()
        }),
        Action::Background => None,
        _ => Some(app::Start {
            query: args.query.clone(),
            ..Default::default()
        }),
    };
    let result = run(&desktop, &engine, &updater, window_state, first);

    dragout::shutdown();
    desktop.stop();
    desktop.terminated();
    drop(engine);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            fatal(&message);
            ExitCode::FAILURE
        }
    }
}

/// Show the window whenever it is asked for, until the program is to end.
///
/// Where the desktop can hide a window, the window lives from its first use
/// to the end of the program and this loop runs once. Elsewhere (Wayland)
/// going to the background closes the window, and the next request opens a
/// new one.
fn run(
    desktop: &Desktop,
    engine: &Arc<Engine>,
    updater: &update::Updater,
    window_state: PathBuf,
    first: Option<app::Start>,
) -> Result<(), String> {
    let forced = std::env::var(RENDERER_VAR).ok();
    let memory = renderer::Memory::at(window_state.with_file_name(renderer::FILE));
    let mut renderer = match forced.as_deref() {
        Some("glow") | Some("opengl") => eframe::Renderer::Glow,
        Some(_) => eframe::Renderer::Wgpu,
        None if memory.wgpu_ended_the_program() => {
            log::warn!(
                "the window is drawn with OpenGL: Anything ended while it made its window \
                 with wgpu (delete {} to try wgpu again)",
                memory.note().display()
            );
            eframe::Renderer::Glow
        }
        None => eframe::Renderer::Wgpu,
    };
    // Why the default renderer was given up, until OpenGL has shown a
    // window in its place.
    let mut gave_up: Option<String> = None;
    let mut next = first;
    loop {
        let start = match next.take() {
            Some(start) => start,
            // In the background: nothing to do until somebody asks.
            None => match desktop.wait() {
                Command::Quit => return Ok(()),
                Command::Show { query } => app::Start {
                    query,
                    ..Default::default()
                },
                Command::Toggle => app::Start::default(),
                Command::Settings => app::Start {
                    settings: true,
                    ..Default::default()
                },
            },
        };
        if desktop.quitting() {
            return Ok(());
        }
        if let Some(token) = desktop.activation_token() {
            // The window toolkit looks for the token here when it makes a
            // window, and removes it again.
            std::env::set_var("XDG_ACTIVATION_TOKEN", token);
        }
        let viewport = egui::ViewportBuilder::default()
            .with_title("Anything")
            .with_app_id("anything")
            .with_inner_size([1180.0, 720.0])
            .with_min_inner_size([680.0, 380.0])
            // Nothing is done with files dropped on the window, and a
            // window that takes them would take its own results back as
            // if they had gone somewhere. (This is heeded on Windows;
            // elsewhere `dragout` knows its own window.)
            .with_drag_and_drop(false)
            .with_icon(Arc::new(icons::app_icon(icons::WINDOW_ICON)));
        #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
        let mut options = eframe::NativeOptions {
            viewport,
            renderer,
            persist_window: true,
            persistence_path: Some(window_state.clone()),
            ..Default::default()
        };
        #[cfg(target_os = "macos")]
        {
            let hidden = start.hidden;
            options.event_loop_builder = Some(Box::new(move |builder| {
                use winit::platform::macos::EventLoopBuilderExtMacOS as _;
                // The program has menus of its own (see `desktop::mac`).
                builder.with_default_menu(false);
                if hidden {
                    // Started to run in the background: the program the
                    // user is working in keeps the keyboard.
                    builder.with_activate_ignoring_other_apps(false);
                }
            }));
        }
        // A graphics driver that ends the program as the window is made
        // would end every start the same way; see `renderer`. A window made
        // hidden is left out: the program may end long after, for any
        // reason, before it draws.
        let trial =
            (matches!(renderer, eframe::Renderer::Wgpu) && !start.hidden).then(|| memory.trial());
        let (app_engine, app_desktop, app_start) = (engine.clone(), desktop.clone(), start.clone());
        let (app_updater, app_trial) = (updater.clone(), trial.clone());
        let result = eframe::run_native(
            "Anything",
            options,
            Box::new(move |cc| {
                if let Some(trial) = app_trial {
                    cc.egui_ctx.on_begin_pass(
                        "renderer trial",
                        Arc::new(move |ui| {
                            // A frame is drawn between the end of one pass
                            // and the beginning of the next.
                            if ui.ctx().cumulative_frame_nr() > 0 {
                                trial.drawn();
                            }
                        }),
                    );
                }
                Ok(Box::new(app::AnythingApp::new(
                    cc,
                    app_engine,
                    app_desktop,
                    app_updater,
                    app_start,
                )))
            }),
        );
        desktop.detach();
        if let Some(trial) = &trial {
            trial.over();
        }
        match result {
            Ok(()) if desktop.quitting() => return Ok(()),
            // Without a window there are no menus, no icon in the menu bar
            // and no shortcut on a Mac: nothing could bring a window back.
            Ok(()) if cfg!(target_os = "macos") => return Ok(()),
            // The window was closed; the program stays.
            Ok(()) => {
                gave_up = None;
                log::info!("window closed; running in the background");
            }
            Err(e) => {
                log::error!("cannot show the window ({renderer:?}): {e}");
                // Where the event loop itself has failed (there is no
                // display, or the connection to it is lost) there is
                // nothing to draw on, with whatever.
                let nothing_to_draw_on = matches!(e, eframe::Error::WinitEventLoop(_));
                if !nothing_to_draw_on
                    && forced.is_none()
                    && matches!(renderer, eframe::Renderer::Wgpu)
                {
                    // No usable GPU API for the default renderer: try OpenGL.
                    renderer = eframe::Renderer::Glow;
                    gave_up = Some(e.to_string());
                    next = Some(start);
                } else {
                    return Err(no_window(gave_up.as_deref(), &e.to_string()));
                }
            }
        }
    }
}

/// What to tell the user when no window can be made. `first` is what went
/// wrong before OpenGL was tried in place of the default renderer, if it
/// was: more often than not that is the cause, and what OpenGL says
/// afterwards only follows from it.
fn no_window(first: Option<&str>, last: &str) -> String {
    match first {
        Some(first) => format!(
            "Anything cannot create its window.\n\n{first}\n\n\
             Drawing it with OpenGL instead did not work either:\n\n{last}"
        ),
        None => format!("Anything cannot create its window.\n\n{last}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(list: &[&str]) -> Result<Parsed, String> {
        parse_args(list.iter().map(|s| s.to_string()))
    }

    #[test]
    fn arguments() {
        let Ok(Parsed::Run(args)) = parse(&["--data-dir", "/tmp/x", "quarterly", "report"]) else {
            panic!("expected a run");
        };
        assert_eq!(
            args.data_dir.as_deref(),
            Some(std::path::Path::new("/tmp/x"))
        );
        assert_eq!(args.query.as_deref(), Some("quarterly report"));
        assert!(!args.verbose);

        let Ok(Parsed::Run(args)) = parse(&["--data-dir=/d", "-v", "--", "--odd"]) else {
            panic!("expected a run");
        };
        assert_eq!(args.data_dir.as_deref(), Some(std::path::Path::new("/d")));
        assert_eq!(args.query.as_deref(), Some("--odd"));
        assert!(args.verbose);

        assert!(matches!(parse(&["--help"]), Ok(Parsed::Print(_))));
        assert!(matches!(parse(&["--version"]), Ok(Parsed::Print(_))));
        assert!(parse(&["--nope"]).is_err());
        assert!(parse(&["--data-dir"]).is_err());
        assert!(parse(&["--portable", "--data-dir", "/d"]).is_err());
        let Ok(Parsed::Run(args)) = parse(&["--portable", "report"]) else {
            panic!("expected a run");
        };
        assert!(args.portable && args.data_dir.is_none());
        assert_eq!(args.query.as_deref(), Some("report"));
    }

    #[test]
    fn actions() {
        let action = |list: &[&str]| match parse(list) {
            Ok(Parsed::Run(args)) => args.action,
            _ => panic!("expected a run"),
        };
        assert_eq!(action(&[]), Action::Show);
        assert_eq!(action(&["report"]), Action::Show);
        assert_eq!(action(&["--background"]), Action::Background);
        assert_eq!(action(&["--toggle"]), Action::Toggle);
        assert_eq!(action(&["--quit", "--data-dir", "/d"]), Action::Quit);
        // A search needs a window.
        assert!(parse(&["--background", "report"]).is_err());
        assert!(parse(&["--quit", "report"]).is_err());
    }

    #[test]
    fn what_went_wrong_first_is_told_first() {
        assert_eq!(
            no_window(None, "no display"),
            "Anything cannot create its window.\n\nno display"
        );
        let both = no_window(Some("the connection is lost"), "no OpenGL");
        let (first, last) = (
            both.find("the connection is lost").unwrap(),
            both.find("no OpenGL").unwrap(),
        );
        assert!(both.starts_with("Anything cannot create its window."));
        assert!(first < last);
    }

    #[test]
    fn activation_from_a_launch_token() {
        assert_eq!(activation(None), Activation::default());
        let wayland = activation(Some("abc123".into()));
        assert_eq!(wayland.x11_time, None);
        assert_eq!(wayland.token.as_deref(), Some("abc123"));
        let x11 = activation(Some("host/anything/123-0-box_TIME4815162".into()));
        assert_eq!(x11.x11_time, Some(4815162));
        assert_eq!(activation(Some("x_TIME0".into())).x11_time, None);
    }
}
