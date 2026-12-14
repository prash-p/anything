//! One Anything per index: a second start hands its request to the program
//! that is already running, over a local socket (a named pipe on Windows).

use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::time::Duration;

use crate::i18n::t;

use serde::{Deserialize, Serialize};

/// What one instance asks of another.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "lowercase")]
pub enum Message {
    /// Show the window, optionally with a search.
    Show {
        #[serde(default)]
        query: Option<String>,
        /// The asking program's permission to take the keyboard focus
        /// (an XDG activation token), where the desktop hands one out.
        #[serde(default)]
        token: Option<String>,
    },
    /// Show the window, or hide it if it has the focus.
    Toggle {
        #[serde(default)]
        token: Option<String>,
    },
    /// Stop the program.
    Quit,
    /// Is anyone there?
    Ping,
}

/// Where the instance for one data directory listens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    #[cfg(unix)]
    path: std::path::PathBuf,
    #[cfg(windows)]
    name: String,
}

/// FNV-1a: the same value in every version of the program, unlike the
/// standard library's hasher.
fn stable_hash(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

impl Endpoint {
    /// The endpoint for the index kept in `data_dir`.
    pub fn for_data_dir(data_dir: &Path) -> Endpoint {
        let absolute = std::path::absolute(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
        let key = absolute.to_string_lossy();
        #[cfg(windows)]
        {
            // Paths are not case sensitive, and pipe names are shared by
            // everyone on the machine: the user's profile is in the path.
            let hash = stable_hash(key.to_lowercase().as_bytes());
            Endpoint {
                name: format!(r"\\.\pipe\anything-{hash:016x}"),
            }
        }
        #[cfg(unix)]
        {
            let hash = stable_hash(key.as_bytes());
            let file = format!("anything-{hash:016x}.sock");
            let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from);
            Endpoint {
                path: socket_dir(runtime_dir, &absolute, &file).join(file),
            }
        }
    }
}

/// The longest path a socket can have on every Unix (the limit is 104
/// bytes on some and 108 on Linux, with the final NUL).
#[cfg(unix)]
const MAX_SOCKET_PATH: usize = 100;

/// The directory for the socket `file` of the index in `data_dir`: one
/// that only this user can write to, and whose path is short enough.
#[cfg(unix)]
fn socket_dir(
    runtime_dir: Option<std::path::PathBuf>,
    data_dir: &Path,
    file: &str,
) -> std::path::PathBuf {
    let fits = |dir: &Path| dir.as_os_str().len() + 1 + file.len() <= MAX_SOCKET_PATH;
    // The per-user runtime directory is private and cleaned up by the
    // system.
    if let Some(dir) = runtime_dir.filter(|dir| dir.is_absolute() && dir.is_dir() && fits(dir)) {
        return dir;
    }
    if fits(data_dir) {
        return data_dir.to_path_buf();
    }
    private_temp_dir()
        .filter(|dir| fits(dir))
        .unwrap_or_else(|| data_dir.to_path_buf())
}

/// A directory under the system's temporary directory that belongs to this
/// user and that nobody else can look into.
#[cfg(unix)]
fn private_temp_dir() -> Option<std::path::PathBuf> {
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    let user = unsafe { libc::geteuid() };
    let dir = std::env::temp_dir().join(format!("anything-{user}"));
    match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(_) => return None,
    }
    // Somebody else may have made a directory of this name first.
    let meta = std::fs::symlink_metadata(&dir).ok()?;
    (meta.is_dir() && meta.uid() == user && meta.mode() & 0o077 == 0).then_some(dir)
}

/// Send `message` to the running instance. An error means that there is
/// none (or that it does not answer).
pub fn send(endpoint: &Endpoint, message: &Message) -> io::Result<()> {
    let mut stream = platform::connect(endpoint)?;
    let mut line = serde_json::to_string(message).map_err(io::Error::other)?;
    line.push('\n');
    stream.write_all(line.as_bytes())?;
    stream.flush()?;
    let mut answer = String::new();
    BufReader::new(stream).read_line(&mut answer)?;
    if answer.trim() == "ok" {
        Ok(())
    } else {
        Err(io::Error::other(t("the running Anything did not answer")))
    }
}

/// Why this program cannot listen for other instances.
#[derive(Debug)]
pub enum ServeError {
    /// Another instance is listening already.
    AlreadyRunning,
    Io(io::Error),
}

/// Listen for other instances and pass what they ask to `handle`, on a
/// background thread, for as long as the program runs.
pub fn serve(
    endpoint: &Endpoint,
    handle: impl Fn(Message) + Send + 'static,
) -> Result<(), ServeError> {
    let listener = platform::listen(endpoint)?;
    std::thread::Builder::new()
        .name("instance".into())
        .spawn(move || platform::run(listener, &handle))
        .map_err(ServeError::Io)?;
    Ok(())
}

/// Read one request from a connection and answer it.
fn answer(stream: impl Read + Write, handle: &dyn Fn(Message)) {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    // A request is one short line; refuse anything else.
    let read = (&mut reader).take(64 * 1024).read_line(&mut line);
    let message = match read {
        Ok(_) => serde_json::from_str::<Message>(line.trim()),
        Err(e) => {
            log::debug!("instance: unreadable request: {e}");
            return;
        }
    };
    let reply: &[u8] = match message {
        Ok(message) => {
            log::debug!("instance: asked to {message:?}");
            if message != Message::Ping {
                handle(message);
            }
            b"ok\n"
        }
        Err(e) => {
            log::debug!("instance: request not understood: {e}");
            b"what\n"
        }
    };
    let stream = reader.get_mut();
    let _ = stream.write_all(reply);
    let _ = stream.flush();
}

/// How long a client waits for the running instance.
const TIMEOUT: Duration = Duration::from_secs(3);

#[cfg(unix)]
mod platform {
    use std::os::unix::net::{UnixListener, UnixStream};

    use super::*;

    pub fn connect(endpoint: &Endpoint) -> io::Result<UnixStream> {
        let stream = UnixStream::connect(&endpoint.path)?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        stream.set_write_timeout(Some(TIMEOUT))?;
        Ok(stream)
    }

    pub fn listen(endpoint: &Endpoint) -> Result<UnixListener, ServeError> {
        if let Some(dir) = endpoint.path.parent() {
            // The data directory of a first start does not exist yet.
            let _ = std::fs::create_dir_all(dir);
        }
        match UnixListener::bind(&endpoint.path) {
            Ok(listener) => return Ok(listener),
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => {}
            Err(e) => return Err(ServeError::Io(e)),
        }
        // The socket file exists. Either someone listens, or it was left
        // behind by a program that did not exit cleanly.
        if send(endpoint, &Message::Ping).is_ok() {
            return Err(ServeError::AlreadyRunning);
        }
        let _ = std::fs::remove_file(&endpoint.path);
        UnixListener::bind(&endpoint.path).map_err(|e| {
            if e.kind() == io::ErrorKind::AddrInUse {
                ServeError::AlreadyRunning
            } else {
                ServeError::Io(e)
            }
        })
    }

    pub fn run(listener: UnixListener, handle: &dyn Fn(Message)) {
        for stream in listener.incoming() {
            match stream {
                Ok(stream) => {
                    let _ = stream.set_read_timeout(Some(TIMEOUT));
                    let _ = stream.set_write_timeout(Some(TIMEOUT));
                    answer(stream, handle);
                }
                Err(e) => {
                    log::warn!("instance: cannot accept a connection: {e}");
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
        }
    }

    /// Remove the socket file when the program ends.
    pub fn cleanup(endpoint: &Endpoint) {
        let _ = std::fs::remove_file(&endpoint.path);
    }
}

#[cfg(windows)]
mod platform {
    use std::fs::File;
    use std::time::Instant;

    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED,
        HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FlushFileBuffers, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
        PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};

    use super::*;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn connect(endpoint: &Endpoint) -> io::Result<File> {
        // The running instance is about to come to the front on our behalf.
        unsafe { AllowSetForegroundWindow(ASFW_ANY) };
        let started = Instant::now();
        loop {
            let opened = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&endpoint.name);
            match opened {
                Ok(file) => return Ok(file),
                // The instance is answering someone else: try again shortly.
                Err(e)
                    if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32)
                        && started.elapsed() < TIMEOUT =>
                {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => return Err(e),
            }
        }
    }

    pub struct Pipe(HANDLE);

    // SAFETY: the handle is only used by the thread it is moved to.
    unsafe impl Send for Pipe {}

    impl Drop for Pipe {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }

    pub fn listen(endpoint: &Endpoint) -> Result<Pipe, ServeError> {
        let name = wide(&endpoint.name);
        // SAFETY: `name` is a NUL-terminated string that outlives the call.
        // Without security attributes the pipe can be written to by its
        // creator and by administrators only.
        let handle = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                4096,
                4096,
                0,
                std::ptr::null(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            let error = unsafe { GetLastError() };
            return Err(
                if error == ERROR_ACCESS_DENIED || error == ERROR_PIPE_BUSY {
                    ServeError::AlreadyRunning
                } else {
                    ServeError::Io(io::Error::from_raw_os_error(error as i32))
                },
            );
        }
        Ok(Pipe(handle))
    }

    /// The server's end of the pipe as a stream. Reading and writing go
    /// through the borrowed handle; nothing is closed on drop.
    struct Connection(HANDLE);

    impl io::Read for Connection {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let mut read = 0u32;
            // SAFETY: `buf` is valid for `buf.len()` bytes.
            let ok = unsafe {
                ReadFile(
                    self.0,
                    buf.as_mut_ptr(),
                    buf.len().min(u32::MAX as usize) as u32,
                    &mut read,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                // A client that hung up ends the request.
                return Ok(0);
            }
            Ok(read as usize)
        }
    }

    impl Write for Connection {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let mut written = 0u32;
            // SAFETY: `buf` is valid for `buf.len()` bytes.
            let ok = unsafe {
                WriteFile(
                    self.0,
                    buf.as_ptr(),
                    buf.len().min(u32::MAX as usize) as u32,
                    &mut written,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(written as usize)
        }

        fn flush(&mut self) -> io::Result<()> {
            unsafe { FlushFileBuffers(self.0) };
            Ok(())
        }
    }

    pub fn run(pipe: Pipe, handle: &dyn Fn(Message)) {
        loop {
            // SAFETY: the handle is a pipe created by `listen`.
            let connected = unsafe { ConnectNamedPipe(pipe.0, std::ptr::null_mut()) } != 0
                || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;
            if !connected {
                log::warn!(
                    "instance: cannot accept a connection: {}",
                    io::Error::last_os_error()
                );
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
            answer(Connection(pipe.0), handle);
            unsafe { DisconnectNamedPipe(pipe.0) };
        }
    }

    pub fn cleanup(_endpoint: &Endpoint) {}
}

/// Tidy up when the program ends.
pub fn cleanup(endpoint: &Endpoint) {
    platform::cleanup(endpoint);
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    #[test]
    fn messages_survive_the_wire() {
        for message in [
            Message::Show {
                query: Some("tax \"2023\"\nreturn".into()),
                token: None,
            },
            Message::Toggle {
                token: Some("abc".into()),
            },
            Message::Quit,
            Message::Ping,
        ] {
            let line = serde_json::to_string(&message).unwrap();
            assert!(!line.contains('\n'), "{line}");
            assert_eq!(serde_json::from_str::<Message>(&line).unwrap(), message);
        }
        // Fields added later may be missing.
        assert_eq!(
            serde_json::from_str::<Message>(r#"{"do":"show"}"#).unwrap(),
            Message::Show {
                query: None,
                token: None
            }
        );
    }

    #[test]
    fn endpoints_differ_by_data_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let a = Endpoint::for_data_dir(&tmp.path().join("a"));
        assert_eq!(a, Endpoint::for_data_dir(&tmp.path().join("a")));
        assert_ne!(a, Endpoint::for_data_dir(&tmp.path().join("b")));
        assert_eq!(stable_hash(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(stable_hash(b"a"), 0xaf63_dc4c_8601_ec8c);
    }

    #[cfg(unix)]
    #[test]
    fn sockets_go_where_their_path_is_short_enough() {
        let file = "anything-0123456789abcdef.sock";
        let tmp = tempfile::tempdir().unwrap();
        let data = Path::new("/home/me/.local/share/Anything");
        // The runtime directory, if there is one.
        assert_eq!(
            socket_dir(Some(tmp.path().to_path_buf()), data, file),
            tmp.path()
        );
        assert_eq!(socket_dir(None, data, file), data);
        assert_eq!(socket_dir(Some("/does/not/exist".into()), data, file), data);
        // Paths that a socket cannot have are passed over.
        let long = tmp.path().join("x".repeat(90));
        std::fs::create_dir(&long).unwrap();
        assert_eq!(socket_dir(Some(long.clone()), data, file), data);
        let private = socket_dir(Some(long.clone()), &long, file);
        assert_ne!(private, long);
        assert!(private.join(file).as_os_str().len() <= MAX_SOCKET_PATH);
        use std::os::unix::fs::MetadataExt as _;
        assert_eq!(std::fs::metadata(&private).unwrap().mode() & 0o077, 0);
    }

    #[test]
    fn a_second_instance_reaches_the_first() {
        let tmp = tempfile::tempdir().unwrap();
        let endpoint = Endpoint::for_data_dir(tmp.path());
        // Nobody is listening yet.
        assert!(send(&endpoint, &Message::Ping).is_err());

        let (tx, rx) = mpsc::channel();
        serve(&endpoint, move |message| tx.send(message).unwrap()).unwrap();
        // Only one program can listen.
        assert!(matches!(
            serve(&endpoint, |_| {}),
            Err(ServeError::AlreadyRunning)
        ));

        let show = Message::Show {
            query: Some("budget".into()),
            token: None,
        };
        send(&endpoint, &show).unwrap();
        send(&endpoint, &Message::Ping).unwrap();
        send(&endpoint, &Message::Quit).unwrap();
        let wait = Duration::from_secs(5);
        assert_eq!(rx.recv_timeout(wait).unwrap(), show);
        // The ping is answered without being passed on.
        assert_eq!(rx.recv_timeout(wait).unwrap(), Message::Quit);
        cleanup(&endpoint);
    }

    #[cfg(unix)]
    #[test]
    fn a_socket_left_behind_is_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let endpoint = Endpoint::for_data_dir(tmp.path());
        // A listener that goes away without removing its socket file.
        drop(std::os::unix::net::UnixListener::bind(&endpoint.path).unwrap());
        assert!(endpoint.path.exists());
        assert!(send(&endpoint, &Message::Ping).is_err());
        serve(&endpoint, |_| {}).unwrap();
        send(&endpoint, &Message::Ping).unwrap();
        cleanup(&endpoint);
    }
}
