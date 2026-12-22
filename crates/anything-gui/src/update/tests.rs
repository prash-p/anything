use std::sync::atomic::{AtomicU64, AtomicUsize};

use super::feed::testing::{manifest, Signer};
use super::feed::Kind;
use super::fetch::testing::{Answer, Server, Shelf};
use super::*;

const BASE: &str = "https://downloads.example";
const FEED: &str = "https://downloads.example/latest.json";
const SETUP: &[u8] = b"the setup program of the new version";
const ARCHIVE: &[u8] = b"the archive of the new version";

/// Notes what it is asked to install.
#[derive(Default)]
struct Notes {
    installed: Mutex<Vec<(Version, Vec<u8>)>>,
    fail: Mutex<Option<String>>,
}

impl Installer for Notes {
    fn install(&self, file: &Path, version: Version, _work: &Path) -> Result<(), String> {
        if let Some(why) = &*self.fail.lock().unwrap() {
            return Err(why.clone());
        }
        let content = std::fs::read(file).unwrap();
        self.installed.lock().unwrap().push((version, content));
        Ok(())
    }
}

struct World {
    _tmp: tempfile::TempDir,
    shelf: Arc<Shelf>,
    signer: Signer,
    notes: Arc<Notes>,
    clock: Arc<AtomicU64>,
    quits: Arc<AtomicUsize>,
    state_file: PathBuf,
    work_dir: PathBuf,
}

/// A day in 2026, in seconds since 1970.
const NOW: u64 = 1_796_000_000;

impl World {
    fn new() -> World {
        let tmp = tempfile::tempdir().unwrap();
        World {
            state_file: tmp.path().join("config").join("update.json"),
            work_dir: tmp.path().join("data").join("updates"),
            _tmp: tmp,
            shelf: Arc::default(),
            signer: Signer::new(),
            notes: Arc::default(),
            clock: Arc::new(AtomicU64::new(NOW)),
            quits: Arc::default(),
        }
    }

    /// Publish a release, signed.
    fn publish(&self, version: &str) {
        let manifest = manifest(version, BASE, SETUP, ARCHIVE);
        self.shelf.put(
            &format!("{FEED}.minisig"),
            self.signer.sign(&manifest).as_bytes(),
        );
        self.shelf.put(FEED, &manifest);
        self.shelf
            .put(&format!("{BASE}/anything-{version}-setup.exe"), SETUP);
        self.shelf
            .put(&format!("{BASE}/anything-{version}.tar.gz"), ARCHIVE);
        self.shelf
            .put(&format!("{BASE}/anything-{version}.AppImage"), ARCHIVE);
        self.shelf.put(
            &format!("{BASE}/anything-{version}-anylinux.AppImage"),
            ARCHIVE,
        );
    }

    fn parts(&self) -> Parts {
        let (clock, quits) = (self.clock.clone(), self.quits.clone());
        Parts {
            source: self.shelf.clone(),
            feed: FEED.to_string(),
            keys: vec![self.signer.key()],
            current: Version(0, 2, 0),
            platform: "windows-x86_64".to_string(),
            installation: Installation::WindowsSetup,
            installer: self.notes.clone(),
            downloads: "https://downloads.example/newest".to_string(),
            state_file: self.state_file.clone(),
            work_dir: self.work_dir.clone(),
            clock: Arc::new(move || clock.load(Ordering::Relaxed)),
            first_look: Duration::ZERO,
            changed: Arc::new(|| {}),
            quit: Arc::new(move || {
                quits.fetch_add(1, Ordering::Relaxed);
            }),
        }
    }

    fn updater(&self) -> Updater {
        self.updater_with(|_| {})
    }

    fn updater_with(&self, change: impl FnOnce(&mut Parts)) -> Updater {
        let mut parts = self.parts();
        change(&mut parts);
        Updater::new(parts)
    }

    fn stored(&self) -> Stored {
        Stored::load(&self.state_file)
    }

    fn store(&self, stored: Stored) {
        stored.save(&self.state_file);
    }

    fn asked(&self) -> usize {
        self.shelf.asked.load(Ordering::Relaxed)
    }
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "waited in vain for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Wait until the updater is at rest in some phase other than `Unknown`.
fn settled(updater: &Updater) -> View {
    wait_for("the updater to settle", || {
        let view = updater.view();
        !view.looking
            && !matches!(
                view.phase,
                Phase::Unknown | Phase::Fetching(..) | Phase::Installing(..)
            )
    });
    updater.view()
}

fn offer_of(view: &View) -> Offer {
    match &view.phase {
        Phase::Available(offer) => offer.clone(),
        other => panic!("no offer: {other:?}"),
    }
}

/// Give the background thread time to do what it should not do.
fn a_moment() {
    std::thread::sleep(Duration::from_millis(150));
}

#[test]
fn a_newer_version_is_offered() {
    let world = World::new();
    world.publish("0.3.0");
    let updater = world.updater();
    assert_eq!(updater.view().phase, Phase::Unknown);
    assert_eq!(updater.view().looked_at, None);
    assert!(updater.view().signed);
    updater.start();
    let view = settled(&updater);
    let offer = offer_of(&view);
    assert_eq!(offer.version, Version(0, 3, 0));
    assert_eq!(offer.page, "https://downloads.example/notes/0.3.0");
    let package = offer.package.unwrap();
    assert_eq!(package.kind, Kind::Installer);
    assert_eq!(
        package.url,
        "https://downloads.example/anything-0.3.0-setup.exe"
    );
    assert_eq!(view.looked_at, Some(NOW));
    assert!(!view.skipped);
    // What was found is remembered.
    let stored = world.stored();
    assert_eq!(stored.looked_at, NOW);
    assert_eq!(stored.found.as_deref(), Some("0.3.0"));
    // The description and its signature were asked for, nothing else.
    assert_eq!(world.asked(), 2);
    updater.stop();
}

#[test]
fn this_version_and_older_ones_are_not_offered() {
    for published in ["0.2.0", "0.1.9", "0.0.1"] {
        let world = World::new();
        world.publish(published);
        let updater = world.updater();
        updater.start();
        assert_eq!(settled(&updater).phase, Phase::Newest, "{published}");
        assert_eq!(world.stored().found, None);
        assert_eq!(world.stored().looked_at, NOW);
        updater.stop();
    }
}

#[test]
fn each_installation_is_offered_its_own_download() {
    let world = World::new();
    world.publish("0.3.0");
    let offered = |platform: &str, installation: Installation| {
        let updater = world.updater_with(|parts| {
            parts.platform = platform.to_string();
            parts.installation = installation;
        });
        updater.start();
        let offer = offer_of(&settled(&updater));
        updater.stop();
        offer.package.map(|package| package.url)
    };
    assert_eq!(
        offered("windows-x86_64", Installation::WindowsSetup).as_deref(),
        Some("https://downloads.example/anything-0.3.0-setup.exe")
    );
    assert_eq!(
        offered(
            "linux-x86_64",
            Installation::LinuxPrefix("/home/me/.local".into())
        )
        .as_deref(),
        Some("https://downloads.example/anything-0.3.0.tar.gz")
    );
    // Three downloads for the same system: each copy gets the one that it
    // came from.
    assert_eq!(
        offered(
            "linux-x86_64",
            Installation::AppImage(crate::appimage::Image {
                path: "/home/me/Applications/Anything.AppImage".into(),
                unpacked: false,
            })
        )
        .as_deref(),
        Some("https://downloads.example/anything-0.3.0.AppImage")
    );
    assert_eq!(
        offered(
            "linux-x86_64",
            Installation::AnyLinuxAppImage(crate::appimage::Image {
                path: "/home/me/Applications/Anything-anylinux.AppImage".into(),
                unpacked: false,
            })
        )
        .as_deref(),
        Some("https://downloads.example/anything-0.3.0-anylinux.AppImage")
    );
    for mac in ["macos-aarch64", "macos-x86_64"] {
        assert_eq!(
            offered(
                mac,
                Installation::MacBundle("/Applications/Anything.app".into())
            )
            .as_deref(),
            Some("https://downloads.example/anything-0.3.0-macos.tar.gz")
        );
    }
    // A copy that does not replace itself gets the news and no download,
    assert_eq!(offered("macos-aarch64", Installation::Other), None);
    assert_eq!(offered("linux-x86_64", Installation::Other), None);
    assert_eq!(offered("windows-x86_64", Installation::Other), None);
    // as does a system that the release has nothing for.
    assert_eq!(
        offered("linux-aarch64", Installation::LinuxPrefix("/opt".into())),
        None
    );
    assert_eq!(offered("windows-aarch64", Installation::WindowsSetup), None);
}

#[test]
fn a_release_that_is_not_signed_is_not_believed() {
    let world = World::new();
    world.publish("0.3.0");
    // The signature is of another release.
    let other = manifest("0.4.0", BASE, SETUP, ARCHIVE);
    world.shelf.put(
        &format!("{FEED}.minisig"),
        world.signer.sign(&other).as_bytes(),
    );
    let updater = world.updater();
    updater.start();
    wait_for("the look", || world.asked() >= 2);
    a_moment();
    // Nobody asked, so nobody is told; and nothing is noted as found.
    assert_eq!(updater.view().phase, Phase::Unknown);
    assert_eq!(world.stored().found, None);
    assert_eq!(world.stored().looked_at, 0);
    // Somebody who asks is told.
    updater.look_now();
    let view = settled(&updater);
    assert!(
        matches!(&view.phase, Phase::LookFailed(why) if why.contains("not signed")),
        "{:?}",
        view.phase
    );
    // No signature at all.
    world.shelf.remove(&format!("{FEED}.minisig"));
    updater.look_now();
    wait_for("the look", || world.asked() >= 6);
    let view = settled(&updater);
    assert!(
        matches!(&view.phase, Phase::LookFailed(_)),
        "{:?}",
        view.phase
    );
    // Signed by somebody else.
    let manifest = manifest("0.3.0", BASE, SETUP, ARCHIVE);
    world.shelf.put(
        &format!("{FEED}.minisig"),
        Signer::new().sign(&manifest).as_bytes(),
    );
    updater.look_now();
    wait_for("the look", || world.asked() >= 8);
    let view = settled(&updater);
    assert!(
        matches!(&view.phase, Phase::LookFailed(why) if why.contains("not signed")),
        "{:?}",
        view.phase
    );
    updater.stop();
}

#[test]
fn a_build_without_a_key_announces_and_installs_nothing() {
    let world = World::new();
    world.publish("0.3.0");
    let updater = world.updater_with(|parts| parts.keys.clear());
    assert!(!updater.view().signed);
    updater.start();
    let offer = offer_of(&settled(&updater));
    assert_eq!(
        offer,
        Offer {
            version: Version(0, 3, 0),
            // Not the page that the description names: nobody vouches for
            // it.
            page: "https://downloads.example/newest".to_string(),
            package: None,
        }
    );
    // The signature is not even asked for.
    assert_eq!(world.asked(), 1);
    updater.install();
    a_moment();
    assert_eq!(updater.view().phase, Phase::Available(offer));
    assert!(world.notes.installed.lock().unwrap().is_empty());
    updater.stop();
}

#[test]
fn nothing_is_asked_when_looking_is_switched_off() {
    let world = World::new();
    world.publish("0.3.0");
    world.store(Stored {
        automatic: false,
        ..Stored::default()
    });
    let updater = world.updater();
    assert!(!updater.view().automatic);
    updater.start();
    a_moment();
    assert_eq!(world.asked(), 0);
    assert_eq!(updater.view().phase, Phase::Unknown);
    // Asking by hand still works,
    updater.look_now();
    offer_of(&settled(&updater));
    assert_eq!(world.asked(), 2);
    // and switching it on looks at once, the last look being a day old.
    world.clock.store(NOW + DAY, Ordering::Relaxed);
    updater.set_automatic(true);
    wait_for("the look", || world.asked() == 4);
    assert!(world.stored().automatic);
    // Switching it off is remembered.
    updater.set_automatic(false);
    assert!(!world.stored().automatic);
    world.clock.store(NOW + 3 * DAY, Ordering::Relaxed);
    updater.nudge();
    a_moment();
    assert_eq!(world.asked(), 4);
    updater.stop();
}

#[test]
fn the_newest_version_is_asked_for_once_a_day() {
    let world = World::new();
    world.publish("0.2.0");
    // The last look was an hour ago.
    world.store(Stored {
        looked_at: NOW - 3600,
        ..Stored::default()
    });
    let updater = world.updater();
    updater.start();
    a_moment();
    assert_eq!(world.asked(), 0);
    assert_eq!(updater.view().looked_at, Some(NOW - 3600));
    // Almost a day later: not yet.
    world.clock.store(NOW - 3600 + DAY - 1, Ordering::Relaxed);
    updater.nudge();
    a_moment();
    assert_eq!(world.asked(), 0);
    // A day later.
    world.clock.store(NOW - 3600 + DAY, Ordering::Relaxed);
    updater.nudge();
    wait_for("the look", || world.asked() == 2);
    assert_eq!(settled(&updater).phase, Phase::Newest);
    // And not again until another day has passed.
    updater.nudge();
    a_moment();
    assert_eq!(world.asked(), 2);
    world.clock.store(NOW - 3600 + 2 * DAY, Ordering::Relaxed);
    updater.nudge();
    wait_for("the look", || world.asked() == 4);
    updater.stop();
}

#[test]
fn a_clock_that_was_wrong_does_not_stop_the_looking() {
    let world = World::new();
    world.publish("0.2.0");
    // The last look was "next year".
    world.store(Stored {
        looked_at: NOW + 365 * DAY,
        ..Stored::default()
    });
    let updater = world.updater();
    updater.start();
    assert_eq!(settled(&updater).phase, Phase::Newest);
    assert_eq!(world.stored().looked_at, NOW);
    updater.stop();
}

#[test]
fn a_version_found_earlier_is_offered_again_after_a_restart() {
    let world = World::new();
    world.publish("0.3.0");
    // An hour ago a newer version was found; the program was restarted.
    world.store(Stored {
        looked_at: NOW - 3600,
        found: Some("0.3.0".to_string()),
        ..Stored::default()
    });
    let updater = world.updater();
    updater.start();
    assert_eq!(offer_of(&settled(&updater)).version, Version(0, 3, 0));
    // Once; after that, again once a day.
    updater.nudge();
    a_moment();
    assert_eq!(world.asked(), 2);
    updater.stop();
}

#[test]
fn a_look_that_fails_by_itself_is_kept_quiet() {
    let world = World::new();
    world.publish("0.3.0");
    let updater = world.updater();
    updater.start();
    let offer = offer_of(&settled(&updater));
    // The server goes away. A day later the look fails; the offer stays.
    *world.shelf.broken.lock().unwrap() = Some(FetchError::Network("no route".to_string()));
    world.clock.store(NOW + DAY, Ordering::Relaxed);
    updater.nudge();
    wait_for("the look", || world.asked() == 3);
    a_moment();
    assert_eq!(updater.view().phase, Phase::Available(offer));
    assert_eq!(world.stored().looked_at, NOW);
    // It is not tried again right away,
    updater.nudge();
    a_moment();
    assert_eq!(world.asked(), 3);
    // but somebody who asks gets a try, and the reason.
    updater.look_now();
    wait_for("the look", || world.asked() == 4);
    let view = settled(&updater);
    assert!(
        matches!(&view.phase, Phase::LookFailed(why) if why.contains("no route")),
        "{:?}",
        view.phase
    );
    updater.stop();
}

#[test]
fn a_release_that_cannot_be_found() {
    // As long as nothing has been released where the program looks.
    let world = World::new();
    let updater = world.updater();
    updater.start();
    wait_for("the look", || world.asked() == 1);
    a_moment();
    assert_eq!(updater.view().phase, Phase::Unknown);
    updater.look_now();
    let view = settled(&updater);
    assert_eq!(
        view.phase,
        Phase::LookFailed("the server has no such file".to_string())
    );
    assert_eq!(view.looked_at, None);
    updater.stop();
}

#[test]
fn the_download_is_checked_and_handed_to_the_installer() {
    let world = World::new();
    world.publish("0.3.0");
    let updater = world.updater();
    updater.start();
    let offer = offer_of(&settled(&updater));
    updater.install();
    wait_for("the installation", || {
        world.quits.load(Ordering::Relaxed) == 1
    });
    assert_eq!(updater.view().phase, Phase::Installing(offer));
    assert_eq!(
        *world.notes.installed.lock().unwrap(),
        [(Version(0, 3, 0), SETUP.to_vec())]
    );
    // The download is kept under a name made from the version.
    assert_eq!(
        std::fs::read(world.work_dir.join("anything-0.3.0-setup.exe")).unwrap(),
        SETUP
    );
    assert!(!world.work_dir.join("download.part").exists());
    // What is under way is noted for the next start.
    assert_eq!(world.stored().installing.as_deref(), Some("0.3.0"));
    // Asking twice installs once.
    updater.install();
    a_moment();
    assert_eq!(world.notes.installed.lock().unwrap().len(), 1);
    assert_eq!(world.quits.load(Ordering::Relaxed), 1);
    updater.stop();
}

#[test]
fn a_download_that_is_not_what_the_release_describes_is_not_installed() {
    let world = World::new();
    world.publish("0.3.0");
    let updater = world.updater();
    updater.start();
    let offer = offer_of(&settled(&updater));
    let url = "https://downloads.example/anything-0.3.0-setup.exe";

    // As long as the description says, with other bytes.
    let mut other = SETUP.to_vec();
    other[3] ^= 0x20;
    world.shelf.put(url, &other);
    updater.install();
    let view = settled(&updater);
    assert_eq!(
        view.phase,
        Phase::InstallFailed(
            offer.clone(),
            "the download is not the file that the release describes".to_string()
        )
    );
    // Longer than the description says.
    let mut longer = SETUP.to_vec();
    longer.push(b'!');
    world.shelf.put(url, &longer);
    updater.install();
    let view = settled(&updater);
    assert!(
        matches!(&view.phase, Phase::InstallFailed(_, why) if why.contains("size")),
        "{:?}",
        view.phase
    );
    // Gone.
    world.shelf.remove(url);
    updater.install();
    let view = settled(&updater);
    assert!(
        matches!(&view.phase, Phase::InstallFailed(_, why) if why.contains("no such file")),
        "{:?}",
        view.phase
    );

    // Nothing was installed, nothing is left behind, the program goes on.
    assert!(world.notes.installed.lock().unwrap().is_empty());
    assert_eq!(world.quits.load(Ordering::Relaxed), 0);
    assert_eq!(world.stored().installing, None);
    let left: Vec<_> = std::fs::read_dir(&world.work_dir)
        .map(|dir| dir.flatten().map(|entry| entry.file_name()).collect())
        .unwrap_or_default();
    assert!(left.is_empty(), "{left:?}");

    // With the right file back, trying again works.
    world.shelf.put(url, SETUP);
    updater.install();
    wait_for("the installation", || {
        world.quits.load(Ordering::Relaxed) == 1
    });
    assert_eq!(world.notes.installed.lock().unwrap().len(), 1);
    updater.stop();
}

#[test]
fn an_installation_that_cannot_be_started() {
    let world = World::new();
    world.publish("0.3.0");
    *world.notes.fail.lock().unwrap() = Some("the setup program could not be started".to_string());
    let updater = world.updater();
    updater.start();
    let offer = offer_of(&settled(&updater));
    updater.install();
    let view = settled(&updater);
    assert_eq!(
        view.phase,
        Phase::InstallFailed(offer, "the setup program could not be started".to_string())
    );
    // The program goes on, and the next start has no news of it.
    assert_eq!(world.quits.load(Ordering::Relaxed), 0);
    assert_eq!(world.stored().installing, None);
    updater.stop();
}

#[test]
fn a_download_can_be_called_off() {
    let world = World::new();
    world.publish("0.3.0");
    let updater = world.updater();
    updater.start();
    let offer = offer_of(&settled(&updater));
    // Called off between two pieces of the download.
    let caller = updater.clone();
    *world.shelf.between.lock().unwrap() = Some(Box::new(move || caller.cancel()));
    updater.install();
    let view = settled(&updater);
    assert_eq!(view.phase, Phase::Available(offer));
    assert!(world.notes.installed.lock().unwrap().is_empty());
    assert!(!world.work_dir.join("download.part").exists());
    assert_eq!(world.stored().installing, None);
    // And started again.
    *world.shelf.between.lock().unwrap() = None;
    updater.install();
    wait_for("the installation", || {
        world.quits.load(Ordering::Relaxed) == 1
    });
    updater.stop();
}

#[test]
fn a_version_can_be_put_off_until_the_next_start() {
    let world = World::new();
    world.publish("0.3.0");
    let updater = world.updater();
    updater.start();
    assert!(!settled(&updater).put_off);
    updater.later();
    let view = updater.view();
    // Still on offer, only not mentioned; and nothing of it is kept.
    assert_eq!(offer_of(&view).version, Version(0, 3, 0));
    assert!(view.put_off && !view.skipped);
    assert_eq!(world.stored().skipped, None);
    // Asking again changes nothing about that.
    updater.look_now();
    wait_for("the second look", || {
        world.shelf.asked.load(Ordering::Relaxed) >= 4
    });
    assert!(settled(&updater).put_off);
    updater.stop();

    // The next start mentions it again.
    let updater = world.updater();
    updater.start();
    let view = settled(&updater);
    assert_eq!(offer_of(&view).version, Version(0, 3, 0));
    assert!(!view.put_off);
    updater.stop();
}

#[test]
fn a_version_can_be_passed_over() {
    let world = World::new();
    world.publish("0.3.0");
    let updater = world.updater();
    updater.start();
    assert!(!settled(&updater).skipped);
    updater.skip();
    assert!(updater.view().skipped);
    assert_eq!(world.stored().skipped.as_deref(), Some("0.3.0"));
    updater.stop();

    // Still passed over after a restart …
    let updater = world.updater();
    updater.start();
    let view = settled(&updater);
    assert_eq!(offer_of(&view).version, Version(0, 3, 0));
    assert!(view.skipped);
    updater.stop();

    // … but the version after it is news again.
    world.publish("0.3.1");
    let updater = world.updater();
    updater.start();
    let view = settled(&updater);
    assert_eq!(offer_of(&view).version, Version(0, 3, 1));
    assert!(!view.skipped);
    updater.stop();

    // Once the program is that version or a later one, the note goes.
    let updater = world.updater_with(|parts| parts.current = Version(0, 3, 0));
    assert_eq!(world.stored().skipped, None);
    drop(updater);
}

#[test]
fn the_next_start_tells_what_became_of_the_installation() {
    // The program is the version that was being installed, or a later one.
    for current in [Version(0, 3, 0), Version(0, 3, 1)] {
        let world = World::new();
        world.store(Stored {
            installing: Some("0.3.0".to_string()),
            found: Some("0.3.0".to_string()),
            ..Stored::default()
        });
        std::fs::create_dir_all(&world.work_dir).unwrap();
        std::fs::write(world.work_dir.join("anything-0.3.0-setup.exe"), SETUP).unwrap();
        let updater = world.updater_with(|parts| parts.current = current);
        assert_eq!(updater.view().news, Some(News::Updated(current)));
        // Told once.
        assert_eq!(world.stored().installing, None);
        assert_eq!(world.stored().found, None);
        // The download is cleared away.
        assert!(!world.work_dir.exists());
        updater.dismiss_news();
        assert_eq!(updater.view().news, None);
        let again = world.updater_with(|parts| parts.current = current);
        assert_eq!(again.view().news, None);
    }

    // It is still the old version.
    let world = World::new();
    world.store(Stored {
        installing: Some("0.3.0".to_string()),
        ..Stored::default()
    });
    let updater = world.updater();
    assert_eq!(
        updater.view().news,
        Some(News::NotUpdated(Version(0, 3, 0)))
    );
    assert_eq!(world.stored().installing, None);
}

#[test]
fn settings_that_cannot_be_read_are_the_usual_ones() {
    let world = World::new();
    std::fs::create_dir_all(world.state_file.parent().unwrap()).unwrap();
    std::fs::write(&world.state_file, "{ not json").unwrap();
    assert_eq!(world.stored(), Stored::default());
    std::fs::write(&world.state_file, r#"{"automatic": false, "later": 1}"#).unwrap();
    let stored = world.stored();
    assert!(!stored.automatic);
    assert_eq!(stored.looked_at, 0);
    // A version that is none is no version.
    std::fs::write(
        &world.state_file,
        r#"{"installing": "soon", "skipped": "x", "found": "1"}"#,
    )
    .unwrap();
    let updater = world.updater();
    assert_eq!(updater.view().news, None);
    assert_eq!(world.stored().skipped, None);
    assert_eq!(world.stored().found, None);
}

/// Fetches from a web server of the tests what is asked of the made-up
/// server of the releases, which has an https address as releases must.
struct Elsewhere {
    server: String,
    https: fetch::Https,
}

impl Elsewhere {
    fn real(&self, url: &str) -> String {
        url.replacen(BASE, &self.server, 1)
    }
}

impl Source for Elsewhere {
    fn get(&self, url: &str, limit: u64) -> Result<Vec<u8>, FetchError> {
        self.https.get(&self.real(url), limit)
    }

    fn download(
        &self,
        url: &str,
        size: u64,
        cancel: &AtomicBool,
        piece: &mut dyn FnMut(&[u8]) -> std::io::Result<()>,
    ) -> Result<(), FetchError> {
        self.https.download(&self.real(url), size, cancel, piece)
    }
}

#[test]
fn over_the_network() {
    // The same with a web server instead of a shelf: description,
    // signature and download go through the program's own fetching.
    let world = World::new();
    let server = Server::start();
    let manifest = manifest("0.3.0", BASE, SETUP, ARCHIVE);
    server.put(
        "/latest.json.minisig",
        Answer::File(world.signer.sign(&manifest).into_bytes()),
    );
    server.put("/latest.json", Answer::File(manifest));
    // The download is somewhere else, as it is with the real releases.
    server.put(
        "/anything-0.3.0-setup.exe",
        Answer::Redirect("/storage/9f3a".to_string()),
    );
    server.put("/storage/9f3a", Answer::File(SETUP.to_vec()));
    let updater = world.updater_with(|parts| {
        parts.source = Arc::new(Elsewhere {
            server: server.base.clone(),
            https: fetch::Https::also_this_computer(),
        });
    });
    updater.start();
    let offer = offer_of(&settled(&updater));
    assert_eq!(offer.version, Version(0, 3, 0));
    updater.install();
    wait_for("the installation", || {
        world.quits.load(Ordering::Relaxed) == 1
    });
    assert_eq!(
        *world.notes.installed.lock().unwrap(),
        [(Version(0, 3, 0), SETUP.to_vec())]
    );
    assert_eq!(
        *server.requests.lock().unwrap(),
        [
            "/latest.json",
            "/latest.json.minisig",
            "/anything-0.3.0-setup.exe",
            "/storage/9f3a"
        ]
    );
    updater.stop();
}

#[test]
fn the_server_of_an_address() {
    assert_eq!(host_of("https://github.com/a/b/latest.json"), "github.com");
    assert_eq!(host_of("https://example.org"), "example.org");
    assert_eq!(host_of("https://example.org:8443/x?y#z"), "example.org");
    assert_eq!(host_of("https://me:secret@example.org/x"), "example.org");
    assert_eq!(host_of("http://127.0.0.1:5000/latest.json"), "127.0.0.1");
    assert_eq!(host_of("example.org/x"), "example.org");
    let world = World::new();
    assert_eq!(world.updater().host(), "downloads.example");
}

#[test]
fn where_the_program_looks() {
    // The addresses that are built in belong to the repository of the
    // source, and are https addresses.
    let repository = env!("CARGO_PKG_REPOSITORY");
    assert!(feed::is_https(super::FEED));
    assert!(feed::is_https(DOWNLOADS));
    assert!(DOWNLOADS.starts_with(repository));
    if option_env!("ANYTHING_UPDATE_FEED").is_none_or(str::is_empty) {
        assert_eq!(
            super::FEED,
            format!("{repository}/releases/latest/download/latest.json")
        );
    }
}
