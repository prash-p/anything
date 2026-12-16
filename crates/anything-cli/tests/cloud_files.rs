//! Files that cloud storage keeps online, on Windows, for real: this test
//! is a cloud provider. It registers a folder with the system's cloud
//! files filter (the one OneDrive, Dropbox and iCloud Drive go through),
//! fills it with placeholders, and hands out their contents when somebody
//! reads them. The program under test is the real one, in a process of
//! its own, which is to this provider what it is to OneDrive: a program
//! like any other.
//!
//! What has to hold: listing the folder fetches nothing; with reading
//! turned on, every file is fetched once, found by its contents, and a
//! placeholder again afterwards.
//!
//! The cloud files filter is part of Windows 10 and later, and wants a
//! folder on an NTFS drive. Where the folder cannot be registered the
//! test says so and passes, unless `ANYTHING_REQUIRE_CLOUD_FILES` is set,
//! as it is where the tests are known to run on such a system.
#![cfg(windows)]

use std::collections::HashMap;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows_sys::core::GUID;
use windows_sys::Win32::Storage::CloudFilters::*;
use windows_sys::Win32::Storage::FileSystem::SetFileAttributesW;

const BIN: &str = env!("CARGO_BIN_EXE_anything-cli");
/// How long one run of the program may take: far longer than any of them
/// needs.
const PATIENCE: Duration = Duration::from_secs(180);

const ATTRIBUTE_DIRECTORY: u32 = 0x10;
const ATTRIBUTE_NORMAL: u32 = 0x80;
const ATTRIBUTE_PINNED: u32 = 0x0008_0000;
const ATTRIBUTE_UNPINNED: u32 = 0x0010_0000;
const ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
const SETTABLE: u32 = 0x1 | 0x2 | 0x4 | 0x20 | 0x80 | 0x100 | 0x1000 | 0x2000;
const STATUS_UNSUCCESSFUL: i32 = 0xC000_0001_u32 as i32;
/// `CF_HYDRATION_POLICY_MODIFIER_AUTO_DEHYDRATION_ALLOWED`: programs
/// other than the provider may turn files back into placeholders.
const AUTO_DEHYDRATION_ALLOWED: u16 = 0x4;

/// Said at once, past what the test harness keeps back until a test has
/// ended: where a test stands is of most use when it does not end.
fn step(what: &str) {
    use std::io::Write;
    static STARTED: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let since = STARTED.get_or_init(Instant::now).elapsed();
    let _ = writeln!(
        std::io::stderr(),
        "[cloud files {:>7.2} s] {what}",
        since.as_secs_f64()
    );
}

/// A test that stands still is ended, with the rest of the tests: the
/// filter makes a reader wait for its provider, and a provider that is
/// stuck would hold everything up.
fn watchdog() -> std::sync::Arc<std::sync::atomic::AtomicBool> {
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let over = done.clone();
    std::thread::spawn(move || {
        let started = Instant::now();
        while !over.load(std::sync::atomic::Ordering::Relaxed) {
            if started.elapsed() > 3 * PATIENCE {
                step("this test has been standing still for too long; giving up");
                std::process::exit(3);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    });
    done
}

/// A path for the functions of Windows. A long one with `\\?\` in front:
/// this test has no manifest that asks for long paths.
fn wide(path: &Path) -> Vec<u16> {
    wide_as(path, is_long(path))
}

/// Would Windows want `\\?\` in front of this path? (The bound of
/// `std::fs`, less a little.)
fn is_long(path: &Path) -> bool {
    path.as_os_str().len() >= 240
}

/// With the prefix, Windows takes a path as it is: it has to be absolute
/// and written with `\`, as the paths of this test are (`C:\...`).
fn wide_as(path: &Path, prefixed: bool) -> Vec<u16> {
    let prefix = if prefixed { r"\\?\" } else { "" };
    prefix
        .encode_utf16()
        .chain(path.as_os_str().encode_wide())
        .chain(Some(0))
        .collect()
}

fn wide_str(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// What the provider keeps "in the cloud", and what it was asked for.
#[derive(Default)]
struct Store {
    /// By the identity each placeholder was given: its path in the folder.
    contents: HashMap<String, Vec<u8>>,
    /// Every request for data: (identity, offset, length).
    requests: Vec<(String, i64, i64)>,
}

/// One for the whole process: the filter calls back into a function, and
/// the function has to find the store.
static STORE: Mutex<Option<Store>> = Mutex::new(None);

/// "FETCH_DATA": somebody reads a placeholder; hand over what was asked
/// for.
unsafe extern "system" fn fetch_data(
    info: *const CF_CALLBACK_INFO,
    parameters: *const CF_CALLBACK_PARAMETERS,
) {
    // SAFETY: the filter hands valid structures to its callbacks.
    let (info, wanted) = unsafe { (&*info, (*parameters).Anonymous.FetchData) };
    let identity = if info.FileIdentity.is_null() {
        String::new()
    } else {
        // SAFETY: the identity is the bytes the placeholder was made with.
        let bytes = unsafe {
            std::slice::from_raw_parts(
                info.FileIdentity.cast::<u8>(),
                info.FileIdentityLength as usize,
            )
        };
        String::from_utf8_lossy(bytes).into_owned()
    };
    let (offset, length) = (wanted.RequiredFileOffset, wanted.RequiredLength);
    step(&format!(
        "asked for {identity}: {length} bytes from {offset}"
    ));
    let data = {
        let mut store = STORE.lock().unwrap();
        let store = store.as_mut().expect("a provider is running");
        store.requests.push((identity.clone(), offset, length));
        store.contents.get(&identity).and_then(|contents| {
            contents
                .get(offset as usize..(offset + length) as usize)
                .map(<[u8]>::to_vec)
        })
    };
    let operation = CF_OPERATION_INFO {
        StructSize: size_of::<CF_OPERATION_INFO>() as u32,
        Type: CF_OPERATION_TYPE_TRANSFER_DATA,
        ConnectionKey: info.ConnectionKey,
        TransferKey: info.TransferKey,
        CorrelationVector: std::ptr::null(),
        SyncStatus: std::ptr::null(),
        RequestKey: info.RequestKey,
    };
    let mut transfer = CF_OPERATION_PARAMETERS {
        ParamSize: (std::mem::offset_of!(CF_OPERATION_PARAMETERS, Anonymous)
            + size_of::<CF_OPERATION_PARAMETERS_0_0>()) as u32,
        Anonymous: CF_OPERATION_PARAMETERS_0 {
            TransferData: CF_OPERATION_PARAMETERS_0_0 {
                Flags: 0,
                CompletionStatus: if data.is_some() {
                    0
                } else {
                    STATUS_UNSUCCESSFUL
                },
                Buffer: data
                    .as_ref()
                    .map_or(std::ptr::null(), |data| data.as_ptr().cast()),
                Offset: offset,
                Length: length,
            },
        },
    };
    // SAFETY: both structures are filled as the filter documents them,
    // and the buffer lives until the call returns.
    let result = unsafe { CfExecute(&operation, &mut transfer) };
    if result < 0 {
        step(&format!("handing over {identity} failed: 0x{result:08X}"));
    }
}

/// A folder that is registered with the cloud files filter, with this
/// process as its provider.
struct Provider {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    data: PathBuf,
    connection: CF_CONNECTION_KEY,
    watched: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Provider {
    /// `None`: the folder cannot be registered on this system.
    fn start(others_may_dehydrate: bool) -> Option<Provider> {
        step("a provider starts");
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        // Without the `\\?\` that Windows puts in front: the filter and
        // the program under test are given the path people would type.
        let base = PathBuf::from(
            base.to_str()
                .unwrap()
                .strip_prefix(r"\\?\")
                .unwrap_or(base.to_str().unwrap()),
        );
        let root = base.join("Cloud");
        let data = base.join("data");
        std::fs::create_dir_all(&root).unwrap();

        let name = wide_str("Anything test provider");
        let version = wide_str("1.0");
        let identity = b"anything-test";
        let registration = CF_SYNC_REGISTRATION {
            StructSize: size_of::<CF_SYNC_REGISTRATION>() as u32,
            ProviderName: name.as_ptr(),
            ProviderVersion: version.as_ptr(),
            SyncRootIdentity: identity.as_ptr().cast(),
            SyncRootIdentityLength: identity.len() as u32,
            FileIdentity: std::ptr::null(),
            FileIdentityLength: 0,
            ProviderId: GUID::from_u128(0x6f1f_3c52_8a0e_4d57_9b61_2d0c_5e7a_41b3),
        };
        let policies = CF_SYNC_POLICIES {
            StructSize: size_of::<CF_SYNC_POLICIES>() as u32,
            Hydration: CF_HYDRATION_POLICY {
                Primary: CF_HYDRATION_POLICY_FULL,
                Modifier: if others_may_dehydrate {
                    AUTO_DEHYDRATION_ALLOWED
                } else {
                    0
                },
            },
            Population: CF_POPULATION_POLICY {
                Primary: CF_POPULATION_POLICY_ALWAYS_FULL,
                Modifier: 0,
            },
            InSync: CF_INSYNC_POLICY_NONE,
            HardLink: CF_HARDLINK_POLICY_NONE,
            PlaceholderManagement: CF_PLACEHOLDER_MANAGEMENT_POLICY_DEFAULT,
        };
        let path = wide(&root);
        // SAFETY: NUL-terminated strings and structures that say how
        // large they are.
        let registered = unsafe {
            CfRegisterSyncRoot(
                path.as_ptr(),
                &registration,
                &policies,
                CF_REGISTER_FLAG_DISABLE_ON_DEMAND_POPULATION_ON_ROOT,
            )
        };
        if registered < 0 {
            let why = format!(
                "the folder {} cannot be registered with the cloud files filter: 0x{registered:08X}",
                root.display()
            );
            if std::env::var_os("ANYTHING_REQUIRE_CLOUD_FILES")
                .is_some_and(|value| !value.is_empty())
            {
                panic!("{why}");
            }
            eprintln!("skipped: {why}");
            return None;
        }
        *STORE.lock().unwrap() = Some(Store::default());
        let callbacks = [
            CF_CALLBACK_REGISTRATION {
                Type: CF_CALLBACK_TYPE_FETCH_DATA,
                Callback: Some(fetch_data),
            },
            CF_CALLBACK_REGISTRATION {
                Type: CF_CALLBACK_TYPE_NONE,
                Callback: None,
            },
        ];
        let mut connection: CF_CONNECTION_KEY = 0;
        // SAFETY: the table ends with the entry that says so.
        let connected = unsafe {
            CfConnectSyncRoot(
                path.as_ptr(),
                callbacks.as_ptr(),
                std::ptr::null(),
                CF_CONNECT_FLAG_NONE,
                &mut connection,
            )
        };
        if connected < 0 {
            // SAFETY: the path that was registered.
            unsafe { CfUnregisterSyncRoot(path.as_ptr()) };
            panic!("cannot connect to the registered folder: 0x{connected:08X}");
        }
        step("the provider is connected");
        Some(Provider {
            _tmp: tmp,
            root,
            data,
            connection,
            watched: watchdog(),
        })
    }

    /// A placeholder for a folder, or for a file with these contents:
    /// nothing of the contents is on the disk.
    fn placeholder(&self, relative: &str, contents: Option<&[u8]>) -> PathBuf {
        let path = self.root.join(relative);
        // By the length of what is made, not only of where it is made.
        let parent = wide_as(path.parent().unwrap(), is_long(&path));
        let name = wide_str(path.file_name().unwrap().to_str().unwrap());
        let identity = relative.as_bytes();
        // A day ago: nothing that may still be written to.
        let since_1601 = Duration::from_secs(11_644_473_600)
            + std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
            - Duration::from_secs(86_400);
        let time = (since_1601.as_nanos() / 100) as i64;
        let mut info = CF_PLACEHOLDER_CREATE_INFO {
            RelativeFileName: name.as_ptr(),
            FileIdentity: identity.as_ptr().cast(),
            FileIdentityLength: identity.len() as u32,
            Flags: CF_PLACEHOLDER_CREATE_FLAG_MARK_IN_SYNC
                | if contents.is_none() {
                    CF_PLACEHOLDER_CREATE_FLAG_DISABLE_ON_DEMAND_POPULATION
                } else {
                    0
                },
            ..Default::default()
        };
        info.FsMetadata.FileSize = contents.map_or(0, |contents| contents.len() as i64);
        info.FsMetadata.BasicInfo.FileAttributes = if contents.is_some() {
            ATTRIBUTE_NORMAL
        } else {
            ATTRIBUTE_DIRECTORY
        };
        info.FsMetadata.BasicInfo.CreationTime = time;
        info.FsMetadata.BasicInfo.LastWriteTime = time;
        info.FsMetadata.BasicInfo.LastAccessTime = time;
        info.FsMetadata.BasicInfo.ChangeTime = time;
        let mut made = 0u32;
        // SAFETY: one entry, with strings and bytes that live until the
        // call returns.
        let result = unsafe {
            CfCreatePlaceholders(
                parent.as_ptr(),
                &mut info,
                1,
                CF_CREATE_FLAG_NONE,
                &mut made,
            )
        };
        step(&format!("a placeholder for {relative}: 0x{result:08X}"));
        assert!(
            result >= 0 && made == 1 && info.Result >= 0,
            "no placeholder for {relative}: 0x{result:08X} / 0x{:08X}",
            info.Result
        );
        if let Some(contents) = contents {
            let mut store = STORE.lock().unwrap();
            store
                .as_mut()
                .unwrap()
                .contents
                .insert(relative.to_string(), contents.to_vec());
        }
        path
    }

    /// The files that were asked for, each as often as it was asked for
    /// from its beginning.
    fn fetched(&self) -> Vec<String> {
        let store = STORE.lock().unwrap();
        let mut names: Vec<String> = store
            .as_ref()
            .unwrap()
            .requests
            .iter()
            .filter(|(_, offset, _)| *offset == 0)
            .map(|(name, _, _)| name.clone())
            .collect();
        names.sort();
        names
    }

    fn requests(&self) -> Vec<(String, i64, i64)> {
        STORE.lock().unwrap().as_ref().unwrap().requests.clone()
    }

    /// Run the program to its end. A run that does not end is stopped and
    /// told about, with what it said: a file that is never handed over
    /// must not hold the tests up for as long as they are allowed to take.
    fn run(&self, args: &[&str]) -> Output {
        use std::io::Read;
        step(&format!("anything-cli {}", args.join(" ")));
        let mut child = Command::new(BIN)
            .arg("--data-dir")
            .arg(&self.data)
            .arg("-vv")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to run anything-cli");
        let mut stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let out = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = stdout.read_to_end(&mut bytes);
            bytes
        });
        let err = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = stderr.read_to_end(&mut bytes);
            bytes
        });
        let started = Instant::now();
        let (status, stopped) = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break (status, false);
            }
            if started.elapsed() > PATIENCE {
                let _ = child.kill();
                break (child.wait().unwrap(), true);
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let (stdout, stderr) = (out.join().unwrap(), err.join().unwrap());
        assert!(
            !stopped,
            "anything-cli {args:?} did not end in {PATIENCE:?}:\n{}\n{}\nrequests: {:?}",
            String::from_utf8_lossy(&stdout),
            String::from_utf8_lossy(&stderr),
            self.requests()
        );
        Output {
            status,
            stdout,
            stderr,
        }
    }

    fn ok(&self, args: &[&str]) -> (String, String) {
        let output = self.run(args);
        let out = String::from_utf8_lossy(&output.stdout).into_owned();
        let err = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(
            output.status.success(),
            "anything-cli {args:?} failed ({}):\n{out}\n{err}",
            output.status,
        );
        (out, err)
    }

    /// File names found by a search.
    fn names(&self, query: &str) -> Vec<String> {
        let output = self.run(&["search", "--paths-only", "--limit", "0", query]);
        let code = output.status.code();
        assert!(
            code == Some(0) || code == Some(1),
            "search {query} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let mut names: Vec<String> = String::from_utf8_lossy(&output.stdout)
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

impl Drop for Provider {
    fn drop(&mut self) {
        step("the provider leaves");
        let path = wide(&self.root);
        // SAFETY: the connection and the path of this provider.
        let (disconnected, unregistered) = unsafe {
            (
                CfDisconnectSyncRoot(self.connection),
                CfUnregisterSyncRoot(path.as_ptr()),
            )
        };
        *STORE.lock().unwrap() = None;
        self.watched
            .store(true, std::sync::atomic::Ordering::Relaxed);
        step(&format!(
            "the provider has left (0x{disconnected:08X}, 0x{unregistered:08X})"
        ));
    }
}

fn attributes(path: &Path) -> u32 {
    std::fs::symlink_metadata(path).unwrap().file_attributes()
}

/// Is nothing of the file's contents on the disk?
fn is_placeholder(path: &Path) -> bool {
    attributes(path) & ATTRIBUTE_RECALL_ON_DATA_ACCESS != 0
}

/// How much of the disk the file takes up.
fn size_on_disk(path: &Path) -> u64 {
    use windows_sys::Win32::Storage::FileSystem::GetCompressedFileSizeW;
    let path = wide(path);
    let mut high = 0u32;
    // SAFETY: a NUL-terminated path and a place for the upper half.
    let low = unsafe { GetCompressedFileSizeW(path.as_ptr(), &mut high) };
    (u64::from(high) << 32) | u64::from(low)
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../anything-core/tests/fixtures")
            .join(name),
    )
    .unwrap()
}

/// Text that is longer than the pieces a file is handed over in.
fn long_text(word: &str) -> Vec<u8> {
    let mut text = format!("the {word} came first\n");
    let mut line = 0;
    while text.len() < 300_000 {
        line += 1;
        text.push_str(&format!("line {line} of many, and nothing else on it\n"));
    }
    text.into_bytes()
}

// One provider at a time: the store is the process's.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

#[test]
fn placeholders_are_found_by_name_then_read_and_given_back() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Some(provider) = Provider::start(true) else {
        return;
    };
    let report = provider.placeholder("report.txt", Some(b"the wombat objected to the budget\n"));
    provider.placeholder("Projects", None);
    let document = provider.placeholder("Projects/sample.docx", Some(&fixture("sample.docx")));
    let long = provider.placeholder("Projects/long.txt", Some(&long_text("numbat")));
    // And a file like any other, next to them.
    let here = provider.root.join("here.txt");
    std::fs::write(&here, "the bilby left early\n").unwrap();
    for placeholder in [&report, &document, &long] {
        assert!(is_placeholder(placeholder), "{}", placeholder.display());
        assert_eq!(size_on_disk(placeholder), 0, "{}", placeholder.display());
    }
    assert!(!is_placeholder(&here));

    // Listed with everything a listing has, and nothing was fetched for
    // it.
    let root = provider.root.to_str().unwrap().to_string();
    provider.ok(&["index", &root]);
    assert_eq!(provider.names("report"), ["report.txt"]);
    assert_eq!(provider.names("sample.docx"), ["sample.docx"]);
    assert_eq!(provider.names("bilby"), ["here.txt"]);
    assert!(provider.names("wombat").is_empty());
    assert!(provider.names("marmalade").is_empty());
    assert_eq!(provider.requests(), [], "listing fetched something");
    let (json, _) = provider.ok(&["search", "--json", "report.txt"]);
    assert!(json.contains(r#""online":true"#), "{json}");
    assert!(json.contains(r#""size":34"#), "{json}");
    let (status, _) = provider.ok(&["cloud"]);
    assert!(
        status.contains("3 files, contents of 3 not read"),
        "{status}"
    );
    // Looking at one does not fetch it either.
    let extract = provider.run(&["extract", report.to_str().unwrap()]);
    assert_eq!(extract.status.code(), Some(2));
    assert!(is_placeholder(&report));
    assert_eq!(provider.requests(), [], "looking fetched something");

    // Read, one at a time.
    let (summary, log) = provider.ok(&["cloud", "on"]);
    let said = format!("{summary}\n{log}\nrequests: {:?}", provider.requests());
    assert_eq!(provider.names("wombat"), ["report.txt"], "{said}");
    assert_eq!(provider.names("marmalade"), ["sample.docx"], "{said}");
    assert_eq!(provider.names("numbat"), ["long.txt"], "{said}");
    assert!(
        summary.contains("3 files that are kept online were fetched"),
        "{said}"
    );
    // Each of them once.
    assert_eq!(
        provider.fetched(),
        ["Projects/long.txt", "Projects/sample.docx", "report.txt"],
        "{said}"
    );
    // And every one of them is a placeholder again, taking up nothing.
    for placeholder in [&report, &document, &long] {
        assert!(
            is_placeholder(placeholder),
            "{}\n{said}",
            placeholder.display()
        );
        assert_eq!(
            size_on_disk(placeholder),
            0,
            "{}\n{said}",
            placeholder.display()
        );
    }
    // Turned back into placeholders by the program itself, the moment
    // they were read: not left to the provider to do some time.
    assert!(
        log.contains("turned back into a placeholder")
            && !log.contains("marking it as not needed here"),
        "not given back directly:\n{said}"
    );
    assert!(!said.contains("warning"), "{said}");
    // Nothing of them is left in the program's own folder.
    let copies = provider.data.join("data").join("fetched");
    let left: Vec<_> = std::fs::read_dir(&copies)
        .map(|entries| entries.flatten().map(|entry| entry.file_name()).collect())
        .unwrap_or_default();
    assert!(left.is_empty(), "{left:?}");

    // Another look: nothing is fetched twice.
    provider.ok(&["index"]);
    assert_eq!(provider.fetched().len(), 3);
    let (status, _) = provider.ok(&["cloud"]);
    assert!(
        status.contains("3 files, contents of 0 not read"),
        "{status}"
    );
    assert_eq!(provider.names("wombat"), ["report.txt"]);
}

/// The folder of OneDrive is in the home folder, and it is the home
/// folder that is indexed. Whoever lists the folder a cloud folder is in
/// is shown that the cloud folder is a reparse point, which is otherwise
/// kept from programs that are no part of Windows; it is a folder all the
/// same, and what is in it is found.
#[test]
fn a_cloud_folder_is_gone_into_from_the_folder_it_is_in() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Some(provider) = Provider::start(true) else {
        return;
    };
    let report = provider.placeholder("report.txt", Some(b"the wombat objected to the budget\n"));
    provider.placeholder("Projects", None);
    let long = provider.placeholder("Projects/long.txt", Some(&long_text("numbat")));
    let here = provider.root.join("here.txt");
    std::fs::write(&here, "the bilby left early\n").unwrap();
    // And a file next to the cloud folder.
    let above = provider.root.parent().unwrap().to_path_buf();
    std::fs::write(above.join("beside.txt"), "the quokka stayed behind\n").unwrap();
    for entry in std::fs::read_dir(&above).unwrap().flatten() {
        step(&format!(
            "{} as its folder lists it to the provider: attributes 0x{:08X}",
            entry.file_name().to_string_lossy(),
            entry.metadata().unwrap().file_attributes()
        ));
    }

    // The folder above, not the cloud folder itself.
    let (_, log) = provider.ok(&["index", above.to_str().unwrap()]);
    let said = format!("{log}\nrequests: {:?}", provider.requests());
    assert_eq!(provider.names("beside"), ["beside.txt"], "{said}");
    assert_eq!(provider.names("report"), ["report.txt"], "{said}");
    assert_eq!(provider.names("long.txt"), ["long.txt"], "{said}");
    assert_eq!(provider.names("bilby"), ["here.txt"], "{said}");
    assert_eq!(provider.names("quokka"), ["beside.txt"], "{said}");
    // What is kept online is known to be, and nothing was fetched.
    assert!(provider.names("wombat").is_empty(), "{said}");
    assert_eq!(provider.requests(), [], "listing fetched something");
    let (json, _) = provider.ok(&["search", "--json", "report.txt"]);
    assert!(json.contains(r#""online":true"#), "{json}");
    let (status, _) = provider.ok(&["cloud"]);
    assert!(
        status.contains("2 files, contents of 2 not read"),
        "{status}"
    );

    // And read like those of a cloud folder that is indexed by itself.
    let (summary, log) = provider.ok(&["cloud", "on"]);
    let said = format!("{summary}\n{log}\nrequests: {:?}", provider.requests());
    assert_eq!(provider.names("wombat"), ["report.txt"], "{said}");
    assert_eq!(provider.names("numbat"), ["long.txt"], "{said}");
    assert_eq!(
        provider.fetched(),
        ["Projects/long.txt", "report.txt"],
        "{said}"
    );
    for placeholder in [&report, &long] {
        assert!(
            is_placeholder(placeholder),
            "{}\n{said}",
            placeholder.display()
        );
    }
    assert!(!said.contains("warning"), "{said}");
}

/// A file deeper than `MAX_PATH`, as so many are in a folder of OneDrive
/// for work or school (`OneDrive - <organisation>`, and the libraries of
/// SharePoint next to it). Until 0.9.1 it was read and then could not be
/// given back: Windows was asked about it without `\\?\` in front, said
/// "The system cannot find the path specified. (os error 3)", and nothing
/// more was fetched from the folder.
#[test]
fn a_file_with_a_long_path_is_read_and_given_back() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Some(provider) = Provider::start(true) else {
        return;
    };
    // Written with `\`: a path with `\\?\` in front is not tidied.
    let mut relative = String::new();
    while provider.root.join(&relative).as_os_str().len() < 300 {
        if !relative.is_empty() {
            relative.push('\\');
        }
        relative.push_str("Shared Documents - A Team With A Long Name");
        provider.placeholder(&relative, None);
    }
    let deep_relative = format!("{relative}\\minutes.txt");
    let deep = provider.placeholder(&deep_relative, Some(b"the wombat objected to the budget\n"));
    let short = provider.placeholder("report.txt", Some(b"the numbat abstained from it\n"));
    assert!(deep.as_os_str().len() > 300, "{}", deep.display());
    assert!(is_placeholder(&deep));
    let root = provider.root.to_str().unwrap().to_string();
    provider.ok(&["index", &root]);
    assert_eq!(provider.names("minutes"), ["minutes.txt"]);
    assert_eq!(provider.requests(), [], "listing fetched something");

    let (summary, log) = provider.ok(&["cloud", "on"]);
    let said = format!("{summary}\n{log}\nrequests: {:?}", provider.requests());
    assert_eq!(provider.names("wombat"), ["minutes.txt"], "{said}");
    assert_eq!(provider.names("numbat"), ["report.txt"], "{said}");
    assert!(
        summary.contains("2 files that are kept online were fetched"),
        "{said}"
    );
    assert_eq!(
        provider.fetched(),
        [deep_relative.as_str(), "report.txt"],
        "{said}"
    );
    for placeholder in [&deep, &short] {
        assert!(
            is_placeholder(placeholder),
            "{}\n{said}",
            placeholder.display()
        );
        assert_eq!(
            size_on_disk(placeholder),
            0,
            "{}\n{said}",
            placeholder.display()
        );
    }
    // Directly, as a file with a short path is.
    assert!(
        log.contains("turned back into a placeholder")
            && !log.contains("marking it as not needed here"),
        "not given back directly:\n{said}"
    );
    // Not "could not be given back to the cloud", which is a warning.
    assert!(!said.contains("warning"), "{said}");
}

#[test]
fn a_file_that_is_to_stay_on_the_device_stays() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Some(provider) = Provider::start(true) else {
        return;
    };
    let pinned = provider.placeholder("pinned.txt", Some(b"the wombat objected to the budget\n"));
    let other = provider.placeholder("other.txt", Some(b"the numbat abstained from it\n"));
    let root = provider.root.to_str().unwrap().to_string();
    provider.ok(&["index", &root]);

    // "Always keep on this device", before the provider has got to it.
    let path = wide(&pinned);
    // SAFETY: a NUL-terminated path.
    let set = unsafe {
        SetFileAttributesW(
            path.as_ptr(),
            (attributes(&pinned) & SETTABLE & !ATTRIBUTE_UNPINNED) | ATTRIBUTE_PINNED,
        )
    };
    assert!(set != 0, "{}", std::io::Error::last_os_error());
    assert!(attributes(&pinned) & ATTRIBUTE_PINNED != 0);

    let (summary, log) = provider.ok(&["cloud", "on"]);
    let said = format!("{summary}\n{log}\nrequests: {:?}", provider.requests());
    assert_eq!(provider.names("wombat"), ["pinned.txt"], "{said}");
    assert_eq!(provider.names("numbat"), ["other.txt"], "{said}");
    // Read, and left where its owner wants it.
    assert!(!is_placeholder(&pinned), "{said}");
    assert!(is_placeholder(&other), "{said}");
    assert!(!said.contains("warning"), "{said}");
}

/// A provider that lets nobody else turn its files into placeholders,
/// and does it itself when a file is marked as not needed here: the way
/// that is open to every program.
#[test]
fn a_provider_that_frees_the_space_itself_is_asked_to() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Some(provider) = Provider::start(false) else {
        return;
    };
    let report = provider.placeholder("report.txt", Some(b"the wombat objected to the budget\n"));
    let long = provider.placeholder("long.txt", Some(&long_text("numbat")));
    let root = provider.root.to_str().unwrap().to_string();
    provider.ok(&["index", &root]);
    assert_eq!(provider.requests(), [], "listing fetched something");

    // The provider at work: what is marked as not needed here and is on
    // the disk is sent away.
    let files = [report.clone(), long.clone()];
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop = done.clone();
    let worker = std::thread::spawn(move || {
        let mut sent_away = Vec::new();
        let mut refused = None;
        while !stop.load(std::sync::atomic::Ordering::Relaxed) {
            for file in &files {
                let attributes = attributes(file);
                if attributes & ATTRIBUTE_UNPINNED != 0
                    && attributes & ATTRIBUTE_RECALL_ON_DATA_ACCESS == 0
                {
                    match dehydrate(file) {
                        Ok(()) => {
                            step(&format!("{} sent away", file.display()));
                            sent_away.push(file.clone());
                        }
                        // Said once for each answer: it is asked again
                        // twenty times a second.
                        Err(code) if refused != Some(code) => {
                            refused = Some(code);
                            step(&format!("{} not sent away: 0x{code:08X}", file.display()));
                        }
                        Err(_) => {}
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        sent_away
    });

    let started = Instant::now();
    let (summary, log) = provider.ok(&["cloud", "on"]);
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    let sent_away = worker.join().unwrap();
    let said = format!(
        "{summary}\n{log}\nrequests: {:?}\nsent away by the provider: {sent_away:?}\ntook {:?}",
        provider.requests(),
        started.elapsed()
    );
    assert_eq!(provider.names("wombat"), ["report.txt"], "{said}");
    assert_eq!(provider.names("numbat"), ["long.txt"], "{said}");
    for placeholder in [&report, &long] {
        assert!(
            is_placeholder(placeholder),
            "{}\n{said}",
            placeholder.display()
        );
    }
    assert_eq!(provider.fetched(), ["long.txt", "report.txt"], "{said}");
    assert!(!said.contains("warning"), "{said}");
    // The provider was asked what it allows, and was left to do it.
    assert!(
        log.contains("its provider frees the space itself")
            && !log.contains("turned back into a placeholder"),
        "{said}"
    );
    assert_eq!(sent_away.len(), 2, "{said}");
}

/// What a provider does to free the space of a file.
fn dehydrate(path: &Path) -> Result<(), i32> {
    let wide = wide(path);
    let mut handle = std::ptr::null_mut();
    // SAFETY: a NUL-terminated path and a place for the handle, which is
    // closed once.
    unsafe {
        let opened = CfOpenFileWithOplock(
            wide.as_ptr(),
            CF_OPEN_FILE_FLAG_EXCLUSIVE | CF_OPEN_FILE_FLAG_WRITE_ACCESS,
            &mut handle,
        );
        if opened < 0 {
            return Err(opened);
        }
        let result =
            CfDehydratePlaceholder(handle, 0, -1, CF_DEHYDRATE_FLAG_NONE, std::ptr::null_mut());
        CfCloseHandle(handle);
        if result < 0 {
            return Err(result);
        }
    }
    Ok(())
}
