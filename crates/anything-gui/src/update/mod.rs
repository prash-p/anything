//! Looking for new versions, and installing one when the user asks.
//!
//! Once a day, and a little after it starts, the program fetches the
//! description of the newest release ([`feed`]) and compares versions.
//! That request is the only thing this program ever sends anywhere, it
//! says nothing but the program's version, and the settings switch it off.
//!
//! A newer version is offered in the window; nothing is installed without
//! the user saying so. When they do, the download is fetched ([`fetch`]),
//! compared with the size and hash that the signed description gives, and
//! put in place the way this copy of the program was installed
//! ([`install`]). The program then ends, and the new version starts.
//!
//! What is believed depends on the build. With the public key of the
//! releases built in, a description counts only with its signature, and
//! what it describes can be installed. Without a key, a newer version is
//! announced with a link to the downloads, and that is all.

pub mod feed;
pub mod fetch;
pub mod install;
pub mod ui;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use minisign_verify::PublicKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use feed::{Package, Version};
use fetch::{FetchError, Source};
use install::Installation;

/// Where the description of the newest release is. A build may name
/// another place in `ANYTHING_UPDATE_FEED`.
const FEED: &str = match option_env!("ANYTHING_UPDATE_FEED") {
    Some(feed) if !feed.is_empty() => feed,
    _ => concat!(
        env!("CARGO_PKG_REPOSITORY"),
        "/releases/latest/download/latest.json"
    ),
};
/// The page with the downloads of the newest release.
const DOWNLOADS: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/releases/latest");

/// How long after its start the program first looks.
const FIRST_LOOK: Duration = Duration::from_secs(45);
/// How long a look stays good.
const DAY: u64 = 24 * 60 * 60;
/// When to try again after a look that failed.
const RETRY: Duration = Duration::from_secs(60 * 60);
/// The longest sleep between two glances at the clock: the computer may
/// have slept in between, and timers do not count that.
const NAP: Duration = Duration::from_secs(30 * 60);

/// A newer version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    pub version: Version,
    /// A page about it: what is new in it, or where to get it.
    pub page: String,
    /// The download that this program can put in place by itself, if the
    /// release has one for this installation.
    pub package: Option<Package>,
}

/// Where things stand.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Nothing is known.
    Unknown,
    /// This is the newest version.
    Newest,
    Available(Offer),
    /// The download is on its way; so many bytes have arrived.
    Fetching(Offer, u64),
    /// The new version is being put in place, and the program is about to
    /// end for it.
    Installing(Offer),
    /// The newest version could not be asked for, though the user asked.
    LookFailed(String),
    /// The download or the installation failed.
    InstallFailed(Offer, String),
}

/// What became of an installation that was under way when the program
/// last ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum News {
    /// This is the new version.
    Updated(Version),
    /// This is still the old one.
    NotUpdated(Version),
}

/// Everything the window shows about updates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    pub phase: Phase,
    /// The newest version is being asked for right now.
    pub looking: bool,
    /// New versions are looked for without being asked.
    pub automatic: bool,
    /// When the newest version was last asked for with success, in seconds
    /// since 1970.
    pub looked_at: Option<u64>,
    /// The user does not want to hear about the offered version.
    pub skipped: bool,
    /// The user does not want to hear about the offered version again
    /// before the program next starts.
    pub put_off: bool,
    pub news: Option<News>,
    /// This build can tell a genuine release, and so install one.
    pub signed: bool,
}

/// What is kept between runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Stored {
    automatic: bool,
    looked_at: u64,
    /// The newer version that the last look found.
    found: Option<String>,
    /// A version the user does not want to hear about.
    skipped: Option<String>,
    /// The version that was being installed when the program ended.
    installing: Option<String>,
}

impl Default for Stored {
    fn default() -> Self {
        Stored {
            automatic: true,
            looked_at: 0,
            found: None,
            skipped: None,
            installing: None,
        }
    }
}

impl Stored {
    fn load(file: &Path) -> Stored {
        match std::fs::read_to_string(file) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
                log::warn!("ignoring {}: {e}", file.display());
                Stored::default()
            }),
            Err(_) => Stored::default(),
        }
    }

    fn save(&self, file: &Path) {
        let write = || -> std::io::Result<()> {
            if let Some(dir) = file.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
            std::fs::write(file, text)
        };
        if let Err(e) = write() {
            log::warn!("cannot save {}: {e}", file.display());
        }
    }
}

/// Puts a downloaded version in place.
pub trait Installer: Send + Sync {
    /// Start installing the download in `file`, with `work` as a folder to
    /// work in. When this returns `Ok`, the installation waits for this
    /// program to end.
    fn install(&self, file: &Path, version: Version, work: &Path) -> Result<(), String>;
}

/// The installer for this copy of the program.
pub struct SystemInstaller {
    pub installation: Installation,
    /// The arguments with which the new version finds this program's
    /// index again.
    pub restart_args: Vec<String>,
}

impl Installer for SystemInstaller {
    fn install(&self, file: &Path, version: Version, work: &Path) -> Result<(), String> {
        match &self.installation {
            Installation::WindowsSetup => install::run_setup(file, &self.restart_args),
            Installation::LinuxPrefix(prefix) => {
                let folder = work.join("new");
                install::unpack(file, &folder)?;
                install::check_unpacked(&folder, version)?;
                install::run_replace(
                    &folder,
                    prefix,
                    &work.join("install.log"),
                    &self.restart_args,
                )
            }
            Installation::MacBundle(bundle) => {
                let folder = work.join("new");
                install::unpack(file, &folder)?;
                install::check_unpacked_bundle(&folder, version)?;
                install::run_replace_bundle(
                    &folder,
                    bundle,
                    &work.join("install.log"),
                    &self.restart_args,
                )
            }
            #[cfg(all(unix, not(target_os = "macos")))]
            Installation::AppImage(image) | Installation::AnyLinuxAppImage(image) => {
                let staged = install::stage_image(file, image, version)?;
                install::run_replace_image(
                    &staged,
                    image,
                    &work.join("install.log"),
                    &self.restart_args,
                )
            }
            #[cfg(not(all(unix, not(target_os = "macos"))))]
            Installation::AppImage(_) | Installation::AnyLinuxAppImage(_) => {
                Err("not on this system".to_string())
            }
            Installation::Other => {
                Err("this copy of the program is not one that replaces itself".to_string())
            }
        }
    }
}

type Callback = Arc<dyn Fn() + Send + Sync>;

/// What an [`Updater`] works with.
pub struct Parts {
    pub source: Arc<dyn Source>,
    /// The address of the description of the newest release.
    pub feed: String,
    /// The keys that releases may be signed with; none in a build that was
    /// made without.
    pub keys: Vec<PublicKey>,
    /// The version of this program.
    pub current: Version,
    /// The system of this program, as releases name it.
    pub platform: String,
    pub installation: Installation,
    pub installer: Arc<dyn Installer>,
    /// The page with the downloads of the newest release.
    pub downloads: String,
    /// Where [`Stored`] is kept.
    pub state_file: PathBuf,
    /// A folder for downloads; emptied when the program starts.
    pub work_dir: PathBuf,
    /// The time, in seconds since 1970.
    pub clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    /// How long after the start the first look happens.
    pub first_look: Duration,
    /// Something changed that the window shows.
    pub changed: Callback,
    /// The program is to end: a new version waits to take its place.
    pub quit: Callback,
}

struct State {
    stored: Stored,
    phase: Phase,
    looking: bool,
    news: Option<News>,
    /// The user asked for a look.
    asked: bool,
    /// A look succeeded since the program started.
    looked: bool,
    /// Not before then: the last look failed.
    retry_at: Option<Instant>,
    /// The version that is not to be mentioned again in this run.
    later: Option<Version>,
    /// Ends the download that is on its way.
    cancel: Arc<AtomicBool>,
    stop: bool,
}

struct Inner {
    parts: Parts,
    started: Instant,
    state: Mutex<State>,
    wake: Condvar,
}

/// The program's knowledge of newer versions. Cheap to clone.
#[derive(Clone)]
pub struct Updater {
    inner: Arc<Inner>,
}

/// The name of the server in an address.
fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    // Without a name and password before it, or a port after it.
    let host = host.rsplit('@').next().unwrap_or(host);
    host.split(':').next().unwrap_or(host)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl Updater {
    /// The updater of the running program. What it knows is kept in
    /// `state_file`, and `work_dir` is a folder of its own for downloads;
    /// `restart_args` are the arguments with which a new version finds
    /// the index of this program again.
    pub fn for_program(
        state_file: PathBuf,
        work_dir: PathBuf,
        restart_args: Vec<String>,
        changed: Callback,
        quit: Callback,
    ) -> Updater {
        let installation = Installation::detect();
        log::info!("updates: installed as {installation:?}");
        #[allow(unused_mut)]
        let mut parts = Parts {
            source: Arc::new(fetch::Https::new()),
            feed: FEED.to_string(),
            keys: feed::built_in_keys(),
            current: Version::current(),
            platform: install::platform(),
            installer: Arc::new(SystemInstaller {
                installation: installation.clone(),
                restart_args,
            }),
            installation,
            downloads: DOWNLOADS.to_string(),
            state_file,
            work_dir,
            clock: Arc::new(now),
            first_look: FIRST_LOOK,
            changed,
            quit,
        };
        #[cfg(debug_assertions)]
        trial::apply(&mut parts);
        Updater::new(parts)
    }

    pub fn new(parts: Parts) -> Updater {
        let mut stored = Stored::load(&parts.state_file);
        let before = stored.clone();
        // What became of the installation that was under way?
        let news = stored
            .installing
            .take()
            .and_then(|version| Version::parse(&version))
            .map(|version| {
                if parts.current >= version {
                    News::Updated(parts.current)
                } else {
                    if let Ok(said) = std::fs::read_to_string(parts.work_dir.join("install.log")) {
                        log::warn!("the installation of {version} said: {}", said.trim());
                    }
                    News::NotUpdated(version)
                }
            });
        // A version that has been passed needs no remembering.
        let passed = |version: &Option<String>| {
            version
                .as_deref()
                .and_then(Version::parse)
                .is_none_or(|version| version <= parts.current)
        };
        if passed(&stored.skipped) {
            stored.skipped = None;
        }
        if passed(&stored.found) {
            stored.found = None;
        }
        if stored != before {
            stored.save(&parts.state_file);
        }
        // Downloads of earlier runs are of no use any more.
        let _ = std::fs::remove_dir_all(&parts.work_dir);
        Updater {
            inner: Arc::new(Inner {
                parts,
                started: Instant::now(),
                state: Mutex::new(State {
                    stored,
                    phase: Phase::Unknown,
                    looking: false,
                    news,
                    asked: false,
                    looked: false,
                    retry_at: None,
                    later: None,
                    cancel: Arc::default(),
                    stop: false,
                }),
                wake: Condvar::new(),
            }),
        }
    }

    /// Begin looking for new versions in the background.
    pub fn start(&self) {
        let inner = self.inner.clone();
        let spawned = std::thread::Builder::new()
            .name("updates".into())
            .spawn(move || inner.run());
        if let Err(e) = spawned {
            log::warn!("cannot look for updates: {e}");
        }
    }

    /// Stop looking, and end a download that is on its way.
    pub fn stop(&self) {
        let mut state = self.inner.state.lock().unwrap();
        state.stop = true;
        state.cancel.store(true, Ordering::Relaxed);
        self.inner.wake.notify_all();
    }

    pub fn view(&self) -> View {
        let state = self.inner.state.lock().unwrap();
        let offered = match &state.phase {
            Phase::Available(offer) => Some(offer.version.to_string()),
            _ => None,
        };
        let put_off = match &state.phase {
            Phase::Available(offer) | Phase::InstallFailed(offer, _) => {
                state.later == Some(offer.version)
            }
            _ => false,
        };
        View {
            phase: state.phase.clone(),
            looking: state.looking,
            automatic: state.stored.automatic,
            looked_at: (state.stored.looked_at > 0).then_some(state.stored.looked_at),
            skipped: offered.is_some() && offered == state.stored.skipped,
            put_off,
            news: state.news.clone(),
            signed: !self.inner.parts.keys.is_empty(),
        }
    }

    /// How this copy of the program was installed.
    pub fn installation(&self) -> &Installation {
        &self.inner.parts.installation
    }

    /// The page with the downloads of the newest release.
    pub fn downloads(&self) -> &str {
        &self.inner.parts.downloads
    }

    /// The server that is asked for the newest version.
    pub fn host(&self) -> &str {
        host_of(&self.inner.parts.feed)
    }

    fn change(&self, change: impl FnOnce(&mut State)) {
        let mut state = self.inner.state.lock().unwrap();
        let before = state.stored.clone();
        change(&mut state);
        if state.stored != before {
            state.stored.save(&self.inner.parts.state_file);
        }
        drop(state);
        self.inner.wake.notify_all();
        (self.inner.parts.changed)();
    }

    /// Look for new versions without being asked, or not.
    pub fn set_automatic(&self, automatic: bool) {
        self.change(|state| state.stored.automatic = automatic);
    }

    /// Look now.
    pub fn look_now(&self) {
        self.change(|state| state.asked = true);
    }

    /// Do not mention the offered version again.
    pub fn skip(&self) {
        self.change(|state| {
            if let Phase::Available(offer) | Phase::InstallFailed(offer, _) = &state.phase {
                state.stored.skipped = Some(offer.version.to_string());
                state.phase = Phase::Available(offer.clone());
            }
        });
    }

    /// Do not mention the offered version again before the program next
    /// starts. It stays on offer in the settings.
    pub fn later(&self) {
        self.change(|state| {
            if let Phase::Available(offer) | Phase::InstallFailed(offer, _) = &state.phase {
                state.later = Some(offer.version);
            }
        });
    }

    /// The news has been read.
    pub fn dismiss_news(&self) {
        self.change(|state| state.news = None);
    }

    /// End the download that is on its way.
    pub fn cancel(&self) {
        self.change(|state| state.cancel.store(true, Ordering::Relaxed));
    }

    /// Fetch the offered version and put it in place. The program is asked
    /// to end when the installation waits for that.
    pub fn install(&self) {
        let mut state = self.inner.state.lock().unwrap();
        let offer = match &state.phase {
            Phase::Available(offer) | Phase::InstallFailed(offer, _) => offer.clone(),
            _ => return,
        };
        let Some(package) = offer.package.clone() else {
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        state.cancel = cancel.clone();
        state.phase = Phase::Fetching(offer.clone(), 0);
        drop(state);
        (self.inner.parts.changed)();
        let inner = self.inner.clone();
        let spawned = std::thread::Builder::new()
            .name("update".into())
            .spawn(move || inner.fetch_and_install(offer, package, &cancel));
        if let Err(e) = spawned {
            self.change(|state| {
                if let Phase::Fetching(offer, _) = &state.phase {
                    state.phase = Phase::InstallFailed(offer.clone(), e.to_string());
                }
            });
        }
    }

    /// Have the background thread look at the clock again.
    #[cfg(test)]
    fn nudge(&self) {
        self.inner.wake.notify_all();
    }
}

impl Inner {
    /// The background thread: look when it is time to, or when asked.
    fn run(&self) {
        loop {
            let asked = {
                let mut state = self.state.lock().unwrap();
                loop {
                    if state.stop {
                        return;
                    }
                    if std::mem::take(&mut state.asked) {
                        break true;
                    }
                    state = match self.due_in(&state) {
                        Some(Duration::ZERO) => break false,
                        Some(wait) => self.wake.wait_timeout(state, wait.min(NAP)).unwrap().0,
                        None => self.wake.wait(state).unwrap(),
                    };
                }
            };
            self.look(asked);
        }
    }

    /// How long until the next look without being asked; `None` for never.
    fn due_in(&self, state: &State) -> Option<Duration> {
        if !state.stored.automatic {
            return None;
        }
        if matches!(state.phase, Phase::Fetching(..) | Phase::Installing(..)) {
            // Not while a version is on its way in.
            return Some(NAP);
        }
        let mut wait = self.parts.first_look.saturating_sub(self.started.elapsed());
        if let Some(retry_at) = state.retry_at {
            return Some(wait.max(retry_at.saturating_duration_since(Instant::now())));
        }
        // A newer version that an earlier run found is asked about again
        // soon after the start, so that the window can offer it.
        if state.looked || state.stored.found.is_none() {
            let now = (self.parts.clock)();
            // A time in the future is the clock's doing; look.
            if state.stored.looked_at <= now {
                let good_for = (state.stored.looked_at + DAY).saturating_sub(now);
                wait = wait.max(Duration::from_secs(good_for));
            }
        }
        Some(wait)
    }

    fn look(&self, asked: bool) {
        {
            let mut state = self.state.lock().unwrap();
            if matches!(state.phase, Phase::Fetching(..) | Phase::Installing(..)) {
                return;
            }
            state.looking = true;
        }
        (self.parts.changed)();
        let found = self.newest();
        let mut state = self.state.lock().unwrap();
        state.looking = false;
        let busy = matches!(state.phase, Phase::Fetching(..) | Phase::Installing(..));
        match found {
            Ok(offer) => {
                state.looked = true;
                state.retry_at = None;
                state.stored.looked_at = (self.parts.clock)();
                state.stored.found = offer.as_ref().map(|offer| offer.version.to_string());
                state.stored.save(&self.parts.state_file);
                match &offer {
                    Some(offer) => log::info!("updates: version {} is available", offer.version),
                    None => log::info!("updates: this is the newest version"),
                }
                if !busy {
                    state.phase = match offer {
                        Some(offer) => Phase::Available(offer),
                        None => Phase::Newest,
                    };
                }
            }
            Err(why) => {
                log::info!("updates: cannot look for a new version: {why}");
                state.retry_at = Some(Instant::now() + RETRY);
                // Only somebody who asked is told; what was known before
                // an unasked look stays.
                if asked && !busy {
                    state.phase = Phase::LookFailed(why);
                }
            }
        }
        drop(state);
        (self.parts.changed)();
    }

    /// Ask for the newest release: `None` when this program is it.
    fn newest(&self) -> Result<Option<Offer>, String> {
        let parts = &self.parts;
        let fetch = |url: &str, limit: u64| {
            parts
                .source
                .get(url, limit)
                .map_err(|e: FetchError| e.to_string())
        };
        let manifest = fetch(&parts.feed, feed::MANIFEST_LIMIT)?;
        let release = if parts.keys.is_empty() {
            feed::read_release(&manifest, None)
        } else {
            let signature = fetch(&format!("{}.minisig", parts.feed), feed::SIGNATURE_LIMIT)?;
            let signature = String::from_utf8_lossy(&signature);
            feed::read_release(&manifest, Some((parts.keys.as_slice(), &signature)))
        }
        .map_err(|e| e.to_string())?;
        if release.version <= parts.current {
            return Ok(None);
        }
        let package = parts
            .installation
            .kind()
            .and_then(|kind| release.package_for(&parts.platform, kind))
            .cloned();
        Ok(Some(Offer {
            version: release.version,
            page: release.notes.unwrap_or_else(|| parts.downloads.clone()),
            package,
        }))
    }

    fn fetch_and_install(&self, offer: Offer, package: Package, cancel: &AtomicBool) {
        let result = self.fetch(&offer, &package, cancel).and_then(|file| {
            {
                let mut state = self.state.lock().unwrap();
                state.phase = Phase::Installing(offer.clone());
                state.stored.installing = Some(offer.version.to_string());
                state.stored.save(&self.parts.state_file);
            }
            (self.parts.changed)();
            log::info!("updates: installing version {}", offer.version);
            self.parts
                .installer
                .install(&file, offer.version, &self.parts.work_dir)
                .map_err(Some)
        });
        match result {
            Ok(()) => (self.parts.quit)(),
            Err(why) => {
                let mut state = self.state.lock().unwrap();
                if state.stored.installing.take().is_some() {
                    state.stored.save(&self.parts.state_file);
                }
                state.phase = match why {
                    Some(why) => {
                        log::warn!(
                            "updates: version {} was not installed: {why}",
                            offer.version
                        );
                        Phase::InstallFailed(offer, why)
                    }
                    // Called off.
                    None => Phase::Available(offer),
                };
            }
        }
        (self.parts.changed)();
    }

    /// Fetch the download and compare it with its description. The error
    /// is `None` when the download was called off.
    fn fetch(
        &self,
        offer: &Offer,
        package: &Package,
        cancel: &AtomicBool,
    ) -> Result<PathBuf, Option<String>> {
        let dir = &self.parts.work_dir;
        let disk = |e: std::io::Error| Some(format!("the download could not be written ({e})"));
        std::fs::create_dir_all(dir).map_err(disk)?;
        let file = dir.join(install::file_name(offer.version, package.kind));
        let part = dir.join("download.part");
        let fetched = self
            .fetch_into(&part, package, cancel)
            .and_then(|()| std::fs::rename(&part, &file).map_err(disk));
        match fetched {
            Ok(()) => Ok(file),
            Err(why) => {
                let _ = std::fs::remove_file(&part);
                Err(why)
            }
        }
    }

    fn fetch_into(
        &self,
        part: &Path,
        package: &Package,
        cancel: &AtomicBool,
    ) -> Result<(), Option<String>> {
        let disk = |e: std::io::Error| Some(format!("the download could not be written ({e})"));
        let mut out = std::fs::File::create(part).map_err(disk)?;
        let mut hasher = Sha256::new();
        let mut received = 0u64;
        let mut told = Instant::now();
        self.parts
            .source
            .download(&package.url, package.size, cancel, &mut |piece| {
                out.write_all(piece)?;
                hasher.update(piece);
                received += piece.len() as u64;
                if told.elapsed() >= Duration::from_millis(100) {
                    told = Instant::now();
                    let mut state = self.state.lock().unwrap();
                    if let Phase::Fetching(_, so_far) = &mut state.phase {
                        *so_far = received;
                    }
                    drop(state);
                    (self.parts.changed)();
                }
                Ok(())
            })
            .map_err(|e| match e {
                FetchError::Cancelled => None,
                other => Some(other.to_string()),
            })?;
        out.sync_all().map_err(disk)?;
        if hasher.finalize().as_slice() != package.sha256 {
            return Err(Some(
                "the download is not the file that the release describes".to_string(),
            ));
        }
        Ok(())
    }
}

/// Trying the updater out by hand, in builds that are not releases: the
/// description of a release from another address (an https address all
/// the same), signed with a key from a file.
#[cfg(debug_assertions)]
mod trial {
    use super::*;

    pub fn apply(parts: &mut Parts) {
        let var = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        if let Some(feed) = var("ANYTHING_TRY_UPDATE_FEED") {
            log::warn!("updates: trying out {feed}");
            parts.feed = feed;
            parts.first_look = Duration::from_secs(2);
        }
        if let Some(file) = var("ANYTHING_TRY_UPDATE_KEY") {
            parts.keys = std::fs::read_to_string(&file)
                .map_err(|e| e.to_string())
                .and_then(|text| feed::parse_keys(&text))
                .unwrap_or_else(|why| {
                    log::warn!("updates: no key to try out with in {file}: {why}");
                    Vec::new()
                });
        }
    }
}

#[cfg(test)]
mod tests;
