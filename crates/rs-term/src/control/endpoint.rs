//! Where a control endpoint lives and how to bind, reach and list it: a
//! Unix domain socket on Unix, a named pipe on Windows.

use std::fmt;
use std::io;
use std::path::PathBuf;

use std::time::Duration;

use interprocess::local_socket::{
    GenericFilePath, Listener, ListenerOptions, Name, Stream, ToFsName,
};

/// How long `connect` waits for a pipe whose instances are all taken.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// How long `list` waits for each endpoint before it counts as not live.
const PROBE_TIMEOUT: Duration = Duration::from_millis(250);

/// Most characters of an endpoint name.
const MAX_NAME: usize = 64;

/// `[A-Za-z0-9._-]{1,64}`.
pub fn valid_name(name: &str) -> bool {
    (1..=MAX_NAME).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

pub const NAME_RULE: &str = "Control name must be 1 to 64 characters of A-Z a-z 0-9 . _ -";

#[derive(Debug)]
pub enum BindError {
    /// A process is listening on the endpoint.
    InUse,
    Io(io::Error),
}

impl fmt::Display for BindError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InUse => f.write_str("another process is listening on it"),
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl From<io::Error> for BindError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// The address of one endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    path: PathBuf,
}

impl Endpoint {
    /// The endpoint called `name` in the per-user location.
    pub fn named(name: &str) -> Result<Self, String> {
        if !valid_name(name) {
            return Err(NAME_RULE.into());
        }
        Ok(Self {
            path: platform::path_of(name),
        })
    }

    /// An endpoint at an explicit socket path.
    #[cfg(unix)]
    pub fn at(path: PathBuf) -> Self {
        Self { path }
    }

    #[cfg(test)]
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    fn name(&self) -> io::Result<Name<'_>> {
        self.path.as_path().to_fs_name::<GenericFilePath>()
    }

    /// Connects to the endpoint, waiting at most `CONNECT_TIMEOUT` for a
    /// busy one. On Windows the pipe's server must run as the current user.
    pub fn connect(&self) -> io::Result<Stream> {
        self.connect_within(CONNECT_TIMEOUT)
    }

    /// `connect` that waits at most `timeout` for a server that does not
    /// take the connection (a pipe has only the instances its server made;
    /// without a free one the wait ends in `ErrorKind::TimedOut`). A Unix
    /// socket queues the connection at once, so `timeout` has no effect there.
    pub fn connect_within(&self, timeout: Duration) -> io::Result<Stream> {
        let stream = platform::dial(self, timeout)?;
        platform::verify(&stream)?;
        Ok(stream)
    }

    /// Starts listening. A leftover socket file nobody listens on is
    /// replaced; a live endpoint is `InUse`. The probe, the removal and the
    /// bind happen under a lock file, so two instances never replace each
    /// other's socket. The socket file is removed by `release`, not by
    /// dropping the listener.
    pub fn listen(&self) -> Result<(Listener, Claim), BindError> {
        platform::prepare(&self.path)?;
        let _lock = platform::lock(&self.path)?;
        let listener = match self.create() {
            Ok(listener) => listener,
            Err(error) => self.recover(error)?,
        };
        Ok((listener, Claim(platform::identity(&self.path))))
    }

    fn create(&self) -> io::Result<Listener> {
        let options = ListenerOptions::new()
            .name(self.name()?)
            .reclaim_name(false);
        platform::restrict(options)?.create_sync()
    }

    fn recover(&self, error: io::Error) -> Result<Listener, BindError> {
        // A server too busy to take the connection is still a live one.
        match self.connect() {
            Ok(_) => return Err(BindError::InUse),
            Err(busy) if busy.kind() == io::ErrorKind::TimedOut => return Err(BindError::InUse),
            Err(_) => {}
        }
        if error.kind() == io::ErrorKind::AddrInUse && platform::remove_stale(&self.path)? {
            return self.create().map_err(BindError::Io);
        }
        Err(BindError::Io(error))
    }

    /// Removes what `listen` created, and only that: a socket another
    /// instance bound after ours was removed stays. A pipe goes away with
    /// its listener.
    pub fn release(&self, claim: &Claim) {
        let _lock = platform::lock(&self.path);
        platform::remove(&self.path, &claim.0);
    }
}

/// What `listen` bound, so that `release` removes that and nothing else.
#[derive(Debug)]
pub struct Claim(platform::Identity);

/// Makes a blocked read or write on `stream` return, from another thread.
/// Reads then end or fail; I/O started afterwards may block again, so this
/// is repeated until the thread has stopped.
pub fn interrupt(stream: &Stream) {
    platform::interrupt(stream);
}

/// The names of the live endpoints, sorted. An endpoint that does not answer
/// within `PROBE_TIMEOUT` is left out.
pub fn list() -> io::Result<Vec<String>> {
    let mut names = platform::list()?;
    names.sort();
    Ok(names)
}

/// `list` for the socket files in `dir`.
#[cfg(all(unix, test))]
pub fn list_in(dir: &std::path::Path) -> io::Result<Vec<String>> {
    let mut names = platform::list_in(dir)?;
    names.sort();
    Ok(names)
}

#[cfg(unix)]
mod platform {
    use std::fs::{DirBuilder, File, OpenOptions, Permissions};
    use std::io;
    use std::os::fd::{AsFd, AsRawFd};
    use std::os::unix::fs::{
        DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt,
    };
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use interprocess::local_socket::traits::Stream as _;
    use interprocess::local_socket::{ListenerOptions, Stream};

    use super::{valid_name, Endpoint, PROBE_TIMEOUT};

    const SUFFIX: &str = ".sock";

    fn uid() -> u32 {
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        unsafe { libc::geteuid() }
    }

    /// `$XDG_RUNTIME_DIR/rs-term`, else `/tmp/rs-term-<uid>`.
    fn directory() -> PathBuf {
        match std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) {
            Some(dir) if dir.is_absolute() => dir.join("rs-term"),
            _ => PathBuf::from(format!("/tmp/rs-term-{}", uid())),
        }
    }

    pub fn path_of(name: &str) -> PathBuf {
        directory().join(format!("{name}{SUFFIX}"))
    }

    /// Makes sure the directory of `path` exists, is ours and is private.
    pub fn prepare(path: &Path) -> io::Result<()> {
        let Some(dir) = path.parent() else {
            return Ok(());
        };
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        let meta = std::fs::symlink_metadata(dir)?;
        let other = |text: &str| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} {text}", dir.display()),
            )
        };
        if !meta.is_dir() {
            return Err(other("is not a directory"));
        }
        if meta.uid() != uid() {
            return Err(other("belongs to another user"));
        }
        if meta.mode() & 0o077 != 0 {
            std::fs::set_permissions(dir, Permissions::from_mode(0o700))?;
        }
        Ok(())
    }

    pub fn restrict(options: ListenerOptions<'_>) -> io::Result<ListenerOptions<'_>> {
        Ok(options)
    }

    /// Deletes a socket file nobody listens on. False when `path` is not a
    /// socket (it is not ours to delete).
    pub fn remove_stale(path: &Path) -> io::Result<bool> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_socket() => {
                std::fs::remove_file(path)?;
                Ok(true)
            }
            Ok(_) => Ok(false),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
            Err(error) => Err(error),
        }
    }

    /// Takes the lock file of `path` (`NAME.lock` next to `NAME.sock`) until
    /// the returned file is dropped.
    pub fn lock(path: &Path) -> io::Result<Option<File>> {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path.with_extension("lock"))?;
        file.lock()?;
        Ok(Some(file))
    }

    /// The device and inode of the socket file at `path`.
    pub type Identity = Option<(u64, u64)>;

    pub fn identity(path: &Path) -> Identity {
        let meta = std::fs::symlink_metadata(path).ok()?;
        Some((meta.dev(), meta.ino()))
    }

    /// Removes the file at `path` when it is the one `claim` names.
    pub fn remove(path: &Path, claim: &Identity) {
        if claim.is_some() && identity(path) == *claim {
            let _ = std::fs::remove_file(path);
        }
    }

    /// A Unix socket connect does not wait for the server, so `_timeout` is
    /// unused.
    pub fn dial(endpoint: &Endpoint, _timeout: Duration) -> io::Result<Stream> {
        Stream::connect(endpoint.name()?)
    }

    pub fn verify(_stream: &Stream) -> io::Result<()> {
        Ok(())
    }

    pub fn interrupt(stream: &Stream) {
        let Stream::UdSocket(socket) = stream;
        // SAFETY: the descriptor is open for as long as `stream` is borrowed.
        unsafe { libc::shutdown(socket.as_fd().as_raw_fd(), libc::SHUT_RDWR) };
    }

    pub fn list() -> io::Result<Vec<String>> {
        list_in(&directory())
    }

    /// The live endpoints among the socket files in `dir`.
    pub fn list_in(dir: &Path) -> io::Result<Vec<String>> {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut names = Vec::new();
        for entry in entries.flatten() {
            let file = entry.file_name();
            let Some(name) = file.to_str().and_then(|file| file.strip_suffix(SUFFIX)) else {
                continue;
            };
            if valid_name(name)
                && Endpoint::at(entry.path())
                    .connect_within(PROBE_TIMEOUT)
                    .is_ok()
            {
                names.push(name.to_string());
            }
        }
        Ok(names)
    }
}

#[cfg(windows)]
mod platform {
    use std::io;
    use std::os::windows::io::{AsHandle, AsRawHandle};
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use interprocess::local_socket::traits::StreamCommon;
    use interprocess::local_socket::{ListenerOptions, Stream};
    use interprocess::os::windows::local_socket::ListenerOptionsExt;
    use interprocess::os::windows::named_pipe::local_socket::Stream as PipeSocket;
    use interprocess::os::windows::named_pipe::{pipe_mode, DuplexPipeStream};
    use interprocess::os::windows::security_descriptor::SecurityDescriptor;
    use interprocess::ConnectWaitMode;
    use widestring::U16CString;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        EqualSid, GetTokenInformation, TokenUser, PSID, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_sys::Win32::System::IO::CancelIoEx;

    use super::{valid_name, Endpoint, PROBE_TIMEOUT};

    const PREFIX: &str = "rs-term-";
    const PIPES: &str = r"\\.\pipe\";
    /// Full access for the owner of the pipe, nothing for anyone else.
    const OWNER_ONLY: &str = "D:P(A;;GA;;;OW)";

    pub fn path_of(name: &str) -> PathBuf {
        PathBuf::from(format!("{PIPES}{PREFIX}{name}"))
    }

    pub fn prepare(_path: &Path) -> io::Result<()> {
        Ok(())
    }

    pub fn restrict(options: ListenerOptions<'_>) -> io::Result<ListenerOptions<'_>> {
        let text = U16CString::from_str(OWNER_ONLY)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        Ok(options.security_descriptor(SecurityDescriptor::deserialize(&text)?))
    }

    /// A pipe has no file that can go stale.
    pub fn remove_stale(_path: &Path) -> io::Result<bool> {
        Ok(false)
    }

    /// A pipe needs no lock: creating one is atomic.
    pub fn lock(_path: &Path) -> io::Result<Option<std::fs::File>> {
        Ok(None)
    }

    /// A pipe disappears with its last handle, so there is nothing to tell
    /// apart.
    #[derive(Debug)]
    pub struct Identity;

    pub fn identity(_path: &Path) -> Identity {
        Identity
    }

    pub fn remove(_path: &Path, _claim: &Identity) {}

    pub fn interrupt(stream: &Stream) {
        let Stream::NamedPipe(pipe) = stream;
        let handle = pipe.as_handle().as_raw_handle();
        // SAFETY: the handle is open for as long as `stream` is borrowed; a
        // null `OVERLAPPED` cancels every request on it.
        unsafe { CancelIoEx(handle, std::ptr::null()) };
    }

    /// Opens the pipe without the unbounded wait of `Stream::connect`: when
    /// no instance is free, `WaitNamedPipeW` waits up to `timeout` in total
    /// and the connect then fails with `ErrorKind::TimedOut`.
    pub fn dial(endpoint: &Endpoint, timeout: Duration) -> io::Result<Stream> {
        let pipe = DuplexPipeStream::<pipe_mode::Bytes>::connect_by_path_with_wait_mode(
            endpoint.path.as_path(),
            ConnectWaitMode::Timeout(timeout),
        )?;
        Ok(Stream::from(PipeSocket::from(pipe)))
    }

    /// Refuses a pipe whose server process runs as another user, so a pipe
    /// another user created under this name never gets a request.
    pub fn verify(stream: &Stream) -> io::Result<()> {
        let pid = stream.peer_creds()?.pid().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "The pipe server is unknown",
            )
        })?;
        // SAFETY: plain calls; the handle is closed by `Handle`.
        let server = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if server.is_null() {
            return Err(io::Error::last_os_error());
        }
        let server = Handle(server);
        let theirs = user_of(server.0)?;
        // SAFETY: the pseudo handle of this process needs no closing.
        let ours = user_of(unsafe { GetCurrentProcess() })?;
        // SAFETY: both buffers hold a `TOKEN_USER` whose SID points into them.
        let same = unsafe { EqualSid(sid_of(&theirs), sid_of(&ours)) } != 0;
        if same {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "The pipe server runs as another user",
            ))
        }
    }

    struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: the handle is owned and closed once.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// The `TOKEN_USER` of the process, in a buffer aligned for it.
    fn user_of(process: HANDLE) -> io::Result<Vec<u64>> {
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: `token` is a valid out pointer.
        if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = Handle(token);
        let mut len = 0u32;
        // SAFETY: with no buffer this only reports the size needed.
        unsafe { GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &mut len) };
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buffer = vec![0u64; (len as usize).div_ceil(8)];
        // SAFETY: the buffer is at least `len` bytes.
        let read = unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                len,
                &mut len,
            )
        };
        if read == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(buffer)
    }

    fn sid_of(buffer: &[u64]) -> PSID {
        // SAFETY: `user_of` filled the buffer with a `TOKEN_USER`.
        unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }

    pub fn list() -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in std::fs::read_dir(PIPES)?.flatten() {
            let file = entry.file_name();
            let Some(name) = file.to_str().and_then(|file| file.strip_prefix(PREFIX)) else {
                continue;
            };
            if valid_name(name)
                && Endpoint::named(name).is_ok_and(|e| e.connect_within(PROBE_TIMEOUT).is_ok())
            {
                names.push(name.to_string());
            }
        }
        Ok(names)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_one_to_sixty_four_safe_characters() {
        for name in ["a", "bench1", "My-Port_2.x", "..", &"a".repeat(64)] {
            assert!(valid_name(name), "{name}");
        }
        for name in [
            "",
            "a b",
            "a/b",
            "a\\b",
            "a:b",
            "日本",
            "a\n",
            &"a".repeat(65),
        ] {
            assert!(!valid_name(name), "{name:?}");
        }
        assert!(Endpoint::named("bad name").is_err());
        assert!(Endpoint::named("good-name").is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn the_endpoint_path_is_the_name_in_a_private_directory() {
        let path = Endpoint::named("bench1").unwrap().path().to_path_buf();
        assert_eq!(path.file_name().unwrap(), "bench1.sock");
        let dir = path.parent().unwrap().to_string_lossy().into_owned();
        assert!(
            dir.ends_with("/rs-term") || dir.contains("/rs-term-"),
            "{dir}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn the_endpoint_path_is_a_pipe() {
        let path = Endpoint::named("bench1").unwrap().path().to_path_buf();
        assert_eq!(path, PathBuf::from(r"\\.\pipe\rs-term-bench1"));
    }

    /// A pipe whose server accepts, as `Host` does: each connection gets a
    /// new instance, so the next client finds one free.
    #[cfg(windows)]
    #[test]
    fn a_pipe_served_by_this_user_connects_and_is_listed() {
        let name = format!("owner-check-{}", std::process::id());
        let endpoint = Endpoint::named(&name).unwrap();
        let host = crate::control::Host::start(endpoint.clone()).unwrap();
        drop(endpoint.connect().unwrap());
        assert!(list().unwrap().contains(&name));
        drop(host);
    }

    /// A pipe nobody accepts from has one instance, and a client holds it.
    #[cfg(windows)]
    #[test]
    fn a_busy_pipe_fails_to_connect_in_time_and_is_not_listed() {
        use std::time::Instant;

        let name = format!("busy-check-{}", std::process::id());
        let endpoint = Endpoint::named(&name).unwrap();
        let (_listener, claim) = endpoint.listen().unwrap();
        let _taken = endpoint.connect().unwrap();

        let started = Instant::now();
        let error = endpoint
            .connect_within(Duration::from_millis(100))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut, "{error}");
        assert!(started.elapsed() < Duration::from_secs(5));

        // Each other `rs-term-*` pipe on the machine may take a probe too.
        let started = Instant::now();
        assert!(!list().unwrap().contains(&name));
        assert!(started.elapsed() < Duration::from_secs(30));
        endpoint.release(&claim);
    }
}
