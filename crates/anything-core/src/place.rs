//! Where the settings are kept, and the folders that move with them.
//!
//! The indexed folders are written down by their full paths, and a full
//! path is only good where it was written. A memory stick that holds the
//! program, its index and the folders that are indexed is `E:` on one
//! computer and `F:` on the next, `/media/ann/STICK` here and
//! `/run/media/ben/STICK` there; a home folder that was moved to a new
//! computer may have another name. The folders are all there, under
//! another path, and an index that goes by the old one finds none of them.
//!
//! So the folder that holds the settings is noted down next to them
//! (`place.json`), and when the settings are found somewhere else than
//! noted, they have been moved, and the question is what moved along. The
//! two places are compared from the end: `E:\Tools\anything-data` and
//! `F:\Tools\anything-data` have `Tools\anything-data` in common, and what
//! is left says that `E:\` has become `F:\` ([`Move::between`]). An indexed
//! folder under the old path whose counterpart under the new one is there
//! is taken to be that folder ([`follow`]); the folders left out inside it
//! go with it. A folder that has no counterpart stays as it was written: it
//! was somewhere else all along, like the documents on the computer that
//! the stick was made on.
//!
//! Sometimes both are there, the folder as it was written and its
//! counterpart. The computer that the stick is plugged into has a drive
//! `E:` of its own; or only the settings were moved, into a folder further
//! down on the same drive, and the drive is where it was. Then the index
//! is asked ([`came_along`]): the folder that has the files that the index
//! knows is the folder that was indexed.
//!
//! What follows from a folder having moved — its rows in the file table,
//! the record of what was opened — is the engine's to see to; this module
//! works on paths as text, so that the paths of every system can be tried
//! on any.

use std::io;
use std::path::{Path, MAIN_SEPARATOR};

use serde::{Deserialize, Serialize};

use crate::config::{normalize_root, Config, DataPaths};

/// The format of the note.
const FORMAT: u32 = 1;

/// How paths are written on a system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Style {
    pub separator: char,
    /// `Photos` and `photos` are one folder.
    pub ignores_case: bool,
}

impl Style {
    /// The style of the system this program runs on.
    pub const HERE: Style = Style {
        separator: MAIN_SEPARATOR,
        ignores_case: cfg!(any(windows, target_os = "macos")),
    };

    fn same(self, a: &str, b: &str) -> bool {
        a == b || (self.ignores_case && a.to_lowercase() == b.to_lowercase())
    }

    /// The parts of an absolute path. What comes first stands for where
    /// the path begins: nothing for `/`, the drive for `E:\`.
    fn parts(self, path: &str) -> Vec<&str> {
        let mut parts: Vec<&str> = path.split(self.separator).collect();
        while parts.len() > 1 && parts.last() == Some(&"") {
            parts.pop();
        }
        parts
    }

    fn join(self, parts: &[&str]) -> String {
        match parts {
            // `/`, and `E:\`: these keep their separator.
            [""] => self.separator.to_string(),
            [drive] if drive.ends_with(':') => format!("{drive}{}", self.separator),
            _ => parts.join(&self.separator.to_string()),
        }
    }

    /// What is left of `path` below `ancestor`, if it is that folder or
    /// lies in it.
    fn below<'p, 'a>(self, path: &'p [&'a str], ancestor: &[&str]) -> Option<&'p [&'a str]> {
        let fits =
            path.len() >= ancestor.len() && path.iter().zip(ancestor).all(|(a, b)| self.same(a, b));
        fits.then(|| &path[ancestor.len()..])
    }
}

/// A folder that has become another: everything that was under `from` is
/// under `to` now, if it is anywhere.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Move {
    pub from: String,
    pub to: String,
}

impl Move {
    /// What moved when the folder `before` is found as `now`: the two with
    /// what they have in common at the end taken off. `None` when they are
    /// one place.
    pub fn between(before: &str, now: &str, style: Style) -> Option<Move> {
        let (old, new) = (style.parts(before), style.parts(now));
        if before.is_empty() || now.is_empty() {
            return None;
        }
        if old.len() == new.len() && old.iter().zip(&new).all(|(a, b)| style.same(a, b)) {
            return None;
        }
        // Where a path begins is not a folder that could have kept its
        // name: it stays.
        let mut common = 0;
        while common + 1 < old.len()
            && common + 1 < new.len()
            && style.same(old[old.len() - 1 - common], new[new.len() - 1 - common])
        {
            common += 1;
        }
        Some(Move {
            from: style.join(&old[..old.len() - common]),
            to: style.join(&new[..new.len() - common]),
        })
    }

    /// Where `path` is after the move, if it was under what moved.
    pub fn of(&self, path: &str, style: Style) -> Option<String> {
        let (path, from, to) = (
            style.parts(path),
            style.parts(&self.from),
            style.parts(&self.to),
        );
        let rest = style.below(&path, &from)?;
        let mut parts = to;
        parts.extend_from_slice(rest);
        Some(style.join(&parts))
    }
}

/// Have the folders of `config` follow a move: each indexed folder that
/// was under what moved, and that `came_along` to where its counterpart
/// is (asked with the folder and the counterpart), becomes that
/// counterpart, and what is left out inside it goes along. Returns the
/// folders that did, each with what it was and what it is.
pub fn follow(
    config: &mut Config,
    moved: &Move,
    style: Style,
    mut came_along: impl FnMut(&str, &str) -> bool,
) -> Vec<(String, String)> {
    let mut followed: Vec<(String, String)> = Vec::new();
    for root in &config.roots {
        let Some(counterpart) = moved.of(root, style) else {
            continue;
        };
        // A folder that is indexed under its new path already is not
        // indexed twice.
        if counterpart == *root
            || config.roots.contains(&counterpart)
            || !came_along(root, &counterpart)
        {
            continue;
        }
        followed.push((root.clone(), counterpart));
    }
    if followed.is_empty() {
        return followed;
    }
    let along = |path: &str| along(&followed, path, style);
    for root in &mut config.roots {
        if let Some(to) = along(root) {
            *root = to;
        }
    }
    for folder in config
        .excluded_folders
        .iter_mut()
        .chain(&mut config.names_only)
    {
        if let Some(to) = along(folder) {
            *folder = to;
        }
    }
    // Of the patterns, those that are written with a path in such a folder.
    for pattern in &mut config.exclude {
        if pattern.contains(style.separator) {
            if let Some(to) = along(pattern) {
                *pattern = to;
            }
        }
    }
    config.normalize();
    followed
}

/// Where a path that was in one of the folders that `followed` a move is
/// now.
pub fn along(followed: &[(String, String)], path: &str, style: Style) -> Option<String> {
    followed.iter().find_map(|(from, to)| {
        Move {
            from: from.clone(),
            to: to.clone(),
        }
        .of(path, style)
    })
}

/// Is `path` the folder `ancestor`, or in it?
pub fn is_within(path: &str, ancestor: &str, style: Style) -> bool {
    style
        .below(&style.parts(path), &style.parts(ancestor))
        .is_some()
}

/// Has the folder that is indexed as `was` become `now`, its counterpart
/// after a move? `known` are names of files and folders that the index
/// has right in it; a handful will do.
///
/// A counterpart that is not there is no counterpart, and one that is
/// there when the folder itself is gone is the folder. With both there,
/// one inside the other, nothing has gone anywhere: the settings were
/// moved within the folder, or out of it. Otherwise the folder is the one
/// of the two that has more of what the index knows — the counterpart,
/// if they have the same: the settings are there, after all.
pub fn came_along(was: &str, now: &str, known: &[String], style: Style) -> bool {
    let (old, new) = (Path::new(was), Path::new(now));
    if !new.is_dir() {
        return false;
    }
    if !old.is_dir() {
        return true;
    }
    if is_within(now, was, style) || is_within(was, now, style) {
        return false;
    }
    let has = |folder: &Path| {
        known
            .iter()
            .filter(|name| folder.join(name).symlink_metadata().is_ok())
            .count()
    };
    has(new) >= has(old)
}

#[derive(Serialize, Deserialize)]
struct Stored {
    format: u32,
    folder: String,
}

/// The folder that holds the settings, spelled the way indexed folders
/// are, so that the two can be compared. `None` while there is no such
/// folder.
pub fn of_settings(paths: &DataPaths) -> Option<String> {
    let folder = paths.config_file.parent()?;
    let folder = std::path::absolute(folder).ok()?;
    normalize_root(folder.to_str()?).ok()
}

/// The folder noted in `file`: where the settings were when they were last
/// used. `None` when nothing was noted, or nothing that can be read.
pub fn noted(file: &Path) -> Option<String> {
    let text = std::fs::read_to_string(file).ok()?;
    let stored: Stored = serde_json::from_str(&text).ok()?;
    (stored.format == FORMAT && !stored.folder.is_empty()).then_some(stored.folder)
}

/// Note `folder` in `file`, in one piece.
pub fn note(file: &Path, folder: &str) -> io::Result<()> {
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let stored = Stored {
        format: FORMAT,
        folder: folder.to_string(),
    };
    let json = serde_json::to_string_pretty(&stored).map_err(io::Error::other)?;
    let tmp = file.with_extension("json.tmp");
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, file)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOWS: Style = Style {
        separator: '\\',
        ignores_case: true,
    };
    const UNIX: Style = Style {
        separator: '/',
        ignores_case: false,
    };

    fn between(before: &str, now: &str, style: Style) -> Option<(String, String)> {
        Move::between(before, now, style).map(|moved| (moved.from, moved.to))
    }

    fn pair(from: &str, to: &str) -> Option<(String, String)> {
        Some((from.to_string(), to.to_string()))
    }

    #[test]
    fn a_stick_gets_another_drive_letter() {
        assert_eq!(
            between(
                r"E:\Tools\anything-data",
                r"F:\Tools\anything-data",
                WINDOWS
            ),
            pair(r"E:\", r"F:\")
        );
        // Right at the top of the drive, and the drive itself.
        assert_eq!(
            between(r"E:\anything-data", r"G:\anything-data", WINDOWS),
            pair(r"E:\", r"G:\")
        );
        assert_eq!(between(r"E:\", r"G:\", WINDOWS), pair(r"E:\", r"G:\"));
    }

    #[test]
    fn a_stick_is_mounted_somewhere_else() {
        assert_eq!(
            between(
                "/media/ann/STICK/anything-data",
                "/run/media/ben/STICK/anything-data",
                UNIX
            ),
            pair("/media/ann", "/run/media/ben")
        );
        // Under another name altogether.
        assert_eq!(
            between("/media/ann/STICK/tools/data", "/mnt/usb/tools/data", UNIX),
            pair("/media/ann/STICK", "/mnt/usb")
        );
        // From a folder to the top, and back.
        assert_eq!(
            between("/mnt/usb/data", "/data", UNIX),
            pair("/mnt/usb", "/")
        );
        assert_eq!(
            between("/data", "/mnt/usb/data", UNIX),
            pair("/", "/mnt/usb")
        );
    }

    #[test]
    fn the_same_place_has_not_moved() {
        assert_eq!(
            between(
                "/home/ann/.config/anything",
                "/home/ann/.config/anything",
                UNIX
            ),
            None
        );
        assert_eq!(between(r"E:\Data", r"e:\data", WINDOWS), None);
        // Where case counts, it does.
        assert_eq!(
            between("/srv/Data", "/srv/data", UNIX),
            pair("/srv/Data", "/srv/data")
        );
        assert_eq!(between("", "/srv/data", UNIX), None);
    }

    #[test]
    fn a_folder_that_was_renamed_took_only_itself_along() {
        assert_eq!(
            between("/home/ann/old", "/home/ann/new", UNIX),
            pair("/home/ann/old", "/home/ann/new")
        );
    }

    #[test]
    fn paths_under_what_moved_are_found_again() {
        let stick = Move {
            from: r"E:\".into(),
            to: r"F:\".into(),
        };
        let of = |path: &str| stick.of(path, WINDOWS);
        assert_eq!(of(r"E:\"), Some(r"F:\".into()));
        assert_eq!(of(r"E:\Photos\2024"), Some(r"F:\Photos\2024".into()));
        assert_eq!(of(r"e:\Photos"), Some(r"F:\Photos".into()));
        assert_eq!(of(r"C:\Users\ann"), None);

        let home = Move {
            from: "/home/ann".into(),
            to: "/home/ben".into(),
        };
        let of = |path: &str| home.of(path, UNIX);
        assert_eq!(of("/home/ann"), Some("/home/ben".into()));
        assert_eq!(
            of("/home/ann/Documents/"),
            Some("/home/ben/Documents".into())
        );
        // A name that begins the same is another folder.
        assert_eq!(of("/home/annette/Documents"), None);
        assert_eq!(of("/home/Ann/Documents"), None);

        let up = Move {
            from: "/mnt/usb".into(),
            to: "/".into(),
        };
        assert_eq!(up.of("/mnt/usb/a/b", UNIX), Some("/a/b".into()));
        assert_eq!(up.of("/mnt/usb", UNIX), Some("/".into()));
        let down = Move {
            from: "/".into(),
            to: "/mnt/usb".into(),
        };
        assert_eq!(down.of("/a/b", UNIX), Some("/mnt/usb/a/b".into()));
        assert_eq!(down.of("/", UNIX), Some("/mnt/usb".into()));
    }

    fn config(roots: &[&str]) -> Config {
        Config {
            roots: roots.iter().map(|root| root.to_string()).collect(),
            exclude: vec!["node_modules".into()],
            ..Config::default()
        }
    }

    #[test]
    fn folders_follow_when_their_counterparts_are_there() {
        let mut config = config(&[
            "/media/ann/STICK/Photos",
            "/media/ann/STICK/Music",
            "/home/ann/Documents",
        ]);
        config.excluded_folders = vec![
            "/media/ann/STICK/Photos/raw".into(),
            "/home/ann/Documents/old".into(),
        ];
        config.exclude.push("/media/ann/STICK/Photos/*.tmp".into());
        config.exclude.push("/home/ann/Documents/*.tmp".into());
        config.names_only = vec![
            "/media/ann/STICK/Photos".into(),
            "/media/ann/STICK/Music".into(),
        ];
        let moved = Move {
            from: "/media/ann".into(),
            to: "/run/media/ben".into(),
        };
        // The music is not on the stick any more.
        let followed = follow(&mut config, &moved, UNIX, |was, now| {
            assert!(was.starts_with("/media/ann/STICK/"), "{was}");
            now == "/run/media/ben/STICK/Photos"
        });
        assert_eq!(
            followed,
            vec![(
                "/media/ann/STICK/Photos".to_string(),
                "/run/media/ben/STICK/Photos".to_string()
            )]
        );
        assert_eq!(
            config.roots,
            vec![
                "/home/ann/Documents",
                "/media/ann/STICK/Music",
                "/run/media/ben/STICK/Photos"
            ]
        );
        assert_eq!(
            config.excluded_folders,
            vec!["/home/ann/Documents/old", "/run/media/ben/STICK/Photos/raw"]
        );
        assert_eq!(
            config.exclude,
            vec![
                "node_modules",
                "/run/media/ben/STICK/Photos/*.tmp",
                "/home/ann/Documents/*.tmp"
            ]
        );
        // Found by name only where it was, it is where it is now.
        assert_eq!(
            config.names_only,
            vec!["/media/ann/STICK/Music", "/run/media/ben/STICK/Photos"]
        );
        assert_eq!(
            along(&followed, "/media/ann/STICK/Photos/2024/a.jpg", UNIX),
            Some("/run/media/ben/STICK/Photos/2024/a.jpg".to_string())
        );
        assert_eq!(along(&followed, "/media/ann/STICK/Music/a.mp3", UNIX), None);
    }

    #[test]
    fn nothing_follows_to_where_nothing_is() {
        let mut config = config(&[r"E:\", r"C:\Users\ann\Documents"]);
        let before = config.clone();
        let moved = Move {
            from: r"E:\".into(),
            to: r"F:\".into(),
        };
        assert!(follow(&mut config, &moved, WINDOWS, |_, _| false).is_empty());
        assert_eq!(config, before);
        // And a whole drive follows as one folder.
        let followed = follow(&mut config, &moved, WINDOWS, |was, now| {
            (was, now) == (r"E:\", r"F:\")
        });
        assert_eq!(followed, vec![(r"E:\".to_string(), r"F:\".to_string())]);
        assert!(config.roots.contains(&r"F:\".to_string()));
        assert!(config
            .roots
            .contains(&r"C:\Users\ann\Documents".to_string()));
    }

    #[test]
    fn a_folder_is_not_indexed_twice_for_having_moved() {
        // The folder is on the list under its new path already.
        let mut config = config(&["/mnt/a/files", "/mnt/b/files"]);
        let before = config.clone();
        let moved = Move {
            from: "/mnt/a".into(),
            to: "/mnt/b".into(),
        };
        assert!(follow(&mut config, &moved, UNIX, |_, _| true).is_empty());
        assert_eq!(config, before);
    }

    #[test]
    fn one_folder_is_in_another_or_is_not() {
        assert!(is_within("/a/b", "/a", UNIX));
        assert!(is_within("/a", "/a", UNIX));
        assert!(is_within("/a", "/", UNIX));
        assert!(!is_within("/ab", "/a", UNIX));
        assert!(!is_within("/a", "/a/b", UNIX));
        assert!(is_within(r"e:\tools", r"E:\", WINDOWS));
        assert!(!is_within(r"F:\tools", r"E:\", WINDOWS));
    }

    /// Folders to ask about: `names` made in each of `folders` under a
    /// temporary folder.
    fn folders(layout: &[(&str, &[&str])]) -> (tempfile::TempDir, String) {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        for (folder, names) in layout {
            std::fs::create_dir_all(base.join(folder)).unwrap();
            for name in *names {
                std::fs::write(base.join(folder).join(name), "").unwrap();
            }
        }
        let base = base.to_str().unwrap().to_string();
        (tmp, base)
    }

    fn known(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn a_folder_came_along_when_only_its_counterpart_is_there() {
        let (_tmp, base) = folders(&[("new/photos", &["a.jpg"])]);
        let here =
            |folder: &str| format!("{base}/{folder}").replace('/', std::path::MAIN_SEPARATOR_STR);
        let names = known(&["a.jpg", "b.jpg"]);
        assert!(came_along(
            &here("old/photos"),
            &here("new/photos"),
            &names,
            Style::HERE
        ));
        // Whatever is in it: it is where the folder would be.
        assert!(came_along(
            &here("old/photos"),
            &here("new/photos"),
            &known(&["z"]),
            Style::HERE
        ));
        // No counterpart, nothing to come along to.
        assert!(!came_along(
            &here("old/photos"),
            &here("new/music"),
            &names,
            Style::HERE
        ));
        assert!(!came_along(
            &here("new/photos"),
            &here("old/photos"),
            &names,
            Style::HERE
        ));
    }

    #[test]
    fn of_two_folders_the_one_with_the_files_is_the_folder() {
        let (_tmp, base) = folders(&[
            ("ann/photos", &["a.jpg", "b.jpg", "c.jpg"]),
            ("ben/photos", &["a.jpg", "x.jpg"]),
            ("cat/photos", &["a.jpg", "b.jpg", "c.jpg", "more.jpg"]),
            ("dan/photos", &[]),
        ]);
        let here =
            |folder: &str| format!("{base}/{folder}").replace('/', std::path::MAIN_SEPARATOR_STR);
        let names = known(&["a.jpg", "b.jpg", "c.jpg"]);
        let asked = |was: &str, now: &str| came_along(&here(was), &here(now), &names, Style::HERE);
        // Another folder of the same name: the files are where they were.
        assert!(!asked("ann/photos", "ben/photos"));
        assert!(!asked("ann/photos", "dan/photos"));
        // The other way round: what is written is somebody else's folder.
        assert!(asked("ben/photos", "ann/photos"));
        assert!(asked("dan/photos", "ann/photos"));
        // A copy: the one next to the settings.
        assert!(asked("ann/photos", "cat/photos"));
        assert!(asked("cat/photos", "ann/photos"));
        // Nothing known about either.
        assert!(came_along(
            &here("ann/photos"),
            &here("ben/photos"),
            &[],
            Style::HERE
        ));
    }

    #[test]
    fn a_folder_that_is_where_it_was_went_nowhere() {
        // The settings went into a folder further down, or came out of
        // one: the counterpart is inside the folder, or around it.
        let (_tmp, base) = folders(&[("stick/tools", &["a.txt"]), ("stick", &["a.txt"])]);
        let here =
            |folder: &str| format!("{base}/{folder}").replace('/', std::path::MAIN_SEPARATOR_STR);
        let names = known(&["a.txt"]);
        assert!(!came_along(
            &here("stick"),
            &here("stick/tools"),
            &names,
            Style::HERE
        ));
        assert!(!came_along(
            &here("stick/tools"),
            &here("stick"),
            &names,
            Style::HERE
        ));
    }

    #[test]
    fn the_note_is_read_back() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("settings").join("place.json");
        assert_eq!(noted(&file), None);
        note(&file, "/media/ann/STICK/anything-data").unwrap();
        assert_eq!(
            noted(&file).as_deref(),
            Some("/media/ann/STICK/anything-data")
        );
        note(&file, r"F:\anything-data").unwrap();
        assert_eq!(noted(&file).as_deref(), Some(r"F:\anything-data"));
        std::fs::write(&file, "what").unwrap();
        assert_eq!(noted(&file), None);
    }

    #[test]
    fn the_place_of_the_settings_is_spelled_like_a_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().canonicalize().unwrap().join("data");
        let paths = DataPaths::in_dir(&folder);
        // Not there yet.
        assert_eq!(of_settings(&paths), None);
        std::fs::create_dir_all(&folder).unwrap();
        assert_eq!(
            of_settings(&paths),
            Some(normalize_root(folder.to_str().unwrap()).unwrap())
        );
    }
}
