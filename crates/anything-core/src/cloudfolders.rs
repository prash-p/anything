//! Where cloud storage keeps its folders on this computer, so that they
//! can be offered to be indexed.
//!
//! This matters most on a Mac, where the folders of OneDrive, Google
//! Drive, Dropbox and the others are in `~/Library/CloudStorage`, and
//! iCloud Drive in `~/Library/Mobile Documents`: inside a folder that is
//! hidden, so that indexing the home folder does not reach them. On
//! Windows they are in the home folder as a rule (and Google Drive is a
//! drive of its own); on Linux they are wherever somebody mounted them.
//!
//! Nothing here asks a provider anything: folders are looked for where
//! the providers are known to put them.

use std::path::{Path, PathBuf};

/// A folder of cloud storage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloudFolder {
    /// For people: "OneDrive", "Google Drive (me@example.com)".
    pub name: String,
    pub path: PathBuf,
}

/// The folders of cloud storage that are on this computer now.
pub fn folders() -> Vec<CloudFolder> {
    let mut found = Vec::new();
    let home = directories::UserDirs::new().map(|dirs| dirs.home_dir().to_path_buf());
    #[cfg(target_os = "macos")]
    if let Some(home) = &home {
        found.extend(on_a_mac(home));
    }
    #[cfg(windows)]
    {
        let variable = |name: &str| std::env::var_os(name).map(PathBuf::from);
        found.extend(on_windows(home.as_deref(), &variable, &fixed_drives()));
    }
    #[cfg(target_os = "linux")]
    {
        let mounts = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
        found.extend(on_linux(home.as_deref(), &mounts));
    }
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    let _ = home;
    distinct(found)
}

/// Each folder once, by the first name it was found under.
fn distinct(found: Vec<CloudFolder>) -> Vec<CloudFolder> {
    let mut out: Vec<CloudFolder> = Vec::new();
    for folder in found {
        if !out.iter().any(|known| known.path == folder.path) {
            out.push(folder);
        }
    }
    out
}

fn folder(name: impl Into<String>, path: PathBuf) -> Option<CloudFolder> {
    path.is_dir().then(|| CloudFolder {
        name: name.into(),
        path,
    })
}

/// The name of a provider as its folder spells it, for people.
#[cfg(any(target_os = "macos", test))]
fn provider_name(spelt: &str) -> String {
    match spelt {
        "GoogleDrive" => "Google Drive".into(),
        "ProtonDrive" => "Proton Drive".into(),
        "SynologyDrive" => "Synology Drive".into(),
        "iCloudDrive" => "iCloud Drive".into(),
        other => other.into(),
    }
}

/// `~/Library/CloudStorage` holds a folder for every account of every
/// provider that goes through the system ("OneDrive-Personal",
/// "GoogleDrive-me@example.com", "Dropbox"); iCloud Drive has a place of
/// its own.
#[cfg(any(target_os = "macos", test))]
fn on_a_mac(home: &Path) -> Vec<CloudFolder> {
    let mut found = Vec::new();
    found.extend(folder(
        "iCloud Drive",
        home.join("Library/Mobile Documents/com~apple~CloudDocs"),
    ));
    let mut accounts: Vec<(String, PathBuf)> = std::fs::read_dir(home.join("Library/CloudStorage"))
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|entry| {
                    let name = entry.file_name().to_str()?.to_string();
                    (!name.starts_with('.')).then(|| (name, entry.path()))
                })
                .collect()
        })
        .unwrap_or_default();
    accounts.sort();
    for (spelt, path) in accounts {
        let name = match spelt.split_once('-') {
            Some((provider, account)) => format!("{} ({account})", provider_name(provider)),
            None => provider_name(&spelt),
        };
        found.extend(folder(name, path));
    }
    found
}

/// OneDrive says where it is in the environment; the others are in the
/// home folder under their names, and Google Drive is, unless it was told
/// to mirror, a drive of its own with "My Drive" in it.
#[cfg(any(windows, test))]
fn on_windows(
    home: Option<&Path>,
    variable: &dyn Fn(&str) -> Option<PathBuf>,
    drives: &[PathBuf],
) -> Vec<CloudFolder> {
    let mut found = Vec::new();
    for name in ["OneDriveConsumer", "OneDriveCommercial", "OneDrive"] {
        if let Some(path) = variable(name) {
            // "OneDrive", or "OneDrive - Contoso" for the one of an
            // organisation.
            let label = path
                .file_name()
                .and_then(|name| name.to_str())
                .filter(|name| name.starts_with("OneDrive"))
                .unwrap_or("OneDrive")
                .to_string();
            found.extend(folder(label, path));
        }
    }
    for drive in drives {
        if drive.join("My Drive").is_dir() {
            found.extend(folder("Google Drive", drive.clone()));
        }
    }
    if let Some(home) = home {
        for (name, place) in [
            ("Google Drive", "My Drive"),
            ("Google Drive", "Google Drive"),
            ("Dropbox", "Dropbox"),
            ("iCloud Drive", "iCloudDrive"),
            ("Box", "Box"),
            ("pCloud Drive", "pCloudDrive"),
        ] {
            found.extend(folder(name, home.join(place)));
        }
    }
    found
}

/// The drives that are disks of this computer, as far as Windows is
/// concerned: Google Drive shows itself as one.
#[cfg(windows)]
fn fixed_drives() -> Vec<PathBuf> {
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    const DRIVE_FIXED: u32 = 3;
    // SAFETY: no arguments.
    let present = unsafe { GetLogicalDrives() };
    let mut drives = Vec::new();
    // Not the one Windows is on, nor A: and B:.
    for letter in b'D'..=b'Z' {
        if present & (1 << (letter - b'A')) == 0 {
            continue;
        }
        let root = [letter as u16, b':' as u16, b'\\' as u16, 0];
        // SAFETY: a NUL-terminated string.
        if unsafe { GetDriveTypeW(root.as_ptr()) } == DRIVE_FIXED {
            drives.push(PathBuf::from(format!("{}:\\", letter as char)));
        }
    }
    drives
}

/// Cloud drives that are mounted, and the folders of the clients that
/// keep everything on the disk.
#[cfg(any(target_os = "linux", test))]
fn on_linux(home: Option<&Path>, mountinfo: &str) -> Vec<CloudFolder> {
    let mut found = Vec::new();
    for (kind, point) in cloud_mounts(mountinfo) {
        // What the desktop mounts for itself is a folder of folders that
        // come and go.
        if kind == "fuse.gvfsd-fuse" || kind == "fuse.kio-fuse" {
            continue;
        }
        let program = kind.strip_prefix("fuse.").unwrap_or(&kind);
        let name = match point.file_name().and_then(|name| name.to_str()) {
            Some(name) => format!("{name} ({program})"),
            None => program.to_string(),
        };
        found.extend(folder(name, point));
    }
    if let Some(home) = home {
        for name in ["Dropbox", "OneDrive"] {
            found.extend(folder(name, home.join(name)));
        }
    }
    found
}

/// File systems that show a cloud drive, by the type the list of mounts
/// gives them. Network drives of the ordinary kind (NFS, SMB, SSHFS) are
/// not among them: they are read like local ones, as they always were.
#[cfg(any(target_os = "linux", test))]
pub(crate) const CLOUD_TYPES: &[&str] = &[
    "fuse.rclone",
    "fuse.onedriver",
    "fuse.google-drive-ocamlfuse",
    "fuse.gdfuse",
    "fuse.gcsfuse",
    "fuse.s3fs",
    "fuse.goofys",
    "fuse.mount-s3",
    "fuse.blobfuse",
    "fuse.blobfuse2",
    "fuse.dbxfs",
    "fuse.pcloud.fs",
    "fuse.kio-fuse",
    "fuse.gvfsd-fuse",
];

/// One line of the list of mounts (`/proc/self/mountinfo`), if it is the
/// line of a cloud drive: its device as "major:minor", its type, and
/// where it is mounted.
///
/// "36 35 0:52 / /mnt/My\040Drive rw,nosuid - fuse.rclone remote: rw"
#[cfg(any(target_os = "linux", test))]
pub(crate) fn cloud_mount(line: &str) -> Option<(&str, &str, PathBuf)> {
    let (before, after) = line.split_once(" - ")?;
    let kind = after.split(' ').next()?;
    let known = CLOUD_TYPES
        .iter()
        .find(|known| kind.eq_ignore_ascii_case(known))?;
    let mut fields = before.split(' ');
    let device = fields.nth(2)?;
    let point = fields.nth(1)?;
    Some((device, known, PathBuf::from(unescaped(point))))
}

/// The types and mount points of the cloud drives in a list of mounts.
#[cfg(any(target_os = "linux", test))]
fn cloud_mounts(mountinfo: &str) -> Vec<(String, PathBuf)> {
    mountinfo
        .lines()
        .filter_map(cloud_mount)
        .map(|(_, kind, point)| (kind.to_string(), point))
        .collect()
}

/// The list of mounts writes a space as `\040`, and a few more characters
/// likewise.
#[cfg(any(target_os = "linux", test))]
fn unescaped(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let octal = bytes.get(at + 1..at + 4).filter(|digits| {
            bytes[at] == b'\\' && digits.iter().all(|digit| (b'0'..=b'7').contains(digit))
        });
        match octal {
            Some(digits) => {
                let value = digits
                    .iter()
                    .fold(0u32, |value, digit| value * 8 + u32::from(digit - b'0'));
                out.push(value as u8);
                at += 4;
            }
            None => {
                out.push(bytes[at]);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(found: &[CloudFolder]) -> Vec<&str> {
        found.iter().map(|folder| folder.name.as_str()).collect()
    }

    #[test]
    fn the_folders_of_a_mac() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        assert!(on_a_mac(home).is_empty());

        let storage = home.join("Library/CloudStorage");
        for name in [
            "OneDrive-Personal",
            "GoogleDrive-me@example.com",
            "Dropbox",
            "Box-Box",
            ".hidden",
        ] {
            std::fs::create_dir_all(storage.join(name)).unwrap();
        }
        // Not a folder: not offered.
        std::fs::write(storage.join("ProtonDrive-note"), "").unwrap();
        std::fs::create_dir_all(home.join("Library/Mobile Documents/com~apple~CloudDocs")).unwrap();
        let found = on_a_mac(home);
        assert_eq!(
            names(&found),
            [
                "iCloud Drive",
                "Box (Box)",
                "Dropbox",
                "Google Drive (me@example.com)",
                "OneDrive (Personal)",
            ]
        );
        assert_eq!(found[3].path, storage.join("GoogleDrive-me@example.com"));
    }

    #[test]
    fn the_folders_of_windows() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("me");
        let personal = home.join("OneDrive");
        let work = home.join("OneDrive - Contoso");
        let drive = tmp.path().join("g");
        let other = tmp.path().join("d");
        for dir in [&personal, &work, &drive.join("My Drive"), &other] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::create_dir_all(home.join("Dropbox")).unwrap();
        let variable = |name: &str| match name {
            "OneDrive" | "OneDriveConsumer" => Some(personal.clone()),
            "OneDriveCommercial" => Some(work.clone()),
            _ => None,
        };
        let found = distinct(on_windows(
            Some(&home),
            &variable,
            &[other.clone(), drive.clone()],
        ));
        assert_eq!(
            names(&found),
            ["OneDrive", "OneDrive - Contoso", "Google Drive", "Dropbox"]
        );
        assert_eq!(found[2].path, drive);

        // A variable that names a folder which is not there.
        let gone = |_: &str| Some(tmp.path().join("nowhere"));
        assert!(on_windows(None, &gone, &[]).is_empty());
    }

    #[test]
    fn the_mounts_of_linux() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("me");
        let drive = home.join("My Drive");
        std::fs::create_dir_all(&drive).unwrap();
        std::fs::create_dir_all(home.join("Dropbox")).unwrap();
        let spelt = drive.to_str().unwrap().replace(' ', "\\040");
        let mounts = format!(
            "28 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw\n\
             512 28 0:52 / {spelt} rw,nosuid,nodev shared:290 - fuse.rclone gdrive: rw\n\
             513 28 0:53 / /nowhere/at/all rw shared:291 - fuse.onedriver onedriver rw\n\
             514 28 0:54 / {home} rw shared:292 - fuse.sshfs me@server: rw\n\
             515 28 0:55 / {home} rw shared:293 - fuse.gvfsd-fuse gvfsd-fuse rw\n",
            home = home.display()
        );
        let found = on_linux(Some(&home), &mounts);
        assert_eq!(names(&found), ["My Drive (rclone)", "Dropbox"]);
        assert_eq!(found[0].path, drive);
        assert!(on_linux(None, "").is_empty());
    }

    #[test]
    fn lines_of_the_list_of_mounts() {
        let (device, kind, point) = cloud_mount(
            "512 28 0:52 / /home/me/My\\040Drive rw,nosuid shared:290 - fuse.rclone gdrive: rw",
        )
        .unwrap();
        assert_eq!((device, kind), ("0:52", "fuse.rclone"));
        assert_eq!(point, PathBuf::from("/home/me/My Drive"));
        assert!(cloud_mount("28 1 259:2 / / rw shared:1 - ext4 /dev/sda1 rw").is_none());
        assert!(cloud_mount("a line that is not one").is_none());
        assert_eq!(unescaped("a\\134b\\011c\\04"), "a\\b\tc\\04");
        assert_eq!(unescaped("Köln\\040Süd"), "Köln Süd");
    }

    #[test]
    fn what_is_on_this_computer_can_be_asked() {
        // Whatever it is: every folder that is offered is one.
        for found in folders() {
            assert!(found.path.is_dir(), "{found:?}");
            assert!(!found.name.is_empty());
        }
    }
}
