//! Putting a downloaded version in place.
//!
//! How that is done depends on how the program came to be where it is:
//!
//! * **The Windows setup program.** The new setup program is run without
//!   its windows (`/S /UPDATE`). It waits for this program to end, replaces
//!   the files and starts the program again.
//! * **`install.sh` from the Linux archive, under a prefix that can be
//!   written** (such as `~/.local`). The new archive is unpacked, the
//!   program in it is asked for its version, and its `install.sh` is run
//!   for the same prefix by a small script that then waits for this
//!   program to end and starts the new one.
//! * **An application bundle on a Mac, in a folder that can be written**
//!   (such as Applications). The new archive is unpacked, the program in
//!   the bundle in it is asked for its version, and a small script waits
//!   for this program to end, puts the new bundle in the place of the old
//!   one and opens it.
//! * **An AppImage on Linux, in a folder that can be written.** The new
//!   image is put next to the old one and asked for its version, and a
//!   small script gives it the name of the old one, waits for this program
//!   to end and starts the image again.
//! * **Anything else** — a package of the distribution, an unpacked
//!   archive, a build from the source — is not touched: whoever put the
//!   program there knows how to replace it. The new version is announced,
//!   with a link to the downloads.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::feed::{Kind, Version};
use crate::appimage::Image;

/// How this copy of the program came to be where it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Installation {
    /// Installed by the Windows setup program.
    #[cfg_attr(not(windows), allow(dead_code))]
    WindowsSetup,
    /// Installed by `install.sh` under this prefix, which can be written.
    #[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
    LinuxPrefix(PathBuf),
    /// This application bundle on a Mac, which can be replaced.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    MacBundle(PathBuf),
    /// This AppImage on Linux, which can be replaced.
    #[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
    AppImage(Image),
    /// This AnyLinux AppImage on Linux, which can be replaced.
    #[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
    AnyLinuxAppImage(Image),
    /// Something this program does not replace by itself.
    Other,
}

impl Installation {
    /// Look at where the running program is.
    pub fn detect() -> Installation {
        let Ok(exe) = std::env::current_exe() else {
            return Installation::Other;
        };
        #[cfg(windows)]
        if is_windows_setup(&exe, registered_folder().as_deref()) {
            return Installation::WindowsSetup;
        }
        // Before the question about a prefix, and instead of it: in an
        // image the program lies as it does under a prefix, in a folder
        // that is gone when the program ends.
        #[cfg(all(unix, not(target_os = "macos")))]
        if let Some(image) = crate::appimage::image() {
            return if image_can_be_replaced(&image.path) {
                if crate::appimage::is_anylinux() {
                    Installation::AnyLinuxAppImage(image.clone())
                } else {
                    Installation::AppImage(image.clone())
                }
            } else {
                Installation::Other
            };
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        if let Some(prefix) = linux_prefix(&exe) {
            return Installation::LinuxPrefix(prefix);
        }
        #[cfg(target_os = "macos")]
        if let Some(bundle) = mac_bundle(&exe) {
            return Installation::MacBundle(bundle);
        }
        let _ = exe;
        Installation::Other
    }

    /// The kind of download that replaces this installation.
    pub fn kind(&self) -> Option<Kind> {
        match self {
            Installation::WindowsSetup => Some(Kind::Installer),
            Installation::LinuxPrefix(_) | Installation::MacBundle(_) => Some(Kind::Archive),
            Installation::AppImage(_) => Some(Kind::AppImage),
            Installation::AnyLinuxAppImage(_) => Some(Kind::AnyLinuxAppImage),
            Installation::Other => None,
        }
    }
}

/// The system this program was built for, as releases name it.
pub fn platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// The name under which a download is kept. Made from the version alone:
/// nothing of the address it came from gets to name a file.
pub fn file_name(version: Version, kind: Kind) -> String {
    match kind {
        Kind::Installer => format!("anything-{version}-setup.exe"),
        Kind::Archive => format!("anything-{version}.tar.gz"),
        Kind::AppImage => format!("anything-{version}.AppImage"),
        Kind::AnyLinuxAppImage => format!("anything-{version}-anylinux.AppImage"),
    }
}

/// Was the program at `exe` installed by the setup program, which keeps
/// the folder it installed to in the registry?
#[cfg_attr(not(windows), allow(dead_code))]
pub fn is_windows_setup(exe: &Path, registered: Option<&Path>) -> bool {
    let (Some(folder), Some(registered)) = (exe.parent(), registered) else {
        return false;
    };
    let same = match (folder.canonicalize(), registered.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    same && exe
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("anything.exe"))
        && folder.join("uninstall.exe").is_file()
}

#[cfg(windows)]
fn registered_folder() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};

    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain(Some(0)).collect() };
    let (key, value) = (wide("Software\\Anything"), wide("InstallDir"));
    let mut buffer = [0u16; 1024];
    let mut size = std::mem::size_of_val(&buffer) as u32;
    // SAFETY: the names are NUL-terminated and the buffer is as large as
    // `size` says.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != 0 {
        return None;
    }
    // The size counts bytes and includes the NUL at the end.
    let length = (size as usize / 2).saturating_sub(1).min(buffer.len());
    let folder = std::ffi::OsString::from_wide(&buffer[..length]);
    (!folder.is_empty()).then(|| PathBuf::from(folder))
}

/// The prefix under which `install.sh` put the program at `exe`, if it
/// did and if the prefix can be written by this user.
#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
pub fn linux_prefix(exe: &Path) -> Option<PathBuf> {
    let bin = exe.parent()?;
    let prefix = bin.parent()?;
    let layout = exe.file_name()? == "anything"
        && bin.file_name()? == "bin"
        && bin.join("anything-cli").is_file()
        && prefix.join("share/applications/anything.desktop").is_file();
    // What a package of the distribution installed is the package
    // manager's to replace, even for somebody who may write there.
    let packaged = prefix == Path::new("/usr");
    (layout && !packaged && can_write(bin) && can_write(exe)).then(|| prefix.to_path_buf())
}

/// Can this user put another file in the place of the image at `image`?
#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
pub fn image_can_be_replaced(image: &Path) -> bool {
    image
        .parent()
        .is_some_and(|folder| can_write(folder) && can_write(image))
}

/// The name of the application bundle in the archive of a release.
pub const BUNDLE: &str = "Anything.app";

/// The application bundle that the program at `exe` is in, if it is in one
/// and this user can replace it.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn mac_bundle(exe: &Path) -> Option<PathBuf> {
    let programs = exe.parent()?;
    let contents = programs.parent()?;
    let bundle = contents.parent()?;
    let folder = bundle.parent()?;
    let layout = exe.file_name()? == "anything"
        && programs.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && bundle.extension()? == "app"
        && programs.join("anything-cli").is_file()
        && contents.join("Info.plist").is_file();
    // A downloaded program that was started without having been moved
    // runs from a copy that the system keeps somewhere else, and that is
    // gone afterwards.
    let translocated = bundle
        .components()
        .any(|part| part.as_os_str() == "AppTranslocation");
    (layout && !translocated && can_write(folder) && can_write(bundle))
        .then(|| bundle.to_path_buf())
}

#[cfg(unix)]
fn can_write(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: the path is NUL-terminated.
    unsafe { libc::access(path.as_ptr(), libc::W_OK) == 0 }
}

#[cfg(not(unix))]
fn can_write(_path: &Path) -> bool {
    false
}

/// `argument` as one argument of a Windows command line, for the setup
/// program to start the new version with.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn windows_argument(argument: &str) -> String {
    let plain = !argument.is_empty()
        && argument
            .chars()
            .all(|c| c.is_alphanumeric() || "-_./:\\=+@,".contains(c));
    if plain {
        return argument.to_string();
    }
    let mut quoted = String::from("\"");
    let mut backslashes = 0;
    for c in argument.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                // Backslashes before a quote count double, and the quote
                // itself needs one.
                quoted.push_str(&"\\".repeat(backslashes + 1));
                backslashes = 0;
            }
            _ => backslashes = 0,
        }
        quoted.push(c);
    }
    // So do backslashes before the closing quote.
    quoted.push_str(&"\\".repeat(backslashes));
    quoted.push('"');
    quoted
}

/// The environment variable in which the setup program finds the
/// arguments to start the new version with.
#[cfg_attr(not(windows), allow(dead_code))]
pub const RESTART_ARGUMENTS: &str = "ANYTHING_UPDATE_RESTART";

/// Run the setup program of the new version. It does its work once this
/// program has ended.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn run_setup(setup: &Path, restart_args: &[String]) -> Result<(), String> {
    let arguments: Vec<String> = restart_args
        .iter()
        .map(|argument| windows_argument(argument))
        .collect();
    Command::new(setup)
        .args(["/S", "/UPDATE"])
        .env(RESTART_ARGUMENTS, arguments.join(" "))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
        .map_err(|e| format!("the setup program could not be started ({e})"))
}

/// Unpack the archive of a release into an empty folder, without the one
/// folder that everything in it is in.
pub fn unpack(archive: &Path, into: &Path) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(into);
    std::fs::create_dir_all(into)
        .map_err(|e| format!("{} could not be made ({e})", into.display()))?;
    let output = Command::new("tar")
        .arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(into)
        .args(["--strip-components=1", "--no-same-owner"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("tar could not be run ({e})"))?;
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "the download could not be unpacked ({})",
            said.lines().next().unwrap_or("tar failed")
        ));
    }
    Ok(())
}

/// Is what was unpacked the program in this version, and does it run on
/// this computer? Asked before anything of the old version is replaced.
pub fn check_unpacked(folder: &Path, version: Version) -> Result<(), String> {
    for name in ["anything", "anything-cli", "install.sh"] {
        if !folder.join(name).is_file() {
            return Err(format!("the download has no {name}"));
        }
    }
    says_version(&folder.join("anything"), version, &[])
}

/// The same question for the archive of an application bundle.
#[cfg_attr(not(unix), allow(dead_code))]
pub fn check_unpacked_bundle(folder: &Path, version: Version) -> Result<(), String> {
    let contents = folder.join(BUNDLE).join("Contents");
    for name in ["Info.plist", "MacOS/anything", "MacOS/anything-cli"] {
        if !contents.join(name).is_file() {
            return Err(format!("the download has no {BUNDLE}/Contents/{name}"));
        }
    }
    says_version(&contents.join("MacOS/anything"), version, &[])
}

/// Where the new image waits, next to the one at `image` that it is to
/// replace: in the same folder, so that taking its place is one step that
/// happens entirely or not at all, and under a name that file managers do
/// not show.
#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
pub fn staged_image(image: &Path) -> Option<PathBuf> {
    let mut name = std::ffi::OsString::from(".");
    name.push(image.file_name()?);
    name.push(".new");
    Some(image.with_file_name(name))
}

/// Put the downloaded image `file` next to the one it is to replace, to be
/// run by whoever may run that one, and ask it the question that
/// [`check_unpacked`] asks. Returns where it waits; nothing is left there
/// when the answer is no.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn stage_image(file: &Path, image: &Image, version: Version) -> Result<PathBuf, String> {
    if !is_appimage(file) {
        return Err("the download is not an AppImage".to_string());
    }
    stage_program(file, image, version)
}

/// What [`stage_image`] does, whatever kind of program `file` is.
#[cfg(all(unix, not(target_os = "macos")))]
fn stage_program(file: &Path, image: &Image, version: Version) -> Result<PathBuf, String> {
    use std::os::unix::fs::PermissionsExt;

    let staged = staged_image(&image.path).ok_or("the image has no name")?;
    let stage = || -> std::io::Result<()> {
        // Not through a link that somebody left under that name.
        let _ = std::fs::remove_file(&staged);
        std::fs::copy(file, &staged)?;
        let mode = std::fs::metadata(&image.path)?.permissions().mode();
        std::fs::set_permissions(
            &staged,
            std::fs::Permissions::from_mode(mode & 0o777 | 0o500),
        )
    };
    let checked = stage()
        .map_err(|e| {
            format!(
                "the new version could not be put next to {} ({e})",
                image.path.display()
            )
        })
        .and_then(|()| says_version(&staged, version, &image_environment(image)));
    match checked {
        Ok(()) => Ok(staged),
        Err(why) => {
            let _ = std::fs::remove_file(&staged);
            Err(why)
        }
    }
}

/// What an image is started with here, besides what this program was
/// started with: unpacked, where this one had to be.
#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
fn image_environment(image: &Image) -> Vec<(&'static str, &'static str)> {
    if image.unpacked {
        vec![(crate::appimage::UNPACK, "1")]
    } else {
        Vec::new()
    }
}

/// Does a file begin the way AppImages of the kind that is released do: a
/// program for Linux with the mark of the format in it?
#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
pub fn is_appimage(file: &Path) -> bool {
    use std::io::Read;
    let mut start = [0u8; 11];
    std::fs::File::open(file)
        .and_then(|mut file| file.read_exact(&mut start))
        .is_ok()
        && start.starts_with(b"\x7fELF")
        && start.ends_with(b"AI\x02")
}

fn says_version(
    program: &Path,
    version: Version,
    environment: &[(&str, &str)],
) -> Result<(), String> {
    let output = Command::new(program)
        .arg("--version")
        .envs(environment.iter().copied())
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("the new version does not start ({e})"))?;
    let said = String::from_utf8_lossy(&output.stdout);
    let said = said.trim();
    if !output.status.success() || said != format!("anything {version}") {
        return Err(format!(
            "the new version does not say that it is version {version}"
        ));
    }
    Ok(())
}

/// Runs `install.sh` of the new version, waits for the old program to
/// end, and starts the new one. Its arguments: the folder of the new
/// version, the prefix, the process to wait for, where to write what
/// `install.sh` says; and after those, the arguments for the new program.
///
/// The new program is started whether or not `install.sh` succeeded:
/// better the old version again than none.
#[cfg_attr(not(unix), allow(dead_code))]
const REPLACE_SCRIPT: &str = r#"
new=$1; prefix=$2; old=$3; log=$4
shift 4
sh "$new/install.sh" "--prefix=$prefix" >"$log" 2>&1
running() {
    kill -0 "$old" 2>/dev/null || return 1
    # Ended, though whoever started it has not taken note of that yet?
    case $(sed -n 's/^State:[[:space:]]*\(.\).*/\1/p' "/proc/$old/status" 2>/dev/null) in
        Z) return 1 ;;
    esac
    return 0
}
n=0
while running && [ "$n" -lt 150 ]; do
    sleep 0.2 2>/dev/null || sleep 1
    n=$((n + 1))
done
exec "$prefix/bin/anything" "$@"
"#;

/// Waits for the old program to end, puts the application bundle of the
/// new version in the place of the old one, and opens it. Its arguments:
/// the folder the new version was unpacked into, the bundle to replace,
/// the process to wait for, where to write what happened; and after
/// those, the arguments for the new program.
///
/// If the new bundle cannot be put there, the old one is put back and
/// opened: better the old version again than none.
#[cfg_attr(not(unix), allow(dead_code))]
const BUNDLE_SCRIPT: &str = r#"
new=$1; app=$2; old=$3; log=$4
shift 4
running() {
    kill -0 "$old" 2>/dev/null || return 1
    # Ended, though whoever started it has not taken note of that yet?
    case $(ps -o stat= -p "$old" 2>/dev/null) in
        Z*) return 1 ;;
    esac
    return 0
}
n=0
while running && [ "$n" -lt 150 ]; do
    sleep 0.2 2>/dev/null || sleep 1
    n=$((n + 1))
done
{
    aside="$app.replaced"
    rm -rf "$aside" &&
    mv "$app" "$aside" &&
    if mv "$new/Anything.app" "$app"; then
        rm -rf "$aside"
        echo "Anything is replaced in $app"
    else
        rm -rf "$app"
        mv "$aside" "$app"
    fi
} >"$log" 2>&1
# Opened the way the Finder opens it, where there is a Finder.
if [ "$(uname)" = Darwin ] && /usr/bin/open "$app" --args "$@" 2>>"$log"; then
    exit 0
fi
exec "$app/Contents/MacOS/anything" "$@"
"#;

/// Gives the new image the name of the old one, waits for the old program
/// to end, and starts the image. Its arguments: the new image, the image to
/// replace, the process to wait for, where to write what happened; and
/// after those, the arguments for the new program.
///
/// The new image is in the folder of the old one, so it takes its place in
/// one step. The old program runs on from what it was started from, which
/// the system keeps until the program ends. If the step cannot be taken,
/// the old image is still there and is what is started.
#[cfg_attr(not(unix), allow(dead_code))]
const IMAGE_SCRIPT: &str = r#"
new=$1; image=$2; old=$3; log=$4
shift 4
{
    if mv -f "$new" "$image"; then
        echo "Anything is replaced in $image"
    else
        rm -f "$new"
    fi
} >"$log" 2>&1
running() {
    kill -0 "$old" 2>/dev/null || return 1
    # Ended, though whoever started it has not taken note of that yet?
    case $(sed -n 's/^State:[[:space:]]*\(.\).*/\1/p' "/proc/$old/status" 2>/dev/null) in
        Z) return 1 ;;
    esac
    return 0
}
n=0
while running && [ "$n" -lt 150 ]; do
    sleep 0.2 2>/dev/null || sleep 1
    n=$((n + 1))
done
exec "$image" "$@"
"#;

/// Start replacing the program under `prefix` with the unpacked version in
/// `folder`. The replacing goes on after this program has ended; it must
/// end soon.
pub fn run_replace(
    folder: &Path,
    prefix: &Path,
    log: &Path,
    restart_args: &[String],
) -> Result<(), String> {
    run_script(REPLACE_SCRIPT, folder, prefix, log, restart_args, &[])
}

/// Start replacing `image` with the new image that [`stage_image`] put at
/// `staged`. The old program must end soon, for the new one to start.
#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
pub fn run_replace_image(
    staged: &Path,
    image: &Image,
    log: &Path,
    restart_args: &[String],
) -> Result<(), String> {
    run_script(
        IMAGE_SCRIPT,
        staged,
        &image.path,
        log,
        restart_args,
        &image_environment(image),
    )
    .inspect_err(|_| {
        let _ = std::fs::remove_file(staged);
    })
}

/// Start replacing the application bundle at `bundle` with the one that
/// was unpacked into `folder`. The replacing goes on after this program
/// has ended; it must end soon.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn run_replace_bundle(
    folder: &Path,
    bundle: &Path,
    log: &Path,
    restart_args: &[String],
) -> Result<(), String> {
    run_script(BUNDLE_SCRIPT, folder, bundle, log, restart_args, &[])
}

/// Run one of the scripts above for this process, in a way that lets it
/// go on when this process has ended. `environment` is added to what the
/// script, and the program it starts, find in theirs.
#[cfg(unix)]
fn run_script(
    script: &str,
    folder: &Path,
    place: &Path,
    log: &Path,
    restart_args: &[String],
    environment: &[(&str, &str)],
) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(script)
        .arg("anything-update")
        .arg(folder)
        .arg(place)
        .arg(std::process::id().to_string())
        .arg(log)
        .args(restart_args)
        .envs(environment.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // A session of its own: the script must outlive this program, also
    // when the terminal that started this program closes.
    // SAFETY: setsid is safe to call between fork and exec.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    command
        .spawn()
        .map(drop)
        .map_err(|e| format!("the installation could not be started ({e})"))
}

#[cfg(not(unix))]
fn run_script(
    _script: &str,
    _folder: &Path,
    _place: &Path,
    _log: &Path,
    _restart_args: &[String],
    _environment: &[(&str, &str)],
) -> Result<(), String> {
    Err("not on this system".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_downloads() {
        assert_eq!(
            file_name(Version(1, 2, 3), Kind::Installer),
            "anything-1.2.3-setup.exe"
        );
        assert_eq!(
            file_name(Version(1, 2, 3), Kind::Archive),
            "anything-1.2.3.tar.gz"
        );
        assert_eq!(
            file_name(Version(1, 2, 3), Kind::AppImage),
            "anything-1.2.3.AppImage"
        );
        assert_eq!(
            file_name(Version(1, 2, 3), Kind::AnyLinuxAppImage),
            "anything-1.2.3-anylinux.AppImage"
        );
        // The names that the release gives its downloads.
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        assert_eq!(platform(), "linux-x86_64");
        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        assert_eq!(platform(), "windows-x86_64");
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        assert_eq!(platform(), "macos-aarch64");
        #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
        assert_eq!(platform(), "macos-x86_64");
    }

    #[test]
    fn what_the_setup_program_installed() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("Programs").join("Anything");
        let elsewhere = tmp.path().join("Downloads");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        for dir in [&folder, &elsewhere] {
            std::fs::write(dir.join("anything.exe"), "").unwrap();
        }
        let exe = folder.join("anything.exe");
        // Not without the folder in the registry, nor without an
        // uninstaller next to the program.
        assert!(!is_windows_setup(&exe, None));
        assert!(!is_windows_setup(&exe, Some(&folder)));
        std::fs::write(folder.join("uninstall.exe"), "").unwrap();
        assert!(is_windows_setup(&exe, Some(&folder)));
        // A copy somewhere else is not the installed one.
        assert!(!is_windows_setup(
            &elsewhere.join("anything.exe"),
            Some(&folder)
        ));
        assert!(!is_windows_setup(&exe, Some(&elsewhere)));
        assert!(!is_windows_setup(&exe, Some(&tmp.path().join("gone"))));
        // Nor is another program in the same folder.
        std::fs::write(folder.join("anything-cli.exe"), "").unwrap();
        assert!(!is_windows_setup(
            &folder.join("anything-cli.exe"),
            Some(&folder)
        ));
    }

    #[test]
    fn arguments_for_windows() {
        assert_eq!(windows_argument("--data-dir"), "--data-dir");
        assert_eq!(windows_argument(r"C:\Users\me\index"), r"C:\Users\me\index");
        assert_eq!(
            windows_argument(r"C:\My Files\index"),
            r#""C:\My Files\index""#
        );
        assert_eq!(windows_argument(r"C:\My Files\"), r#""C:\My Files\\""#);
        assert_eq!(windows_argument(r#"say "hello""#), r#""say \"hello\"""#);
        assert_eq!(windows_argument(r#"a\"b"#), r#""a\\\"b""#);
        assert_eq!(windows_argument(""), r#""""#);
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    mod linux {
        use super::super::*;
        use std::os::unix::fs::PermissionsExt;

        fn executable(path: &Path, script: &str) {
            std::fs::write(path, script).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        /// A prefix as `install.sh` leaves it, with a "program" that is a
        /// script saying its version.
        fn installed(prefix: &Path, version: &str) {
            std::fs::create_dir_all(prefix.join("bin")).unwrap();
            std::fs::create_dir_all(prefix.join("share/applications")).unwrap();
            executable(
                &prefix.join("bin/anything"),
                &format!("#!/bin/sh\necho anything {version}\n"),
            );
            executable(&prefix.join("bin/anything-cli"), "#!/bin/sh\n");
            std::fs::write(prefix.join("share/applications/anything.desktop"), "").unwrap();
        }

        #[test]
        fn what_install_sh_installed() {
            let tmp = tempfile::tempdir().unwrap();
            let prefix = tmp.path().join("local");
            installed(&prefix, "1.0.0");
            let exe = prefix.join("bin/anything");
            assert_eq!(linux_prefix(&exe), Some(prefix.clone()));
            // Another program there, or the program somewhere else.
            assert_eq!(linux_prefix(&prefix.join("bin/anything-cli")), None);
            let unpacked = tmp.path().join("anything-1.0.0-linux-x86_64");
            std::fs::create_dir_all(&unpacked).unwrap();
            executable(&unpacked.join("anything"), "#!/bin/sh\n");
            assert_eq!(linux_prefix(&unpacked.join("anything")), None);
            // Without the menu entry it was not install.sh.
            std::fs::remove_file(prefix.join("share/applications/anything.desktop")).unwrap();
            assert_eq!(linux_prefix(&exe), None);
            // What the distribution installed is the distribution's.
            assert_eq!(linux_prefix(Path::new("/usr/bin/anything")), None);
        }

        #[test]
        fn a_prefix_that_cannot_be_written_is_left_alone() {
            let tmp = tempfile::tempdir().unwrap();
            let prefix = tmp.path().join("local");
            installed(&prefix, "1.0.0");
            let bin = prefix.join("bin");
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o555)).unwrap();
            let writable_anyway = can_write(&bin);
            let found = linux_prefix(&bin.join("anything"));
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
            // The administrator may write anywhere; the tests may run as
            // one.
            if !writable_anyway {
                assert_eq!(found, None);
            }
        }

        /// The archive of a release, as `packaging/linux/package.sh` makes
        /// it, with scripts for programs. Its `install.sh` is the real one.
        fn archive(into: &Path, version: &str, says: &str) -> PathBuf {
            let name = format!("anything-{version}-linux-x86_64");
            let stage = into.join("stage").join(&name);
            std::fs::create_dir_all(stage.join("icons")).unwrap();
            executable(
                &stage.join("anything"),
                &format!(
                    "#!/bin/sh\nif [ \"$1\" = --version ]; then echo anything {says}; exit 0; fi\n\
                     echo \"started $*\" >> \"$(dirname \"$0\")/started\"\n"
                ),
            );
            executable(&stage.join("anything-cli"), "#!/bin/sh\n");
            let packaging = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/linux");
            std::fs::copy(packaging.join("install.sh"), stage.join("install.sh")).unwrap();
            std::fs::copy(
                packaging.join("anything.desktop"),
                stage.join("anything.desktop"),
            )
            .unwrap();
            for size in [16, 32, 48, 64, 128, 256, 512] {
                std::fs::write(stage.join(format!("icons/anything-{size}.png")), "").unwrap();
            }
            let file = into.join(format!("{name}.tar.gz"));
            let status = Command::new("tar")
                .arg("-C")
                .arg(into.join("stage"))
                .arg("-czf")
                .arg(&file)
                .arg(&name)
                .status()
                .unwrap();
            assert!(status.success());
            file
        }

        #[test]
        fn an_archive_is_unpacked_and_looked_at() {
            let tmp = tempfile::tempdir().unwrap();
            let file = archive(tmp.path(), "2.0.0", "2.0.0");
            let folder = tmp.path().join("new");
            unpack(&file, &folder).unwrap();
            assert!(folder.join("install.sh").is_file());
            check_unpacked(&folder, Version(2, 0, 0)).unwrap();
            // Another version than was announced.
            let error = check_unpacked(&folder, Version(2, 0, 1)).unwrap_err();
            assert!(error.contains("2.0.1"), "{error}");
            // Something missing.
            std::fs::remove_file(folder.join("anything-cli")).unwrap();
            let error = check_unpacked(&folder, Version(2, 0, 0)).unwrap_err();
            assert!(error.contains("anything-cli"), "{error}");
            // A program that does not run here.
            let file = archive(&tmp.path().join("other"), "2.0.0", "2.0.0");
            unpack(&file, &folder).unwrap();
            std::fs::write(folder.join("anything"), [0x7f, b'E', b'L', b'F', 0, 0]).unwrap();
            assert!(check_unpacked(&folder, Version(2, 0, 0)).is_err());
            // Not an archive at all.
            let junk = tmp.path().join("junk.tar.gz");
            std::fs::write(&junk, "<html>").unwrap();
            let error = unpack(&junk, &folder).unwrap_err();
            assert!(error.contains("could not be unpacked"), "{error}");
        }

        #[test]
        fn the_new_version_takes_the_place_of_the_old_and_is_started() {
            let tmp = tempfile::tempdir().unwrap();
            let prefix = tmp.path().join("local");
            installed(&prefix, "1.0.0");
            let file = archive(tmp.path(), "2.0.0", "2.0.0");
            let folder = tmp.path().join("new");
            unpack(&file, &folder).unwrap();
            check_unpacked(&folder, Version(2, 0, 0)).unwrap();

            // A process that ends after a second stands for the old
            // program. Nobody takes note of its end here, which must not
            // keep the script waiting either.
            let mut old = Command::new("sleep").arg("1").spawn().unwrap();
            let begun = std::time::Instant::now();
            let log = tmp.path().join("install.log");
            let script = REPLACE_SCRIPT;
            let status = Command::new("sh")
                .arg("-c")
                .arg(script)
                .arg("anything-update")
                .arg(&folder)
                .arg(&prefix)
                .arg(old.id().to_string())
                .arg(&log)
                .args(["--data-dir", "some where"])
                // Nothing of the test's home is touched.
                .env("HOME", tmp.path().join("home"))
                .env("XDG_CONFIG_HOME", tmp.path().join("home/.config"))
                .status()
                .unwrap();
            assert!(status.success());
            // The script came back after the old program had ended, and
            // not much later.
            let took = begun.elapsed();
            assert!(took >= std::time::Duration::from_millis(900), "{took:?}");
            assert!(took < std::time::Duration::from_secs(15), "{took:?}");
            assert!(old.try_wait().unwrap().is_some());
            let said = std::fs::read_to_string(&log).unwrap();
            assert!(said.contains("Anything is installed in"), "{said}");
            // The new version is in place, and was started with the
            // arguments of the old one.
            let output = Command::new(prefix.join("bin/anything"))
                .arg("--version")
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&output.stdout).trim(),
                "anything 2.0.0"
            );
            let started = std::fs::read_to_string(prefix.join("bin/started")).unwrap();
            assert_eq!(started, "started --data-dir some where\n");
            let entry = std::fs::read_to_string(prefix.join("share/applications/anything.desktop"))
                .unwrap();
            assert!(entry.contains(&format!("Exec=\"{}/bin/anything\"", prefix.display())));
        }

        #[test]
        fn when_installing_fails_the_old_version_is_started_again() {
            let tmp = tempfile::tempdir().unwrap();
            let prefix = tmp.path().join("local");
            installed(&prefix, "1.0.0");
            // The old "program" notes that it was started.
            executable(
                &prefix.join("bin/anything"),
                "#!/bin/sh\necho \"old started\" >> \"$(dirname \"$0\")/started\"\n",
            );
            let folder = tmp.path().join("new");
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("install.sh"), "echo no space left; exit 1\n").unwrap();
            let log = tmp.path().join("install.log");
            let status = Command::new("sh")
                .arg("-c")
                .arg(REPLACE_SCRIPT)
                .arg("anything-update")
                .arg(&folder)
                .arg(&prefix)
                // No such process: nothing to wait for.
                .arg("999999999")
                .arg(&log)
                .status()
                .unwrap();
            assert!(status.success());
            assert_eq!(std::fs::read_to_string(&log).unwrap(), "no space left\n");
            assert_eq!(
                std::fs::read_to_string(prefix.join("bin/started")).unwrap(),
                "old started\n"
            );
        }

        /// An "image": a script that says its version, and notes how it
        /// was started in the file `started` next to it.
        fn image(file: &Path, says: &str) -> Image {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            executable(
                file,
                &format!(
                    "#!/bin/sh\nif [ \"$1\" = --version ]; then echo anything {says}; exit 0; fi\n\
                     echo \"{says} started $*\" >> \"$(dirname \"$0\")/started\"\n"
                ),
            );
            Image {
                path: file.to_path_buf(),
                unpacked: false,
            }
        }

        fn version_of(image: &Path) -> String {
            match Command::new(image).arg("--version").output() {
                Ok(output) => String::from_utf8_lossy(&output.stdout).trim().to_string(),
                Err(_) => String::new(),
            }
        }

        #[test]
        fn an_image_that_can_be_replaced() {
            let tmp = tempfile::tempdir().unwrap();
            let folder = tmp.path().join("Applications");
            let old = image(&folder.join("Anything.AppImage"), "1.0.0");
            assert!(image_can_be_replaced(&old.path));
            assert_eq!(
                staged_image(&old.path),
                Some(folder.join(".Anything.AppImage.new"))
            );
            // Not in a folder that cannot be written, and not a file that
            // cannot be.
            let closed = |path: &Path, mode: u32| {
                let before = std::fs::metadata(path).unwrap().permissions();
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
                let (writable_anyway, found) = (can_write(path), image_can_be_replaced(&old.path));
                std::fs::set_permissions(path, before).unwrap();
                // The administrator may write anywhere; the tests may run
                // as one.
                writable_anyway || !found
            };
            assert!(closed(&folder, 0o555));
            assert!(closed(&old.path, 0o555));
            assert!(!image_can_be_replaced(Path::new("/")));
        }

        #[test]
        fn what_an_appimage_begins_with() {
            let tmp = tempfile::tempdir().unwrap();
            let file = tmp.path().join("download");
            let write = |bytes: &[u8]| std::fs::write(&file, bytes).unwrap();
            write(b"\x7fELF\x02\x01\x01\x00AI\x02\x00\x00\x00\x00\x00and so on");
            assert!(is_appimage(&file));
            // A program that is no AppImage, an AppImage of the older
            // kind, a page that says "not found", nothing, no file.
            write(b"\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00and so on");
            assert!(!is_appimage(&file));
            write(b"\x7fELF\x02\x01\x01\x00AI\x01\x00\x00\x00\x00\x00and so on");
            assert!(!is_appimage(&file));
            write(b"<html>Not found</html>");
            assert!(!is_appimage(&file));
            write(b"\x7fELF");
            assert!(!is_appimage(&file));
            assert!(!is_appimage(&tmp.path().join("nothing")));
            // And what is not one is put nowhere.
            let old = image(&tmp.path().join("Anything.AppImage"), "1.0.0");
            let error = stage_image(&file, &old, Version(2, 0, 0)).unwrap_err();
            assert!(error.contains("not an AppImage"), "{error}");
            assert!(!staged_image(&old.path).unwrap().exists());
        }

        #[test]
        fn a_new_image_is_put_next_to_the_old_and_looked_at() {
            let tmp = tempfile::tempdir().unwrap();
            let folder = tmp.path().join("Applications");
            let old = image(&folder.join("Anything.AppImage"), "1.0.0");
            // Only its owner may run the old image.
            std::fs::set_permissions(&old.path, std::fs::Permissions::from_mode(0o700)).unwrap();
            // The download is a file like any other: not to be run.
            let new = image(&tmp.path().join("updates/anything-2.0.0.AppImage"), "2.0.0");
            std::fs::set_permissions(&new.path, std::fs::Permissions::from_mode(0o644)).unwrap();
            let staged = stage_program(&new.path, &old, Version(2, 0, 0)).unwrap();
            assert_eq!(staged, folder.join(".Anything.AppImage.new"));
            assert_eq!(version_of(&staged), "anything 2.0.0");
            let mode = std::fs::metadata(&staged).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
            // The old one is as it was.
            assert_eq!(version_of(&old.path), "anything 1.0.0");
            // Another version than was announced: nothing is left there.
            let error = stage_program(&new.path, &old, Version(2, 0, 1)).unwrap_err();
            assert!(error.contains("2.0.1"), "{error}");
            assert!(!staged.exists());
            // A program that does not run here.
            std::fs::write(&new.path, [0x7f, b'E', b'L', b'F', 0, 0]).unwrap();
            assert!(stage_program(&new.path, &old, Version(2, 0, 0)).is_err());
            assert!(!staged.exists());
            // No download.
            let error =
                stage_program(&tmp.path().join("nothing"), &old, Version(2, 0, 0)).unwrap_err();
            assert!(error.contains("could not be put next to"), "{error}");
        }

        #[test]
        fn an_image_is_asked_the_way_this_one_was_started() {
            let tmp = tempfile::tempdir().unwrap();
            let mut old = image(&tmp.path().join("Anything.AppImage"), "1.0.0");
            // An "image" on a computer where nothing can be mounted: it
            // starts only when told to unpack itself.
            let new = tmp.path().join("new");
            executable(
                &new,
                &format!(
                    "#!/bin/sh\n[ \"${}\" = 1 ] || exit 1\necho anything 2.0.0\n",
                    crate::appimage::UNPACK
                ),
            );
            old.unpacked = true;
            let staged = stage_program(&new, &old, Version(2, 0, 0)).unwrap();
            assert!(staged.exists());
        }

        #[test]
        fn the_new_image_takes_the_place_of_the_old_and_is_started() {
            let tmp = tempfile::tempdir().unwrap();
            let folder = tmp.path().join("Applications");
            let old = image(&folder.join("Anything.AppImage"), "1.0.0");
            let new = image(&tmp.path().join("updates/anything-2.0.0.AppImage"), "2.0.0");
            let staged = stage_program(&new.path, &old, Version(2, 0, 0)).unwrap();

            // A process that ends after a second stands for the old
            // program. Nobody takes note of its end here, which must not
            // keep the script waiting either.
            let mut running = Command::new("sleep").arg("1").spawn().unwrap();
            let begun = std::time::Instant::now();
            let log = tmp.path().join("install.log");
            let status = Command::new("sh")
                .arg("-c")
                .arg(IMAGE_SCRIPT)
                .arg("anything-update")
                .arg(&staged)
                .arg(&old.path)
                .arg(running.id().to_string())
                .arg(&log)
                .args(["--data-dir", "some where"])
                .status()
                .unwrap();
            assert!(status.success());
            // The script came back after the old program had ended, and
            // not much later.
            let took = begun.elapsed();
            assert!(took >= std::time::Duration::from_millis(900), "{took:?}");
            assert!(took < std::time::Duration::from_secs(15), "{took:?}");
            assert!(running.try_wait().unwrap().is_some());
            let said = std::fs::read_to_string(&log).unwrap();
            assert!(said.contains("Anything is replaced in"), "{said}");
            // The new version is in the place of the old one, nothing else
            // is in the folder, and it was started with the arguments of
            // the old one.
            assert_eq!(version_of(&old.path), "anything 2.0.0");
            assert!(!staged.exists());
            assert_eq!(
                std::fs::read_to_string(folder.join("started")).unwrap(),
                "2.0.0 started --data-dir some where\n"
            );
        }

        #[test]
        fn when_the_image_cannot_be_replaced_the_old_one_is_started_again() {
            let tmp = tempfile::tempdir().unwrap();
            let folder = tmp.path().join("Applications");
            let old = image(&folder.join("Anything.AppImage"), "1.0.0");
            // Nothing was put there.
            let staged = staged_image(&old.path).unwrap();
            let log = tmp.path().join("install.log");
            let status = Command::new("sh")
                .arg("-c")
                .arg(IMAGE_SCRIPT)
                .arg("anything-update")
                .arg(&staged)
                .arg(&old.path)
                // No such process: nothing to wait for.
                .arg("999999999")
                .arg(&log)
                .status()
                .unwrap();
            assert!(status.success());
            assert_eq!(version_of(&old.path), "anything 1.0.0");
            assert_eq!(
                std::fs::read_to_string(folder.join("started")).unwrap(),
                "1.0.0 started \n"
            );
            let said = std::fs::read_to_string(&log).unwrap();
            assert!(
                !said.is_empty() && !said.contains("Anything is replaced"),
                "{said}"
            );
        }

        #[test]
        fn replacing_an_image_goes_on_after_this_program() {
            // Started the way the program starts it, waiting for a process
            // that is this test: the new image has the name of the old one
            // long before that process ends.
            let tmp = tempfile::tempdir().unwrap();
            let old = image(&tmp.path().join("Applications/Anything.AppImage"), "1.0.0");
            let new = image(&tmp.path().join("updates/anything-2.0.0.AppImage"), "2.0.0");
            let staged = stage_program(&new.path, &old, Version(2, 0, 0)).unwrap();
            let log = tmp.path().join("install.log");
            run_replace_image(&staged, &old, &log, &[]).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while version_of(&old.path) != "anything 2.0.0" {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the new version did not arrive"
                );
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            assert!(!staged.exists());
        }

        #[test]
        fn replacing_goes_on_after_this_program() {
            // The real thing, as far as a test can go: started the way the
            // program starts it, waiting for a process that is this test.
            // It cannot be waited for here; its log shows that it ran.
            let tmp = tempfile::tempdir().unwrap();
            let prefix = tmp.path().join("local");
            installed(&prefix, "1.0.0");
            let file = archive(tmp.path(), "2.0.0", "2.0.0");
            let folder = tmp.path().join("new");
            unpack(&file, &folder).unwrap();
            let log = tmp.path().join("install.log");
            run_replace(&folder, &prefix, &log, &[]).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            loop {
                let output = Command::new(prefix.join("bin/anything"))
                    .arg("--version")
                    .output()
                    .unwrap();
                if String::from_utf8_lossy(&output.stdout).trim() == "anything 2.0.0" {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "the new version did not arrive"
                );
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }

    /// Application bundles are folders and their programs are files: what
    /// is done with them can be tried on any Unix, with scripts for
    /// programs.
    #[cfg(unix)]
    mod bundle {
        use super::super::*;
        use std::os::unix::fs::PermissionsExt;

        fn executable(path: &Path, script: &str) {
            std::fs::write(path, script).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        /// A bundle as `packaging/macos/package.sh` makes it, with a
        /// "program" that says its version, and notes how it was started
        /// in the file `started` next to the bundle.
        fn bundle(folder: &Path, says: &str) -> PathBuf {
            let bundle = folder.join(BUNDLE);
            let programs = bundle.join("Contents/MacOS");
            std::fs::create_dir_all(&programs).unwrap();
            std::fs::create_dir_all(bundle.join("Contents/Resources")).unwrap();
            let packaging = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/macos");
            let plist = std::fs::read_to_string(packaging.join("Info.plist")).unwrap();
            std::fs::write(
                bundle.join("Contents/Info.plist"),
                plist.replace("@VERSION@", says),
            )
            .unwrap();
            executable(
                &programs.join("anything"),
                &format!(
                    "#!/bin/sh\nif [ \"$1\" = --version ]; then echo anything {says}; exit 0; fi\n\
                     echo \"{says} started $*\" >> \"$(dirname \"$0\")/../../../started\"\n"
                ),
            );
            executable(&programs.join("anything-cli"), "#!/bin/sh\n");
            bundle
        }

        /// The archive of a release with such a bundle in it.
        fn archive(into: &Path, version: &str, says: &str) -> PathBuf {
            let name = format!("anything-{version}-macos-universal");
            let stage = into.join("stage").join(&name);
            bundle(&stage, says);
            let file = into.join(format!("{name}.tar.gz"));
            let status = Command::new("tar")
                .arg("-C")
                .arg(into.join("stage"))
                .arg("-czf")
                .arg(&file)
                .arg(&name)
                .status()
                .unwrap();
            assert!(status.success());
            file
        }

        fn wait_for(file: &Path) -> String {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            loop {
                if let Ok(text) = std::fs::read_to_string(file) {
                    if text.ends_with('\n') {
                        return text;
                    }
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "{} was not written",
                    file.display()
                );
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }

        /// What the program in `bundle` says its version is; nothing, if
        /// there is no program there to ask — as for a moment while one
        /// bundle takes the place of another.
        fn version_of(bundle: &Path) -> String {
            match Command::new(bundle.join("Contents/MacOS/anything"))
                .arg("--version")
                .output()
            {
                Ok(output) => String::from_utf8_lossy(&output.stdout).trim().to_string(),
                Err(_) => String::new(),
            }
        }

        #[test]
        fn a_bundle_that_can_be_replaced() {
            let tmp = tempfile::tempdir().unwrap();
            let folder = tmp.path().join("Applications");
            let app = bundle(&folder, "1.0.0");
            let exe = app.join("Contents/MacOS/anything");
            assert_eq!(mac_bundle(&exe), Some(app.clone()));
            // Another program in it, or the program outside of a bundle.
            assert_eq!(mac_bundle(&app.join("Contents/MacOS/anything-cli")), None);
            let loose = tmp.path().join("target/release");
            std::fs::create_dir_all(&loose).unwrap();
            executable(&loose.join("anything"), "#!/bin/sh\n");
            executable(&loose.join("anything-cli"), "#!/bin/sh\n");
            assert_eq!(mac_bundle(&loose.join("anything")), None);
            // A copy that the system runs from a place of its own.
            let elsewhere = tmp.path().join("AppTranslocation/1234/d");
            let moved = bundle(&elsewhere, "1.0.0");
            assert_eq!(mac_bundle(&moved.join("Contents/MacOS/anything")), None);
            // Half a bundle.
            std::fs::remove_file(app.join("Contents/Info.plist")).unwrap();
            assert_eq!(mac_bundle(&exe), None);
        }

        #[test]
        fn a_bundle_that_cannot_be_written_is_left_alone() {
            let tmp = tempfile::tempdir().unwrap();
            let folder = tmp.path().join("Applications");
            let app = bundle(&folder, "1.0.0");
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555)).unwrap();
            let writable_anyway = can_write(&folder);
            let found = mac_bundle(&app.join("Contents/MacOS/anything"));
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
            // The administrator may write anywhere; the tests may run as
            // one.
            if !writable_anyway {
                assert_eq!(found, None);
            }
        }

        #[test]
        fn the_archive_of_a_bundle_is_unpacked_and_looked_at() {
            let tmp = tempfile::tempdir().unwrap();
            let file = archive(tmp.path(), "2.0.0", "2.0.0");
            let folder = tmp.path().join("new");
            unpack(&file, &folder).unwrap();
            assert!(folder.join(BUNDLE).join("Contents/Info.plist").is_file());
            check_unpacked_bundle(&folder, Version(2, 0, 0)).unwrap();
            // Another version than was announced.
            let error = check_unpacked_bundle(&folder, Version(2, 0, 1)).unwrap_err();
            assert!(error.contains("2.0.1"), "{error}");
            // Something missing.
            std::fs::remove_file(folder.join(BUNDLE).join("Contents/MacOS/anything-cli")).unwrap();
            let error = check_unpacked_bundle(&folder, Version(2, 0, 0)).unwrap_err();
            assert!(error.contains("anything-cli"), "{error}");
            // The archive of another system.
            assert!(check_unpacked(&folder, Version(2, 0, 0)).is_err());
        }

        #[test]
        fn the_new_bundle_takes_the_place_of_the_old_and_is_opened() {
            let tmp = tempfile::tempdir().unwrap();
            let folder = tmp.path().join("Applications");
            let app = bundle(&folder, "1.0.0");
            // Something of the old version that the new one does not have.
            std::fs::write(app.join("Contents/Resources/old.txt"), "").unwrap();
            let file = archive(tmp.path(), "2.0.0", "2.0.0");
            let new = tmp.path().join("new");
            unpack(&file, &new).unwrap();
            check_unpacked_bundle(&new, Version(2, 0, 0)).unwrap();

            // A process that ends after a second stands for the old
            // program. Nobody takes note of its end here, which must not
            // keep the script waiting either.
            let mut old = Command::new("sleep").arg("1").spawn().unwrap();
            let begun = std::time::Instant::now();
            let log = tmp.path().join("install.log");
            let status = Command::new("sh")
                .arg("-c")
                .arg(BUNDLE_SCRIPT)
                .arg("anything-update")
                .arg(&new)
                .arg(&app)
                .arg(old.id().to_string())
                .arg(&log)
                .args(["--data-dir", "some where"])
                .status()
                .unwrap();
            assert!(status.success());
            // The script came back after the old program had ended, and
            // not much later.
            let took = begun.elapsed();
            assert!(took >= std::time::Duration::from_millis(900), "{took:?}");
            assert!(took < std::time::Duration::from_secs(25), "{took:?}");
            assert!(old.try_wait().unwrap().is_some());
            let said = std::fs::read_to_string(&log).unwrap();
            assert!(said.contains("Anything is replaced in"), "{said}");
            // The new version is in place, nothing of the old one is left,
            // and it was started with the arguments of the old one.
            assert_eq!(version_of(&app), "anything 2.0.0");
            assert!(!app.join("Contents/Resources/old.txt").exists());
            assert!(!folder.join("Anything.app.replaced").exists());
            assert!(!new.join(BUNDLE).exists());
            assert_eq!(
                wait_for(&folder.join("started")),
                "2.0.0 started --data-dir some where\n"
            );
        }

        #[test]
        fn when_replacing_fails_the_old_bundle_is_opened_again() {
            let tmp = tempfile::tempdir().unwrap();
            let folder = tmp.path().join("Applications");
            let app = bundle(&folder, "1.0.0");
            // Nothing was unpacked.
            let new = tmp.path().join("new");
            std::fs::create_dir_all(&new).unwrap();
            let log = tmp.path().join("install.log");
            let status = Command::new("sh")
                .arg("-c")
                .arg(BUNDLE_SCRIPT)
                .arg("anything-update")
                .arg(&new)
                .arg(&app)
                // No such process: nothing to wait for.
                .arg("999999999")
                .arg(&log)
                .status()
                .unwrap();
            assert!(status.success());
            assert_eq!(version_of(&app), "anything 1.0.0");
            assert!(!folder.join("Anything.app.replaced").exists());
            assert_eq!(wait_for(&folder.join("started")), "1.0.0 started \n");
            let said = std::fs::read_to_string(&log).unwrap();
            assert!(!said.contains("Anything is replaced"), "{said}");
        }

        #[test]
        fn replacing_a_bundle_goes_on_after_this_program() {
            // Started the way the program starts it, waiting for a process
            // that is this test: the script gives up waiting only after
            // half a minute, so the test stands in for the end of the
            // program by looking at a script that waits for nothing.
            let tmp = tempfile::tempdir().unwrap();
            let folder = tmp.path().join("Applications");
            let app = bundle(&folder, "1.0.0");
            let file = archive(tmp.path(), "2.0.0", "2.0.0");
            let new = tmp.path().join("new");
            unpack(&file, &new).unwrap();
            let log = tmp.path().join("install.log");
            run_replace_bundle(&new, &app, &log, &["--background".to_string()]).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while version_of(&app) != "anything 2.0.0" {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the new version did not arrive"
                );
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            assert_eq!(
                wait_for(&folder.join("started")),
                "2.0.0 started --background\n"
            );
        }
    }
}
