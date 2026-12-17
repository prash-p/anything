//! Filters: searches with a name, to narrow whatever is searched for down
//! to a kind of file with one click.
//!
//! A filter is a name and a piece of the search language (see
//! [`crate::query`]): `type:video`, `ext:mp4;mkv`, `ext:sfv;par;par2`,
//! `type:image size:>1mb`, `in:/mnt/video ext:avi`, `type:audio
//! ext:!wav`. While one is chosen, a file is a result only if it matches
//! the filter as well as what was typed.
//!
//! The program comes with a few ([`standard`]). They are a list like any
//! other: each can be changed or removed, and others added. The list is
//! kept in `filters.json` next to the settings, once it is not the standard
//! one any more.

use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::query::{self, Now, SearchOptions};
use crate::text::fold;

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Filter {
    /// What the filter is called, in the list and on the command line.
    pub name: String,
    /// What it lets through, in the search language.
    #[serde(default)]
    pub search: String,
}

impl Filter {
    pub fn new(name: &str, search: &str) -> Filter {
        Filter {
            name: name.to_string(),
            search: search.to_string(),
        }
    }

    /// What the search language does not understand of this filter, in
    /// words for the person who wrote it.
    pub fn problems(&self) -> Vec<String> {
        query::parse(&self.search, &SearchOptions::default(), Now::system()).warnings
    }
}

/// The filters the program comes with.
pub fn standard() -> Vec<Filter> {
    [
        ("Documents", "type:document"),
        ("Images", "type:image"),
        ("Audio", "type:audio"),
        ("Video", "type:video"),
        ("Archives", "type:archive"),
        ("Folders", "folder:"),
    ]
    .iter()
    .map(|(name, search)| Filter::new(name, search))
    .collect()
}

/// The filter of that name, whatever the case of its letters.
pub fn find<'a>(filters: &'a [Filter], name: &str) -> Option<&'a Filter> {
    let wanted = fold(name.trim());
    if wanted.is_empty() {
        return None;
    }
    filters.iter().find(|filter| fold(&filter.name) == wanted)
}

/// A list as it is kept: names and searches without spaces around them,
/// none without a name, and every name once (the first of them stays).
pub fn tidy(filters: Vec<Filter>) -> Vec<Filter> {
    let mut out: Vec<Filter> = Vec::with_capacity(filters.len());
    for filter in filters {
        let filter = Filter::new(filter.name.trim(), filter.search.trim());
        if !filter.name.is_empty() && find(&out, &filter.name).is_none() {
            out.push(filter);
        }
    }
    out
}

/// The form of the file. A higher number: written by a version that this
/// one does not understand.
const FORMAT: u32 = 2;
/// The form in which what is in a folder was asked for with `folder:` and
/// its path, which is `in:` now (see [`query::folder_paths_to_in`]). Such a
/// file is read as it was meant, and written in the form of today when the
/// filters are next changed.
const FORMAT_BEFORE_IN: u32 = 1;

#[derive(Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    format: u32,
    #[serde(default)]
    filters: Vec<Filter>,
}

/// The filters kept in `file`; the standard ones if there is no such file.
/// A file that cannot be understood is put aside (`filters.json.bad`), for
/// somebody's own filters may be in it, and the standard ones are used.
pub fn load(file: &Path) -> Vec<Filter> {
    let bytes = match std::fs::read(file) {
        Ok(bytes) => bytes,
        Err(e) => {
            if e.kind() != io::ErrorKind::NotFound {
                log::warn!("cannot read {}: {e}", file.display());
            }
            return standard();
        }
    };
    match serde_json::from_slice::<Stored>(&bytes) {
        Ok(stored) if stored.format == FORMAT => tidy(stored.filters),
        Ok(mut stored) if stored.format == FORMAT_BEFORE_IN => {
            for filter in &mut stored.filters {
                if let Some(now) = query::folder_paths_to_in(&filter.search) {
                    filter.search = now;
                }
            }
            tidy(stored.filters)
        }
        not_understood => {
            match not_understood {
                Ok(stored) => log::warn!(
                    "{} has format {}, which this version does not know",
                    file.display(),
                    stored.format
                ),
                Err(e) => log::warn!("{} cannot be understood: {e}", file.display()),
            }
            if let Err(e) = std::fs::rename(file, file.with_extension("json.bad")) {
                log::warn!("cannot put {} aside: {e}", file.display());
            }
            standard()
        }
    }
}

/// Keep `filters` in `file`. The standard list is kept by there being no
/// file, so that a later version's standard filters are those of somebody
/// who never changed them.
pub fn save(file: &Path, filters: &[Filter]) -> io::Result<()> {
    let filters = tidy(filters.to_vec());
    if filters == standard() {
        return match std::fs::remove_file(file) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let stored = Stored {
        format: FORMAT,
        filters,
    };
    let json = serde_json::to_string_pretty(&stored).map_err(io::Error::other)?;
    // Whole or not at all.
    let temporary = file.with_extension("json.tmp");
    std::fs::write(&temporary, json)?;
    std::fs::rename(&temporary, file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_standard_filters_are_understood() {
        let filters = standard();
        assert!(filters.len() >= 4);
        for filter in &filters {
            assert_eq!(filter.problems(), Vec::<String>::new(), "{}", filter.name);
            let query = query::parse(&filter.search, &SearchOptions::default(), Now::system());
            assert!(!query.is_empty(), "{} lets everything through", filter.name);
        }
        assert_eq!(tidy(filters.clone()), filters);
    }

    #[test]
    fn a_filter_is_found_by_its_name_in_any_case() {
        let filters = standard();
        assert_eq!(find(&filters, "video").unwrap().search, "type:video");
        assert_eq!(find(&filters, " VIDEO ").unwrap().name, "Video");
        assert!(find(&filters, "vid").is_none());
        assert!(find(&filters, "").is_none());
    }

    #[test]
    fn a_list_is_tidied() {
        let tidied = tidy(vec![
            Filter::new("  Films ", " ext:mp4;mkv  "),
            Filter::new("", "type:image"),
            Filter::new("films", "ext:avi"),
            Filter::new("Parity", "ext:sfv;par;par2"),
        ]);
        assert_eq!(
            tidied,
            [
                Filter::new("Films", "ext:mp4;mkv"),
                Filter::new("Parity", "ext:sfv;par;par2"),
            ]
        );
    }

    #[test]
    fn what_a_filter_does_not_mean_is_said() {
        assert!(Filter::new("Films", "ext:mp4;mkv").problems().is_empty());
        let problems = Filter::new("Ships", "type:spaceship").problems();
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("spaceship"), "{problems:?}");
        // Files in a folder, kinds of files, and all but some of them.
        for search in [
            "in:/mnt/video ext:avi",
            r"in:C:\Videos;D:\Films type:video",
            "in:~/Music;~/Videos;!~/Videos/tmp type:audio;video",
            "in:video;films ext:avi",
            "type:audio ext:!wav",
            "type:audio AND NOT ext:wav OR ext:flac",
        ] {
            let problems = Filter::new("Mine", search).problems();
            assert_eq!(problems, Vec::<String>::new(), "{search}");
        }
        // Folders that are to have an extension: the files in a folder
        // are what was meant, and how to ask for them is said.
        let problems = Filter::new("Films", "folder:video ext:avi").problems();
        assert_eq!(problems.len(), 1);
        assert!(problems[0].ends_with("instead: in:video"), "{problems:?}");
    }

    #[test]
    fn filters_of_before_look_in_the_folders_they_looked_in() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("filters.json");
        // As they were written when `folder:` with a path said where to
        // look, and with a name which folders to list.
        let before = r#"{"format":1,"filters":[
            {"name":"Films","search":"folder:/mnt/video ext:avi;mkv"},
            {"name":"Mine","search":"folder:~/Music;~/Videos;!~/Videos/tmp"},
            {"name":"Sources","search":"folder:src"},
            {"name":"Folders","search":"folder:"}]}"#;
        std::fs::write(&file, before).unwrap();
        let filters = load(&file);
        assert_eq!(
            filters,
            [
                Filter::new("Films", "in:/mnt/video ext:avi;mkv"),
                Filter::new("Mine", "in:~/Music;~/Videos;!~/Videos/tmp"),
                Filter::new("Sources", "folder:src"),
                Filter::new("Folders", "folder:"),
            ]
        );
        for filter in &filters {
            assert_eq!(filter.problems(), Vec::<String>::new(), "{}", filter.name);
        }
        // The file is left as it was until the filters are changed, and
        // what is written then is not taken for the old form again.
        assert_eq!(std::fs::read_to_string(&file).unwrap(), before);
        let mut mine = filters.clone();
        mine.push(Filter::new("Paths", "folder:/mnt/video"));
        save(&file, &mine).unwrap();
        assert_eq!(load(&file), mine);
    }

    #[test]
    fn filters_are_kept_in_a_file() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("settings").join("filters.json");
        // No file: the standard ones.
        assert_eq!(load(&file), standard());

        let mut mine = standard();
        mine.push(Filter::new("Parity", "ext:sfv;par;par2"));
        mine[3] = Filter::new("Video", "ext:mp4;mkv");
        save(&file, &mine).unwrap();
        assert_eq!(load(&file), mine);
        assert!(!file.with_extension("json.tmp").exists());
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains(r#""search": "ext:sfv;par;par2""#), "{text}");

        // None at all is a list too.
        save(&file, &[]).unwrap();
        assert_eq!(load(&file), []);

        // The standard list is no file.
        save(&file, &standard()).unwrap();
        assert!(!file.exists());
        assert_eq!(load(&file), standard());
        save(&file, &standard()).unwrap();
    }

    #[test]
    fn a_file_that_makes_no_sense_is_put_aside() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("filters.json");
        std::fs::write(&file, "{ not json").unwrap();
        assert_eq!(load(&file), standard());
        assert!(!file.exists());
        assert!(folder.path().join("filters.json.bad").exists());

        // So is one of a later version.
        std::fs::write(&file, r#"{"format":3,"filters":[{"name":"X"}]}"#).unwrap();
        assert_eq!(load(&file), standard());
        assert!(!file.exists());

        // A filter may lack its search, and a list may hold oddities.
        std::fs::write(
            &file,
            r#"{"format":2,"filters":[{"name":" Odd "},{"name":"","search":"x"}]}"#,
        )
        .unwrap();
        assert_eq!(load(&file), [Filter::new("Odd", "")]);
    }
}
