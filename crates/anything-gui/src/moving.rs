//! Moving files and folders into another folder: what cutting and pasting
//! comes to.
//!
//! It is done in two steps, so that a question can be asked between them
//! and answered with "no" while nothing has happened yet. [`plan`] looks at
//! what is to go and at the folder it is to go into, and says which names
//! are taken there. [`carry_out`] moves, and does about a name that is
//! taken what the user answered.
//!
//! Nothing is ever lost on the way:
//!
//! * A name that is taken is never written over. What is to be replaced
//!   goes where deleted files are kept, and only once what replaces it has
//!   arrived in the folder.
//! * To another drive a file cannot be moved, only copied and then deleted
//!   where it was. The original goes when all of it is there, a folder's
//!   when everything in the folder is; a copy that did not get that far is
//!   taken away again.
//!
//! A move that was made can be taken back: [`take_back`] moves everything
//! to where it was, by the same rules, and has what had made room brought
//! back from where deleted files are kept.
//!
//! All of them look at files, which takes its time on a slow drive: the
//! window calls them from a background thread.

use std::collections::HashSet;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use anything_core::table::{join_path, split_path};

/// What a name in a folder belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Folder,
}

impl Kind {
    fn of(meta: &std::fs::Metadata) -> Kind {
        if meta.is_dir() {
            Kind::Folder
        } else {
            Kind::File
        }
    }

    /// The word for it in a sentence.
    pub fn word(self) -> &'static str {
        match self {
            Kind::File => "file",
            Kind::Folder => "folder",
        }
    }
}

/// One file or folder that is to go into the folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    /// Where it is.
    pub from: String,
    /// Its name, which it is to keep.
    pub name: String,
    pub is_dir: bool,
    /// The folder has something of this name already, and what.
    pub taken: Option<Kind>,
}

/// What is to be moved into a folder, as far as looking says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// The folder that everything is to go into.
    pub folder: String,
    /// What can go, in the order it was named.
    pub steps: Vec<Step>,
    /// How many are in the folder already, with nothing to do for them.
    pub here: usize,
    /// How many no longer exist.
    pub gone: usize,
    /// How many are folders that would have to go into themselves: the
    /// folder is one of them, or lies inside one.
    pub into_itself: usize,
}

impl Plan {
    /// The steps whose names are taken in the folder.
    pub fn taken(&self) -> impl Iterator<Item = &Step> {
        self.steps.iter().filter(|step| step.taken.is_some())
    }
}

/// What to do about names that are taken in the folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Leave those where they are, and move the others.
    Skip,
    /// The ones in the folder make room: they go where deleted files are
    /// kept.
    Replace,
    /// Both stay, the one that comes under a name with a number.
    KeepBoth,
}

/// What became of the files that were to be moved.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Moved {
    /// What was moved: where it was, and where it is now.
    pub moved: Vec<(String, String)>,
    /// What made room for something of its name.
    pub replaced: Vec<String>,
    /// How many were left where they are because their name was taken.
    pub skipped: usize,
    /// How many could not be moved, and why the first of them could not.
    pub failed: usize,
    pub reason: Option<String>,
    /// How many were not begun because the user said stop.
    pub left: usize,
}

impl Moved {
    /// What there is to take back of it, if anything was moved.
    pub fn made(&self) -> Option<Made> {
        (!self.moved.is_empty()).then(|| Made {
            moved: self.moved.clone(),
            replaced: self.replaced.clone(),
        })
    }
}

/// A move that was made, as much of it as taking it back needs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Made {
    /// What was moved: where it was, and where it is now.
    pub moved: Vec<(String, String)>,
    /// What made room for something of its name, and is where deleted
    /// files are kept.
    pub replaced: Vec<String>,
}

/// What became of a move that was to be taken back.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Back {
    /// What is back: where it had been moved to, and where it is again.
    pub back: Vec<(String, String)>,
    /// What had made room for one of them and is in its folder again.
    pub restored: Vec<String>,
    /// What had made room and could not be brought back: it is still
    /// where deleted files are kept.
    pub put_away: Vec<String>,
    /// How many are no longer where they were moved to.
    pub gone: usize,
    /// How many stay where they are because, where they were, something
    /// else has their name now.
    pub taken: usize,
    /// How many could not be moved back, and why the first of them could
    /// not.
    pub failed: usize,
    pub reason: Option<String>,
    /// How many were not begun because the user said stop.
    pub stopped: usize,
    /// What is where the move put it and can be taken back yet: what was
    /// not begun, and what could not go back for now.
    pub left: Option<Made>,
}

/// How far a move has come, for whoever watches it, and the way to stop it.
#[derive(Default)]
pub struct Progress {
    total: AtomicUsize,
    /// Which of them is being moved, counted from one.
    at: AtomicUsize,
    /// It goes to another drive, as a copy.
    copying: AtomicBool,
    /// The name that is being moved or, of a folder on its way to another
    /// drive, the file in it that is being copied.
    name: Mutex<String>,
    stop: AtomicBool,
}

/// A look at [`Progress`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stand {
    pub at: usize,
    pub total: usize,
    pub copying: bool,
    pub name: String,
}

impl Progress {
    pub fn stand(&self) -> Stand {
        Stand {
            at: self.at.load(Ordering::Relaxed),
            total: self.total.load(Ordering::Relaxed),
            copying: self.copying.load(Ordering::Relaxed),
            name: self.name.lock().unwrap().clone(),
        }
    }

    /// No more is begun, and a copy that is under way is given up. What
    /// has arrived stays where it is.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn begin(&self, at: usize, name: &str) {
        self.at.store(at, Ordering::Relaxed);
        self.copying.store(false, Ordering::Relaxed);
        self.say(name);
    }

    fn say(&self, name: &str) {
        let mut said = self.name.lock().unwrap();
        said.clear();
        said.push_str(name);
    }
}

/// Look at what moving `paths` into `folder` would take. Paths that lie
/// inside another of them are left out: a folder takes along what is in
/// it. `Err` says why nothing can go into the folder at all.
pub fn plan(paths: &[String], folder: &str) -> Result<Plan, String> {
    // A link to a folder is a folder to put things into.
    match std::fs::metadata(folder) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Err(format!("{folder} is not a folder")),
        Err(_) => return Err(format!("{folder} no longer exists")),
    }
    let mut plan = Plan {
        folder: folder.to_string(),
        ..Plan::default()
    };
    for path in crate::platform::outermost(paths) {
        // A link is moved itself, and not what it points to; one that
        // points nowhere exists all the same.
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            plan.gone += 1;
            continue;
        };
        // (The top of a drive has no folder it is in, and goes nowhere.)
        let Some((parent, name)) = split_path(path) else {
            plan.gone += 1;
            continue;
        };
        if same_folder(parent, folder) {
            plan.here += 1;
            continue;
        }
        if meta.is_dir() && is_within(folder, path) {
            plan.into_itself += 1;
            continue;
        }
        let taken = std::fs::symlink_metadata(join_path(folder, name))
            .ok()
            .map(|there| Kind::of(&there));
        plan.steps.push(Step {
            from: path.clone(),
            name: name.to_string(),
            is_dir: meta.is_dir(),
            taken,
        });
    }
    Ok(plan)
}

/// Are these two paths one folder? As they are written or, where a link
/// leads to it, as the system finds them.
fn same_folder(one: &str, other: &str) -> bool {
    if Path::new(one) == Path::new(other) {
        return true;
    }
    match (std::fs::canonicalize(one), std::fs::canonicalize(other)) {
        (Ok(one), Ok(other)) => one == other,
        _ => false,
    }
}

/// Is `folder` the folder `outer`, or inside it?
fn is_within(folder: &str, outer: &str) -> bool {
    if Path::new(folder).starts_with(outer) {
        return true;
    }
    match (std::fs::canonicalize(folder), std::fs::canonicalize(outer)) {
        (Ok(folder), Ok(outer)) => folder.starts_with(outer),
        _ => false,
    }
}

/// Move what the plan says, one after the other; one that cannot be moved
/// does not stop the others. `answer` is what to do about the names that
/// the plan found taken. A name that was taken since — by one of these
/// very files, when two of them have the same name, or by somebody else —
/// is not asked about: both are kept.
///
/// `put_away` takes what is to be replaced to where deleted files are kept.
pub fn carry_out(
    plan: &Plan,
    answer: Answer,
    progress: &Progress,
    put_away: &dyn Fn(&str) -> Result<(), String>,
) -> Moved {
    let mut outcome = Moved::default();
    progress.total.store(plan.steps.len(), Ordering::Relaxed);
    // The names that this very move gave away in the folder, as a file
    // system that takes capital and small letters for one compares them.
    let mut arrived: HashSet<String> = HashSet::new();
    for (index, step) in plan.steps.iter().enumerate() {
        if progress.stopped() {
            outcome.left = plan.steps.len() - index;
            break;
        }
        progress.begin(index + 1, &step.name);
        let mut fail = |reason: String| {
            outcome.failed += 1;
            outcome.reason.get_or_insert(reason);
        };
        if std::fs::symlink_metadata(&step.from).is_err() {
            fail(format!("{} no longer exists", step.from));
            continue;
        }
        let wanted = join_path(&plan.folder, &step.name);
        let in_the_way = std::fs::symlink_metadata(&wanted).is_ok();
        let asked_about = step.taken.is_some() && !arrived.contains(&step.name.to_lowercase());
        let mut replace = false;
        let target = match (in_the_way, asked_about, answer) {
            (false, _, _) => wanted.clone(),
            (true, true, Answer::Skip) => {
                outcome.skipped += 1;
                continue;
            }
            (true, true, Answer::Replace) => {
                replace = true;
                free_name(&plan.folder, &step.name, step.is_dir)
            }
            (true, true, Answer::KeepBoth) | (true, false, _) => {
                free_name(&plan.folder, &step.name, step.is_dir)
            }
        };
        match move_one(&step.from, &target, &step.name, progress) {
            Ok(()) => {}
            Err(Failure::Stopped) => {
                outcome.left = plan.steps.len() - index;
                break;
            }
            Err(Failure::Because(reason)) => {
                fail(reason);
                continue;
            }
        }
        let mut now = target;
        if replace {
            // It has arrived, under another name: now the one of its name
            // makes room, and it takes the name. If that one cannot be
            // put away, both are there, and that is said.
            match put_away(&wanted) {
                Ok(()) => {
                    outcome.replaced.push(wanted.clone());
                    match std::fs::rename(&now, &wanted) {
                        Ok(()) => now = wanted,
                        Err(e) => log::warn!("cannot rename {now} to {wanted}: {e}"),
                    }
                }
                Err(reason) => fail(format!(
                    "{reason}; both are kept, the new one as {}",
                    split_path(&now).map_or(now.as_str(), |(_, name)| name)
                )),
            }
        }
        if let Some((_, name)) = split_path(&now) {
            arrived.insert(name.to_lowercase());
        }
        arrived.insert(step.name.to_lowercase());
        outcome.moved.push((step.from.clone(), now));
    }
    outcome
}

/// Take a move back: everything goes to where it was, the last that was
/// moved first. Nothing is written over on the way back either: where
/// something else has the name by now, the file stays where the move put
/// it, and so it does when the folder it was in is gone. Those can be
/// taken back yet, when what is in their way has gone. What had made room
/// for a file comes back once that file has left.
///
/// `bring_back` is given the paths that were replaced and brings what was
/// at them back from where deleted files are kept, as far as it can; it
/// returns the ones that are back.
pub fn take_back(
    made: &Made,
    progress: &Progress,
    bring_back: &dyn Fn(&[String]) -> Vec<String>,
) -> Back {
    let mut outcome = Back::default();
    progress.total.store(made.moved.len(), Ordering::Relaxed);
    let replaced: HashSet<&str> = made.replaced.iter().map(String::as_str).collect();
    // What had made room for the ones that are back.
    let mut wanted_back: Vec<String> = Vec::new();
    // The ones that stay for now, the last first.
    let mut stay: Vec<&(String, String)> = Vec::new();
    // How many of them, counted from the first, are still to go.
    let mut to_go = made.moved.len();
    while to_go > 0 {
        if progress.stopped() {
            break;
        }
        let pair = &made.moved[to_go - 1];
        let (was, is) = pair;
        let name = split_path(was).map_or(was.as_str(), |(_, name)| name);
        progress.begin(made.moved.len() - to_go + 1, name);
        let mut fail = |reason: String| {
            outcome.failed += 1;
            outcome.reason.get_or_insert(reason);
        };
        if std::fs::symlink_metadata(is).is_err() {
            outcome.gone += 1;
        } else if std::fs::symlink_metadata(was).is_ok() {
            outcome.taken += 1;
            stay.push(pair);
        } else if !split_path(was).is_some_and(|(folder, _)| Path::new(folder).is_dir()) {
            fail(format!(
                "Cannot put {name} back: the folder it was in no longer exists"
            ));
            stay.push(pair);
        } else {
            match move_one(is, was, name, progress) {
                Ok(()) => {
                    outcome.back.push((is.clone(), was.clone()));
                    if replaced.contains(is.as_str()) {
                        wanted_back.push(is.clone());
                    }
                }
                // (This one is still where the move put it.)
                Err(Failure::Stopped) => break,
                Err(Failure::Because(reason)) => {
                    fail(reason);
                    stay.push(pair);
                }
            }
        }
        to_go -= 1;
    }
    if !wanted_back.is_empty() {
        let back = bring_back(&wanted_back);
        let (restored, put_away): (Vec<String>, Vec<String>) = wanted_back
            .into_iter()
            .partition(|path| back.contains(path));
        outcome.restored = restored;
        outcome.put_away = put_away;
    }
    outcome.stopped = to_go;
    // In the order they were moved in, as before.
    let moved: Vec<(String, String)> = made.moved[..to_go]
        .iter()
        .chain(stay.into_iter().rev())
        .cloned()
        .collect();
    if !moved.is_empty() {
        let replaced = made
            .replaced
            .iter()
            .filter(|path| moved.iter().any(|(_, is)| is == *path))
            .cloned()
            .collect();
        outcome.left = Some(Made { moved, replaced });
    }
    outcome
}

/// A name for `name` that nothing in `folder` has: with a number before
/// the extension, the first that is free. `letter.txt` becomes
/// `letter (2).txt`.
fn free_name(folder: &str, name: &str, is_dir: bool) -> String {
    let (stem, extension) = match name.rfind('.') {
        Some(dot) if dot > 0 && !is_dir => name.split_at(dot),
        _ => (name, ""),
    };
    let mut number = 2u64;
    loop {
        let path = join_path(folder, &format!("{stem} ({number}){extension}"));
        if std::fs::symlink_metadata(&path).is_err() {
            return path;
        }
        number += 1;
    }
}

/// Why something was not moved.
#[derive(Debug, PartialEq, Eq)]
enum Failure {
    /// The user said stop.
    Stopped,
    Because(String),
}

/// What is said of a file that the system would not move.
fn refused(name: &str, e: &io::Error) -> Failure {
    Failure::Because(match e.kind() {
        io::ErrorKind::PermissionDenied => format!(
            "Cannot move {name}: you may not change the folder it is in, or the one it \
             is to go into"
        ),
        _ => format!("Cannot move {name}: {e}"),
    })
}

/// Move one file or folder to the path `to`, at which nothing is.
fn move_one(from: &str, to: &str, name: &str, progress: &Progress) -> Result<(), Failure> {
    match std::fs::rename(from, to) {
        Ok(()) => Ok(()),
        // Another drive: there a file can only be made anew.
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
            move_across(Path::new(from), Path::new(to), name, progress)
        }
        Err(e) => {
            log::warn!("cannot move {from} to {to}: {e}");
            Err(refused(name, &e))
        }
    }
}

/// Move to another drive: copy all of it, then delete it where it was.
fn move_across(from: &Path, to: &Path, name: &str, progress: &Progress) -> Result<(), Failure> {
    progress.copying.store(true, Ordering::Relaxed);
    if let Err(failure) = copy_tree(from, to, name, progress) {
        // Half a copy is of no use to anybody.
        if let Err(e) = remove(to) {
            if e.kind() != io::ErrorKind::NotFound {
                log::warn!("cannot remove what was copied to {}: {e}", to.display());
            }
        }
        return Err(failure);
    }
    remove(from).map_err(|e| {
        log::warn!("cannot remove {} after copying it: {e}", from.display());
        Failure::Because(format!(
            "{name} was copied, but it could not be removed where it was: {e}"
        ))
    })
}

/// Copy a file, a link, or a folder with everything in it.
fn copy_tree(from: &Path, to: &Path, name: &str, progress: &Progress) -> Result<(), Failure> {
    if progress.stopped() {
        return Err(Failure::Stopped);
    }
    let failed = |e: io::Error| {
        log::warn!("cannot copy {} to {}: {e}", from.display(), to.display());
        refused(name, &e)
    };
    let meta = std::fs::symlink_metadata(from).map_err(failed)?;
    let kind = meta.file_type();
    if kind.is_symlink() {
        copy_link(from, to).map_err(failed)
    } else if kind.is_dir() {
        std::fs::create_dir(to).map_err(failed)?;
        for entry in std::fs::read_dir(from).map_err(failed)? {
            let entry = entry.map_err(failed)?;
            let inside = entry.file_name();
            copy_tree(
                &entry.path(),
                &to.join(&inside),
                &inside.to_string_lossy(),
                progress,
            )?;
        }
        // Last, when nothing more is written into it: a folder may be one
        // that nothing can be written into, and what is put into a folder
        // changes its date.
        keep_as_it_was(&meta, to);
        Ok(())
    } else if kind.is_file() {
        progress.say(name);
        std::fs::copy(from, to).map_err(failed)?;
        keep_as_it_was(&meta, to);
        Ok(())
    } else {
        // A pipe, a device: nothing that copying its contents would move.
        Err(Failure::Because(format!(
            "Cannot move {name} to another drive: it is neither a file nor a folder"
        )))
    }
}

/// Make at `to` the link that is at `from`.
fn copy_link(from: &Path, to: &Path) -> io::Result<()> {
    let leads_to = std::fs::read_link(from)?;
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(leads_to, to)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTypeExt as _;
        if std::fs::symlink_metadata(from)?
            .file_type()
            .is_symlink_dir()
        {
            std::os::windows::fs::symlink_dir(leads_to, to)
        } else {
            std::os::windows::fs::symlink_file(leads_to, to)
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (leads_to, to);
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

/// A copy keeps the dates of what it is a copy of, and on Unix who may do
/// what with it. As far as that goes: what does not, is no reason not to
/// have moved the file. (On Windows the system's copy of a file sees to
/// its dates and attributes itself.)
fn keep_as_it_was(meta: &std::fs::Metadata, to: &Path) {
    #[cfg(unix)]
    {
        let mut times = std::fs::FileTimes::new();
        if let Ok(modified) = meta.modified() {
            times = times.set_modified(modified);
        }
        if let Ok(accessed) = meta.accessed() {
            times = times.set_accessed(accessed);
        }
        let dated = std::fs::File::open(to).and_then(|file| file.set_times(times));
        if let Err(e) = dated {
            log::debug!("cannot keep the dates of {}: {e}", to.display());
        }
        if let Err(e) = std::fs::set_permissions(to, meta.permissions()) {
            log::debug!("cannot keep the rights of {}: {e}", to.display());
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (meta, to);
    }
}

/// Delete a file, a link, or a folder with everything in it.
fn remove(path: &Path) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        // On Windows a link to a folder is deleted as a folder is.
        std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path))
    } else if meta.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::path::PathBuf;

    /// A folder to move things about in, with what the tests ask of it.
    struct Place {
        _kept: tempfile::TempDir,
        root: PathBuf,
    }

    impl Place {
        fn new() -> Place {
            let kept = tempfile::tempdir().unwrap();
            // As the system calls it: /private/var/… on a Mac.
            let root = kept.path().canonicalize().unwrap();
            Place { _kept: kept, root }
        }

        fn path(&self, inside: &str) -> String {
            let mut path = self.root.clone();
            path.extend(inside.split('/'));
            path.to_str().unwrap().to_string()
        }

        fn folder(&self, inside: &str) -> String {
            std::fs::create_dir_all(self.path(inside)).unwrap();
            self.path(inside)
        }

        fn file(&self, inside: &str, text: &str) -> String {
            let path = self.path(inside);
            std::fs::create_dir_all(Path::new(&path).parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        }

        fn text(&self, inside: &str) -> Option<String> {
            std::fs::read_to_string(self.path(inside)).ok()
        }

        fn has(&self, inside: &str) -> bool {
            std::fs::symlink_metadata(self.path(inside)).is_ok()
        }

        /// The names in a folder, in order.
        fn names(&self, inside: &str) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(self.path(inside))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    /// Nothing is to be replaced: asking for it is a mistake of the test.
    fn nothing_to_put_away(path: &str) -> Result<(), String> {
        panic!("{path} was to be put away");
    }

    fn go(plan: &Plan, answer: Answer) -> Moved {
        carry_out(plan, answer, &Progress::default(), &nothing_to_put_away)
    }

    #[test]
    fn files_and_folders_go_into_the_folder_with_what_is_in_them() {
        let place = Place::new();
        let letter = place.file("desk/letter.txt", "dear all");
        let photos = place.folder("desk/photos");
        place.file("desk/photos/2024/one.jpg", "1");
        place.file("desk/photos/two.jpg", "2");
        place.file("desk/stays.txt", "here");
        let archive = place.folder("archive");

        let planned = plan(&[letter.clone(), photos.clone()], &archive).unwrap();
        assert_eq!(planned.folder, archive);
        assert_eq!(
            planned.steps,
            [
                Step {
                    from: letter.clone(),
                    name: "letter.txt".into(),
                    is_dir: false,
                    taken: None,
                },
                Step {
                    from: photos.clone(),
                    name: "photos".into(),
                    is_dir: true,
                    taken: None,
                },
            ]
        );
        assert_eq!((planned.here, planned.gone, planned.into_itself), (0, 0, 0));
        // Looking moves nothing.
        assert!(place.has("desk/letter.txt"));

        let progress = Progress::default();
        let outcome = carry_out(&planned, Answer::Skip, &progress, &nothing_to_put_away);
        assert_eq!(
            outcome,
            Moved {
                moved: vec![
                    (letter, place.path("archive/letter.txt")),
                    (photos, place.path("archive/photos")),
                ],
                ..Moved::default()
            }
        );
        assert_eq!(
            place.text("archive/letter.txt").as_deref(),
            Some("dear all")
        );
        assert_eq!(
            place.text("archive/photos/2024/one.jpg").as_deref(),
            Some("1")
        );
        assert_eq!(place.text("archive/photos/two.jpg").as_deref(), Some("2"));
        // They were moved, not copied; and nothing else was touched.
        assert_eq!(place.names("desk"), ["stays.txt"]);
        // Whoever watched saw it come to its end.
        let stand = progress.stand();
        assert_eq!((stand.at, stand.total, stand.copying), (2, 2, false));
        assert_eq!(stand.name, "photos");
    }

    #[test]
    fn what_is_there_already_what_is_gone_and_a_folder_into_itself_are_told_apart() {
        let place = Place::new();
        let here = place.file("archive/here.txt", "in it");
        let gone = place.path("desk/gone.txt");
        let outer = place.folder("outer");
        let inner = place.folder("outer/inner");
        let moves = place.file("desk/moves.txt", "to go");

        // Into the folder a file is in: nothing to do.
        let archive = place.path("archive");
        let stays = plan(&[here.clone(), gone.clone(), moves.clone()], &archive).unwrap();
        assert_eq!((stays.here, stays.gone, stays.into_itself), (1, 1, 0));
        assert_eq!(stays.steps.len(), 1);
        assert_eq!(stays.steps[0].from, moves);
        // However the folder is written.
        let written = format!("{archive}{}", std::path::MAIN_SEPARATOR);
        assert_eq!(plan(std::slice::from_ref(&here), &written).unwrap().here, 1);

        // A folder into itself, or into a folder inside it.
        for folder in [&outer, &inner] {
            let planned = plan(std::slice::from_ref(&outer), folder).unwrap();
            assert_eq!(planned.into_itself, 1, "{folder}");
            assert!(planned.steps.is_empty());
        }
        // But a folder next to one whose name begins like its own.
        let outer_two = place.folder("outer 2");
        assert_eq!(
            plan(std::slice::from_ref(&outer), &outer_two)
                .unwrap()
                .steps
                .len(),
            1
        );

        // What lies inside something that goes, goes with it and is not
        // moved a second time; and nothing is named twice.
        let inside = place.file("outer/inner/deep.txt", "deep");
        let all = plan(
            &[inside, outer.clone(), inner.clone(), outer.clone()],
            &archive,
        )
        .unwrap();
        assert_eq!(all.steps.len(), 1);
        assert_eq!(all.steps[0].from, outer);

        // A folder that is none, or is no more.
        let no_folder = plan(std::slice::from_ref(&moves), &here).unwrap_err();
        assert!(no_folder.contains("is not a folder"), "{no_folder}");
        let nowhere = plan(std::slice::from_ref(&moves), &place.path("nowhere")).unwrap_err();
        assert!(nowhere.contains("no longer exists"), "{nowhere}");

        // A file that went away between looking and moving is said to be
        // gone, and the others go.
        let other = place.file("desk/other.txt", "also");
        let both = plan(&[moves.clone(), other.clone()], &archive).unwrap();
        std::fs::remove_file(&moves).unwrap();
        let outcome = go(&both, Answer::Skip);
        assert_eq!(outcome.moved, [(other, place.path("archive/other.txt"))]);
        assert_eq!(outcome.failed, 1);
        assert!(outcome.reason.unwrap().contains("no longer exists"));
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_is_the_same_by_whichever_way_it_is_reached() {
        let place = Place::new();
        let real = place.folder("real");
        let file = place.file("real/file.txt", "x");
        let inner = place.folder("real/inner");
        std::os::unix::fs::symlink(&real, place.path("link")).unwrap();
        let link = place.path("link");
        // Into its own folder, named through a link.
        assert_eq!(plan(std::slice::from_ref(&file), &link).unwrap().here, 1);
        // Into itself, named through a link.
        let through = format!("{link}/inner");
        assert_eq!(
            plan(std::slice::from_ref(&real), &through)
                .unwrap()
                .into_itself,
            1
        );
        // The link itself is something that can go anywhere, also into
        // the folder it leads to: it is moved, and not that folder.
        let planned = plan(std::slice::from_ref(&link), &inner).unwrap();
        assert_eq!(planned.steps.len(), 1);
        assert!(!planned.steps[0].is_dir);
        let outcome = go(&planned, Answer::Skip);
        assert_eq!(outcome.moved.len(), 1);
        assert!(std::fs::symlink_metadata(place.path("real/inner/link"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(place.has("real/file.txt"));
    }

    /// A folder `archive` in which `letter.txt` and the folder `photos`
    /// are, and a desk with a file and a folder of the same names, and one
    /// more file.
    fn taken(place: &Place) -> Plan {
        place.file("archive/letter.txt", "the old letter");
        place.file("archive/photos/old.jpg", "old");
        let letter = place.file("desk/letter.txt", "the new letter");
        let photos = place.folder("desk/photos");
        place.file("desk/photos/new.jpg", "new");
        let free = place.file("desk/free.txt", "free");
        let planned = plan(&[letter, photos, free], &place.path("archive")).unwrap();
        let taken: Vec<(&str, Kind)> = planned
            .taken()
            .map(|step| (step.name.as_str(), step.taken.unwrap()))
            .collect();
        assert_eq!(
            taken,
            [("letter.txt", Kind::File), ("photos", Kind::Folder)]
        );
        planned
    }

    #[test]
    fn a_name_that_is_taken_can_be_skipped() {
        let place = Place::new();
        let planned = taken(&place);
        let outcome = go(&planned, Answer::Skip);
        assert_eq!(outcome.skipped, 2);
        assert_eq!(
            outcome.moved,
            [(place.path("desk/free.txt"), place.path("archive/free.txt"))]
        );
        assert_eq!((outcome.failed, outcome.left), (0, 0));
        // Both of each are where they were, as they were.
        assert_eq!(
            place.text("desk/letter.txt").as_deref(),
            Some("the new letter")
        );
        assert_eq!(
            place.text("archive/letter.txt").as_deref(),
            Some("the old letter")
        );
        assert_eq!(place.names("desk/photos"), ["new.jpg"]);
        assert_eq!(place.names("archive/photos"), ["old.jpg"]);
    }

    #[test]
    fn of_a_name_that_is_taken_both_can_be_kept() {
        let place = Place::new();
        let planned = taken(&place);
        let outcome = go(&planned, Answer::KeepBoth);
        assert_eq!((outcome.skipped, outcome.failed), (0, 0));
        assert_eq!(
            outcome.moved,
            [
                (
                    place.path("desk/letter.txt"),
                    place.path("archive/letter (2).txt")
                ),
                (place.path("desk/photos"), place.path("archive/photos (2)")),
                (place.path("desk/free.txt"), place.path("archive/free.txt")),
            ]
        );
        assert_eq!(
            place.text("archive/letter.txt").as_deref(),
            Some("the old letter")
        );
        assert_eq!(
            place.text("archive/letter (2).txt").as_deref(),
            Some("the new letter")
        );
        assert_eq!(place.names("archive/photos"), ["old.jpg"]);
        assert_eq!(place.names("archive/photos (2)"), ["new.jpg"]);
        assert!(place.names("desk").is_empty());

        // The next of that name gets the next number.
        let again = place.file("desk/letter.txt", "a third");
        let planned = plan(&[again], &place.path("archive")).unwrap();
        let outcome = go(&planned, Answer::KeepBoth);
        assert_eq!(outcome.moved[0].1, place.path("archive/letter (3).txt"));
    }

    #[test]
    fn what_is_replaced_is_put_away_once_its_successor_has_arrived() {
        let place = Place::new();
        let planned = taken(&place);
        // Where deleted files are kept, for this test: a folder.
        let bin = place.folder("bin");
        let put_away = |path: &str| -> Result<(), String> {
            let (_, name) = split_path(path).unwrap();
            // The one that takes its place is in the folder by now.
            let stem = name.trim_end_matches(".txt");
            let arrived = place.names("archive");
            assert!(
                arrived
                    .iter()
                    .any(|other| other.starts_with(&format!("{stem} (2)"))),
                "{arrived:?}"
            );
            std::fs::rename(path, join_path(&bin, name)).map_err(|e| e.to_string())
        };
        let outcome = carry_out(&planned, Answer::Replace, &Progress::default(), &put_away);
        assert_eq!((outcome.skipped, outcome.failed), (0, 0));
        assert_eq!(
            outcome.replaced,
            [
                place.path("archive/letter.txt"),
                place.path("archive/photos")
            ]
        );
        // Under the names they had, with nothing left of the numbers.
        assert_eq!(
            outcome.moved,
            [
                (
                    place.path("desk/letter.txt"),
                    place.path("archive/letter.txt")
                ),
                (place.path("desk/photos"), place.path("archive/photos")),
                (place.path("desk/free.txt"), place.path("archive/free.txt")),
            ]
        );
        assert_eq!(place.names("archive"), ["free.txt", "letter.txt", "photos"]);
        assert_eq!(
            place.text("archive/letter.txt").as_deref(),
            Some("the new letter")
        );
        assert_eq!(place.names("archive/photos"), ["new.jpg"]);
        // And what was there is not deleted.
        assert_eq!(
            place.text("bin/letter.txt").as_deref(),
            Some("the old letter")
        );
        assert_eq!(place.names("bin/photos"), ["old.jpg"]);
    }

    #[test]
    fn what_cannot_be_put_away_is_not_replaced_and_both_are_kept() {
        let place = Place::new();
        let planned = taken(&place);
        let put_away =
            |path: &str| -> Result<(), String> { Err(format!("Cannot move {path} to the trash")) };
        let outcome = carry_out(&planned, Answer::Replace, &Progress::default(), &put_away);
        assert_eq!(outcome.failed, 2);
        let reason = outcome.reason.unwrap();
        assert!(reason.contains("to the trash"), "{reason}");
        assert!(
            reason.contains("both are kept, the new one as letter (2).txt"),
            "{reason}"
        );
        assert!(outcome.replaced.is_empty());
        // Nothing is lost: all of it is in the folder.
        assert_eq!(outcome.moved.len(), 3);
        assert_eq!(
            place.text("archive/letter.txt").as_deref(),
            Some("the old letter")
        );
        assert_eq!(
            place.text("archive/letter (2).txt").as_deref(),
            Some("the new letter")
        );
        assert_eq!(place.names("archive/photos"), ["old.jpg"]);
        assert_eq!(place.names("archive/photos (2)"), ["new.jpg"]);
        assert!(place.names("desk").is_empty());
    }

    #[test]
    fn two_of_one_name_both_arrive_and_neither_replaces_the_other() {
        let place = Place::new();
        let first = place.file("a/notes.txt", "from a");
        let second = place.file("b/notes.txt", "from b");
        let third = place.file("c/Notes.TXT", "from c");
        let archive = place.folder("archive");
        // Nothing of that name is in the folder: nothing to ask.
        let planned = plan(&[first.clone(), second.clone(), third.clone()], &archive).unwrap();
        assert_eq!(planned.taken().count(), 0);
        let outcome = go(&planned, Answer::Skip);
        assert_eq!(outcome.moved.len(), 3);
        assert_eq!(outcome.moved[0].1, place.path("archive/notes.txt"));
        assert_eq!(outcome.moved[1].1, place.path("archive/notes (2).txt"));
        assert_eq!(place.text("archive/notes.txt").as_deref(), Some("from a"));
        assert_eq!(
            place.text("archive/notes (2).txt").as_deref(),
            Some("from b")
        );
        // The third has the name of the others where capital letters do
        // not count, and its own where they do.
        let third_is = &outcome.moved[2].1;
        assert_eq!(std::fs::read_to_string(third_is).unwrap(), "from c");
        assert_eq!(place.names("archive").len(), 3);

        // With one of that name in the folder, the answer is about that
        // one: the first replaces it, and the second does not replace the
        // first.
        let place = Place::new();
        place.file("archive/notes.txt", "was there");
        let first = place.file("a/notes.txt", "from a");
        let second = place.file("b/notes.txt", "from b");
        let planned = plan(&[first, second], &place.path("archive")).unwrap();
        assert_eq!(planned.taken().count(), 2);
        let put_away: RefCell<Vec<String>> = RefCell::default();
        let outcome = carry_out(&planned, Answer::Replace, &Progress::default(), &|path| {
            put_away
                .borrow_mut()
                .push(std::fs::read_to_string(path).unwrap());
            std::fs::remove_file(path).map_err(|e| e.to_string())
        });
        assert_eq!(*put_away.borrow(), ["was there"]);
        assert_eq!(outcome.failed, 0);
        assert_eq!(place.text("archive/notes.txt").as_deref(), Some("from a"));
        assert_eq!(
            place.text("archive/notes (2).txt").as_deref(),
            Some("from b")
        );

        // So with skipping: what is skipped is the one in the folder's
        // namesake, both times, for it is still there.
        let place = Place::new();
        place.file("archive/notes.txt", "was there");
        let first = place.file("a/notes.txt", "from a");
        let second = place.file("b/notes.txt", "from b");
        let planned = plan(&[first, second], &place.path("archive")).unwrap();
        let outcome = go(&planned, Answer::Skip);
        assert_eq!((outcome.skipped, outcome.moved.len()), (2, 0));
    }

    #[test]
    fn a_name_taken_since_it_was_looked_at_is_not_written_over() {
        let place = Place::new();
        let letter = place.file("desk/letter.txt", "new");
        let archive = place.folder("archive");
        let planned = plan(std::slice::from_ref(&letter), &archive).unwrap();
        assert_eq!(planned.taken().count(), 0);
        // Somebody else was quicker.
        place.file("archive/letter.txt", "theirs");
        for answer in [Answer::Skip, Answer::Replace, Answer::KeepBoth] {
            let outcome = go(&planned, answer);
            assert_eq!(outcome.moved.len(), 1, "{answer:?}");
            assert_eq!(place.text("archive/letter.txt").as_deref(), Some("theirs"));
            let now = &outcome.moved[0].1;
            assert_eq!(std::fs::read_to_string(now).unwrap(), "new");
            // Back, for the next answer.
            std::fs::rename(now, &letter).unwrap();
        }
    }

    #[test]
    fn names_get_their_number_before_the_extension() {
        let place = Place::new();
        let folder = place.folder("f");
        let free = |name: &str, is_dir: bool| {
            let path = free_name(&folder, name, is_dir);
            split_path(&path).unwrap().1.to_string()
        };
        assert_eq!(free("letter.txt", false), "letter (2).txt");
        assert_eq!(free("archive.tar.gz", false), "archive.tar (2).gz");
        assert_eq!(free("Makefile", false), "Makefile (2)");
        // A name that is nothing but an extension, and a folder's dot.
        assert_eq!(free(".profile", false), ".profile (2)");
        assert_eq!(free("photos.2024", true), "photos.2024 (2)");
        assert_eq!(free("über uns.txt", false), "über uns (2).txt");
        // The first that is free.
        place.file("f/letter (2).txt", "");
        place.folder("f/letter (3).txt");
        assert_eq!(free("letter.txt", false), "letter (4).txt");
    }

    /// A tree as a drive might hold it: files, a folder in a folder, an
    /// empty folder, a link, and a date from long ago.
    fn tree(place: &Place) -> String {
        let tree = place.folder("drive/tree");
        place.file("drive/tree/top.txt", "top");
        place.file("drive/tree/sub/deep/leaf.txt", "leaf");
        place.folder("drive/tree/empty");
        #[cfg(unix)]
        std::os::unix::fs::symlink("top.txt", place.path("drive/tree/link")).unwrap();
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        let times = std::fs::FileTimes::new().set_modified(old);
        let file = std::fs::File::options()
            .write(true)
            .open(place.path("drive/tree/top.txt"))
            .unwrap();
        file.set_times(times).unwrap();
        tree
    }

    #[test]
    fn to_another_drive_everything_is_copied_before_the_original_goes() {
        let place = Place::new();
        let tree = tree(&place);
        place.folder("other");
        let to = place.path("other/tree");
        let progress = Progress::default();
        move_across(Path::new(&tree), Path::new(&to), "tree", &progress).unwrap();
        assert!(!place.has("drive/tree"));
        assert_eq!(place.text("other/tree/top.txt").as_deref(), Some("top"));
        assert_eq!(
            place.text("other/tree/sub/deep/leaf.txt").as_deref(),
            Some("leaf")
        );
        assert!(place.names("other/tree/empty").is_empty());
        assert!(progress.stand().copying);
        #[cfg(unix)]
        {
            // The link is a link still, and the file has the date it had.
            let link = std::fs::symlink_metadata(place.path("other/tree/link")).unwrap();
            assert!(link.file_type().is_symlink());
            assert_eq!(
                std::fs::read_link(place.path("other/tree/link")).unwrap(),
                Path::new("top.txt")
            );
            let modified = std::fs::metadata(place.path("other/tree/top.txt"))
                .unwrap()
                .modified()
                .unwrap();
            let secs = modified
                .duration_since(std::time::SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            assert_eq!(secs, 1_000_000_000);
        }
        assert_eq!(place.names("other"), ["tree"]);

        // A single file, the same way.
        let file = place.file("drive/one.txt", "one");
        move_across(
            Path::new(&file),
            Path::new(&place.path("other/one.txt")),
            "one.txt",
            &progress,
        )
        .unwrap();
        assert!(!place.has("drive/one.txt"));
        assert_eq!(place.text("other/one.txt").as_deref(), Some("one"));
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_nothing_may_be_written_into_arrives_as_one() {
        use std::os::unix::fs::PermissionsExt;
        let place = Place::new();
        let locked = place.folder("drive/locked");
        place.file("drive/locked/inside.txt", "in");
        let only_read = std::fs::Permissions::from_mode(0o555);
        std::fs::set_permissions(&locked, only_read).unwrap();
        place.folder("other");
        let to = place.path("other/locked");
        let copied = copy_tree(
            Path::new(&locked),
            Path::new(&to),
            "locked",
            &Progress::default(),
        );
        assert_eq!(copied, Ok(()));
        assert_eq!(place.text("other/locked/inside.txt").as_deref(), Some("in"));
        let mode = std::fs::metadata(&to).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o555);
        // So that the folders of the test can be cleared away.
        for path in [&locked, &to] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_copy_that_fails_half_way_is_taken_away_and_the_original_stays() {
        use std::os::unix::fs::PermissionsExt;
        let place = Place::new();
        let tree = tree(&place);
        // A file that cannot be read stops the copy.
        let secret = place.file("drive/tree/sub/secret.txt", "not for you");
        std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&secret).is_ok() {
            eprintln!("whoever runs this may read everything: not tested");
            return;
        }
        place.folder("other");
        let to = place.path("other/tree");
        let failure = move_across(
            Path::new(&tree),
            Path::new(&to),
            "tree",
            &Progress::default(),
        )
        .unwrap_err();
        let Failure::Because(reason) = failure else {
            panic!("it was not stopped");
        };
        assert!(reason.contains("secret.txt"), "{reason}");
        // Nothing of the copy is left, and nothing of the original gone.
        assert!(place.names("other").is_empty());
        assert_eq!(place.text("drive/tree/top.txt").as_deref(), Some("top"));
        assert_eq!(
            place.text("drive/tree/sub/deep/leaf.txt").as_deref(),
            Some("leaf")
        );
        assert!(place.has("drive/tree/sub/secret.txt"));
    }

    /// Where a second drive is at hand, files really go from one to the
    /// other: on Linux the memory that programs share is a file system of
    /// its own.
    #[cfg(target_os = "linux")]
    #[test]
    fn what_is_pasted_on_another_drive_is_copied_there_and_gone_here() {
        use std::os::unix::fs::MetadataExt;
        let place = Place::new();
        let Ok(other) = tempfile::tempdir_in("/dev/shm") else {
            eprintln!("no second drive here: not tested");
            return;
        };
        let drive = |path: &Path| std::fs::metadata(path).unwrap().dev();
        if drive(other.path()) == drive(&place.root) {
            eprintln!("no second drive here: not tested");
            return;
        }
        let there = other.path().to_str().unwrap().to_string();
        let tree = tree(&place);
        let file = place.file("drive/one.txt", "one");
        std::fs::write(other.path().join("one.txt"), "was there").unwrap();

        let planned = plan(&[tree.clone(), file.clone()], &there).unwrap();
        assert_eq!(planned.taken().count(), 1);
        let progress = Progress::default();
        let outcome = carry_out(&planned, Answer::KeepBoth, &progress, &nothing_to_put_away);
        assert_eq!((outcome.moved.len(), outcome.failed), (2, 0), "{outcome:?}");
        assert!(progress.stand().copying);
        let read = |inside: &str| std::fs::read_to_string(other.path().join(inside)).ok();
        assert_eq!(read("tree/top.txt").as_deref(), Some("top"));
        assert_eq!(read("tree/sub/deep/leaf.txt").as_deref(), Some("leaf"));
        assert!(other.path().join("tree/empty").is_dir());
        assert_eq!(read("one.txt").as_deref(), Some("was there"));
        assert_eq!(read("one (2).txt").as_deref(), Some("one"));
        assert!(place.names("drive").is_empty());

        // And back, where the one that is there makes room.
        let back = place.file("drive/one (2).txt", "in the way");
        let comes = other
            .path()
            .join("one (2).txt")
            .to_str()
            .unwrap()
            .to_string();
        let planned = plan(std::slice::from_ref(&comes), &place.path("drive")).unwrap();
        let outcome = carry_out(&planned, Answer::Replace, &Progress::default(), &|path| {
            assert_eq!(path, back);
            std::fs::remove_file(path).map_err(|e| e.to_string())
        });
        assert_eq!(outcome.moved, [(comes, back.clone())], "{outcome:?}");
        assert_eq!(outcome.replaced, [back]);
        assert_eq!(place.text("drive/one (2).txt").as_deref(), Some("one"));
        assert_eq!(place.names("drive"), ["one (2).txt"]);
        assert_eq!(read("one (2).txt"), None);
    }

    #[test]
    fn a_move_that_is_stopped_leaves_the_rest_where_it_is() {
        let place = Place::new();
        let files: Vec<String> = (1..=4)
            .map(|number| place.file(&format!("desk/{number}.txt"), "x"))
            .collect();
        let archive = place.folder("archive");
        let planned = plan(&files, &archive).unwrap();
        // Stopped before it began.
        let progress = Progress::default();
        progress.stop();
        let outcome = carry_out(&planned, Answer::Skip, &progress, &nothing_to_put_away);
        assert_eq!(
            (outcome.moved.len(), outcome.left, outcome.failed),
            (0, 4, 0)
        );
        assert_eq!(place.names("desk").len(), 4);

        // Stopped while the second was being put away: what has arrived
        // stays, and no more is begun.
        place.file("archive/2.txt", "in the way");
        let planned = plan(&files, &archive).unwrap();
        let progress = Progress::default();
        let outcome = carry_out(&planned, Answer::Replace, &progress, &|path| {
            progress.stop();
            std::fs::remove_file(path).map_err(|e| e.to_string())
        });
        assert_eq!(outcome.moved.len(), 2);
        assert_eq!((outcome.left, outcome.failed, outcome.skipped), (2, 0, 0));
        assert_eq!(place.names("desk"), ["3.txt", "4.txt"]);
        assert_eq!(place.names("archive"), ["1.txt", "2.txt"]);

        // A copy to another drive that is stopped is given up as a whole.
        let tree = tree(&place);
        place.folder("other");
        let to = place.path("other/tree");
        let progress = Progress::default();
        progress.stop();
        let stopped = move_across(Path::new(&tree), Path::new(&to), "tree", &progress);
        assert_eq!(stopped, Err(Failure::Stopped));
        assert!(place.names("other").is_empty());
        assert!(place.has("drive/tree/top.txt"));
    }

    /// Nothing had made room: asking for it back is a mistake of the test.
    fn nothing_to_bring_back(paths: &[String]) -> Vec<String> {
        panic!("{paths:?} were to be brought back");
    }

    #[test]
    fn a_move_that_is_taken_back_leaves_everything_as_it_was() {
        let place = Place::new();
        let letter = place.file("desk/letter.txt", "dear all");
        let photos = place.folder("desk/photos");
        place.file("desk/photos/2024/one.jpg", "1");
        let notes = place.file("shelf/notes.txt", "from the shelf");
        place.file("archive/notes.txt", "was in the archive");
        let archive = place.folder("archive");

        // From two folders, and one of them under another name than it had.
        let planned = plan(&[letter.clone(), photos.clone(), notes.clone()], &archive).unwrap();
        let outcome = go(&planned, Answer::KeepBoth);
        assert_eq!(
            place.names("archive"),
            ["letter.txt", "notes (2).txt", "notes.txt", "photos"]
        );
        let made = outcome.made().unwrap();
        assert_eq!(made.moved, outcome.moved);
        // (Nothing was moved: there is nothing to take back.)
        assert_eq!(Moved::default().made(), None);

        let progress = Progress::default();
        let outcome = take_back(&made, &progress, &nothing_to_bring_back);
        assert_eq!(
            outcome,
            Back {
                // The last first.
                back: vec![
                    (place.path("archive/notes (2).txt"), notes),
                    (place.path("archive/photos"), photos),
                    (place.path("archive/letter.txt"), letter),
                ],
                ..Back::default()
            }
        );
        assert_eq!(progress.stand().total, 3);
        assert_eq!(place.names("archive"), ["notes.txt"]);
        assert_eq!(
            place.text("archive/notes.txt").as_deref(),
            Some("was in the archive")
        );
        assert_eq!(place.names("desk"), ["letter.txt", "photos"]);
        assert_eq!(place.text("desk/letter.txt").as_deref(), Some("dear all"));
        assert_eq!(place.text("desk/photos/2024/one.jpg").as_deref(), Some("1"));
        assert_eq!(place.names("shelf"), ["notes.txt"]);
        assert_eq!(
            place.text("shelf/notes.txt").as_deref(),
            Some("from the shelf")
        );
    }

    #[test]
    fn what_had_made_room_comes_back_when_the_move_is_taken_back() {
        let place = Place::new();
        let planned = taken(&place);
        let bin = place.folder("bin");
        let put_away = |path: &str| -> Result<(), String> {
            let (_, name) = split_path(path).unwrap();
            std::fs::rename(path, join_path(&bin, name)).map_err(|e| e.to_string())
        };
        let moved = carry_out(&planned, Answer::Replace, &Progress::default(), &put_away);
        let made = moved.made().unwrap();
        assert_eq!(made.replaced.len(), 2);

        // Of the two that had made room, only the letter can be found.
        let asked: RefCell<Vec<String>> = RefCell::default();
        let bring_back = |paths: &[String]| -> Vec<String> {
            asked.borrow_mut().extend(paths.iter().cloned());
            let letter = place.path("archive/letter.txt");
            // What had taken their names has left by now.
            for path in paths {
                assert!(std::fs::symlink_metadata(path).is_err(), "{path}");
            }
            std::fs::rename(join_path(&bin, "letter.txt"), &letter).unwrap();
            vec![letter]
        };
        let outcome = take_back(&made, &Progress::default(), &bring_back);
        assert_eq!(outcome.back.len(), 3);
        assert_eq!((outcome.gone, outcome.taken, outcome.failed), (0, 0, 0));
        assert_eq!(outcome.left, None);
        // The one that had not made room for anything is not asked for.
        assert_eq!(
            *asked.borrow(),
            [
                place.path("archive/photos"),
                place.path("archive/letter.txt")
            ]
        );
        assert_eq!(outcome.restored, [place.path("archive/letter.txt")]);
        assert_eq!(outcome.put_away, [place.path("archive/photos")]);
        assert_eq!(place.names("archive"), ["letter.txt"]);
        assert_eq!(
            place.text("archive/letter.txt").as_deref(),
            Some("the old letter")
        );
        assert_eq!(place.names("desk"), ["free.txt", "letter.txt", "photos"]);
        assert_eq!(
            place.text("desk/letter.txt").as_deref(),
            Some("the new letter")
        );
        assert_eq!(place.names("desk/photos"), ["new.jpg"]);
        assert_eq!(place.names("bin"), ["photos"]);
    }

    #[test]
    fn nothing_is_written_over_on_the_way_back_either() {
        let place = Place::new();
        let files: Vec<String> = ["desk/taken.txt", "desk/gone.txt", "shelf/homeless.txt"]
            .iter()
            .map(|inside| place.file(inside, "moved"))
            .collect();
        let fine = place.file("desk/fine.txt", "moved");
        place.file("archive/old.txt", "the old one");
        let archive = place.folder("archive");
        let mut all = files.clone();
        all.extend([fine.clone(), place.file("desk/old.txt", "the new one")]);
        let planned = plan(&all, &archive).unwrap();
        let moved = carry_out(&planned, Answer::Replace, &Progress::default(), &|path| {
            std::fs::remove_file(path).map_err(|e| e.to_string())
        });
        assert_eq!((moved.moved.len(), moved.replaced.len()), (5, 1));
        let made = moved.made().unwrap();

        // Since then: another file has the name of the first where it was,
        // the second was deleted, the folder of the third is gone, and the
        // one that replaced another cannot leave the folder it is in.
        place.file("desk/taken.txt", "somebody else's");
        std::fs::remove_file(place.path("archive/gone.txt")).unwrap();
        std::fs::remove_dir(place.path("shelf")).unwrap();
        place.file("desk/old.txt", "in the way");

        let outcome = take_back(&made, &Progress::default(), &nothing_to_bring_back);
        assert_eq!(outcome.back, [(place.path("archive/fine.txt"), fine)]);
        assert_eq!((outcome.gone, outcome.taken, outcome.failed), (1, 2, 1));
        let reason = outcome.reason.clone().unwrap();
        assert!(
            reason.contains("homeless.txt") && reason.contains("no longer exists"),
            "{reason}"
        );
        // Nobody said stop. What is in the way now may not be for ever:
        // those can be taken back yet, with what one of them replaced;
        // not the one that is gone.
        assert_eq!(outcome.stopped, 0);
        let left = outcome.left.clone().unwrap();
        let names = |pairs: &[(String, String)]| -> Vec<String> {
            pairs
                .iter()
                .map(|(was, _)| split_path(was).unwrap().1.to_string())
                .collect()
        };
        assert_eq!(names(&left.moved), ["taken.txt", "homeless.txt", "old.txt"]);
        assert_eq!(left.replaced, made.replaced);
        // What stays where the move put it, stays as it is; what took a
        // name in the meantime does too. And what had made room is not
        // asked for while its successor is where it was.
        assert_eq!(
            place.names("archive"),
            ["homeless.txt", "old.txt", "taken.txt"]
        );
        assert_eq!(place.text("archive/taken.txt").as_deref(), Some("moved"));
        assert_eq!(
            place.text("archive/old.txt").as_deref(),
            Some("the new one")
        );
        assert_eq!(
            place.text("desk/taken.txt").as_deref(),
            Some("somebody else's")
        );
        assert_eq!(place.text("desk/old.txt").as_deref(), Some("in the way"));
        assert_eq!(place.names("desk"), ["fine.txt", "old.txt", "taken.txt"]);
        assert!(!place.has("shelf"));

        // The names are free again, and the folder is there: the rest goes
        // back when asked again, and what had made room comes back.
        std::fs::remove_file(place.path("desk/taken.txt")).unwrap();
        std::fs::remove_file(place.path("desk/old.txt")).unwrap();
        place.folder("shelf");
        let rest = take_back(&left, &Progress::default(), &|paths| {
            assert_eq!(paths, [place.path("archive/old.txt")]);
            place.file("archive/old.txt", "the old one");
            paths.to_vec()
        });
        assert_eq!(rest.back.len(), 3);
        assert_eq!(
            (rest.gone, rest.taken, rest.failed, rest.left.is_some()),
            (0, 0, 0, false)
        );
        assert_eq!(rest.restored, [place.path("archive/old.txt")]);
        assert_eq!(place.names("archive"), ["old.txt"]);
        assert_eq!(place.names("desk"), ["fine.txt", "old.txt", "taken.txt"]);
        assert_eq!(place.text("desk/old.txt").as_deref(), Some("the new one"));
        assert_eq!(place.names("shelf"), ["homeless.txt"]);
    }

    #[test]
    fn taking_back_that_is_stopped_can_be_gone_on_with() {
        let place = Place::new();
        let files: Vec<String> = (1..=4)
            .map(|number| place.file(&format!("desk/{number}.txt"), "new"))
            .collect();
        place.file("archive/2.txt", "old");
        let archive = place.folder("archive");
        let bin = place.folder("bin");
        let planned = plan(&files, &archive).unwrap();
        let moved = carry_out(&planned, Answer::Replace, &Progress::default(), &|path| {
            std::fs::rename(path, join_path(&bin, "2.txt")).map_err(|e| e.to_string())
        });
        let made = moved.made().unwrap();
        assert_eq!(made.replaced, [place.path("archive/2.txt")]);

        // Stopped before it began: all of it is left to take back.
        let progress = Progress::default();
        progress.stop();
        let outcome = take_back(&made, &progress, &nothing_to_bring_back);
        assert_eq!(
            outcome,
            Back {
                stopped: 4,
                left: Some(made.clone()),
                ..Back::default()
            }
        );
        assert_eq!(place.names("archive").len(), 4);

        // Stopped on the way: what is back stays there, and what is left
        // is said, with what had made room for it.
        let (progress, seen) = (Progress::default(), Progress::default());
        let outcome = std::thread::scope(|scope| {
            scope.spawn(|| {
                // (As a person does who sees the first ones arrive.)
                while !place.has("desk/4.txt") && !seen.stopped() {
                    std::thread::yield_now();
                }
                progress.stop();
            });
            let outcome = take_back(&made, &progress, &nothing_to_bring_back_yet);
            seen.stop();
            outcome
        });
        let left = outcome.left.clone().unwrap_or_default();
        assert_eq!(outcome.back.len() + left.moved.len(), 4, "{outcome:?}");
        assert_eq!(outcome.stopped, left.moved.len());
        assert_eq!((outcome.gone, outcome.taken, outcome.failed), (0, 0, 0));
        assert_eq!(left.moved, made.moved[..left.moved.len()]);
        for (was, is) in &left.moved {
            assert!(Path::new(is).exists() && !Path::new(was).exists());
        }
        for (was, is) in &outcome.back {
            assert!(Path::new(is).exists() && !Path::new(was).exists());
        }
        // The second had replaced another: that is known for as long as
        // it is not back.
        let second_left = left.moved.len() >= 2;
        assert_eq!(left.replaced.len(), usize::from(second_left));

        // The rest, when asked again.
        let rest = take_back(&left, &Progress::default(), &|paths| {
            std::fs::rename(join_path(&bin, "2.txt"), &paths[0]).unwrap();
            paths.to_vec()
        });
        assert_eq!(rest.back.len(), left.moved.len());
        assert_eq!(rest.left, None);
        assert_eq!(place.names("desk"), ["1.txt", "2.txt", "3.txt", "4.txt"]);
        if second_left {
            assert_eq!(rest.restored, [place.path("archive/2.txt")]);
            assert_eq!(place.text("archive/2.txt").as_deref(), Some("old"));
        }
    }

    /// For a test that may or may not get as far as the one that had
    /// replaced another: then that one is not found.
    fn nothing_to_bring_back_yet(_: &[String]) -> Vec<String> {
        Vec::new()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_move_to_another_drive_is_taken_back_as_a_copy_too() {
        use std::os::unix::fs::MetadataExt;
        let place = Place::new();
        let Ok(other) = tempfile::tempdir_in("/dev/shm") else {
            eprintln!("no second drive here: not tested");
            return;
        };
        let drive = |path: &Path| std::fs::metadata(path).unwrap().dev();
        if drive(other.path()) == drive(&place.root) {
            eprintln!("no second drive here: not tested");
            return;
        }
        let there = other.path().to_str().unwrap().to_string();
        let tree = tree(&place);
        let dated = |path: &str| std::fs::metadata(path).unwrap().modified().unwrap();
        let before = dated(&place.path("drive/tree/top.txt"));
        let planned = plan(std::slice::from_ref(&tree), &there).unwrap();
        let made = go(&planned, Answer::Skip).made().unwrap();
        assert!(place.names("drive").is_empty());

        let progress = Progress::default();
        let outcome = take_back(&made, &progress, &nothing_to_bring_back);
        assert_eq!(outcome.back, [(join_path(&there, "tree"), tree)]);
        assert!(progress.stand().copying);
        assert_eq!(std::fs::read_dir(other.path()).unwrap().count(), 0);
        assert_eq!(place.text("drive/tree/top.txt").as_deref(), Some("top"));
        assert_eq!(
            place.text("drive/tree/sub/deep/leaf.txt").as_deref(),
            Some("leaf")
        );
        assert!(Path::new(&place.path("drive/tree/empty")).is_dir());
        assert_eq!(
            std::fs::read_link(place.path("drive/tree/link")).unwrap(),
            Path::new("top.txt")
        );
        assert_eq!(dated(&place.path("drive/tree/top.txt")), before);
    }
}
