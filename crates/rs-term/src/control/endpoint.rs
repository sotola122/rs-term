//! Where a control endpoint lives and how to bind, reach and list it: a
//! Unix domain socket on Unix, a named pipe on Windows.

use std::fmt;
use std::io;
use std::path::PathBuf;

use interprocess::local_socket::traits::Stream as _;
use interprocess::local_socket::{
    GenericFilePath, Listener, ListenerOptions, Name, Stream, ToFsName,
};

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

    pub fn connect(&self) -> io::Result<Stream> {
        Stream::connect(self.name()?)
    }

    /// Starts listening. A leftover socket file nobody listens on is
    /// replaced; a live endpoint is `InUse`. The socket file is removed by
    /// `remove`, not by dropping the listener.
    pub fn listen(&self) -> Result<Listener, BindError> {
        platform::prepare(&self.path)?;
        match self.create() {
            Ok(listener) => Ok(listener),
            Err(error) => self.recover(error),
        }
    }

    fn create(&self) -> io::Result<Listener> {
        let options = ListenerOptions::new()
            .name(self.name()?)
            .reclaim_name(false);
        platform::restrict(options)?.create_sync()
    }

    fn recover(&self, error: io::Error) -> Result<Listener, BindError> {
        if self.connect().is_ok() {
            return Err(BindError::InUse);
        }
        if error.kind() == io::ErrorKind::AddrInUse && platform::remove_stale(&self.path)? {
            return self.create().map_err(BindError::Io);
        }
        Err(BindError::Io(error))
    }

    /// Removes what `listen` created. A pipe goes away with its listener.
    pub fn remove(&self) {
        platform::remove(&self.path);
    }
}

/// The names of the live endpoints, sorted.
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
    use std::fs::{DirBuilder, Permissions};
    use std::io;
    use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
    use std::path::{Path, PathBuf};

    use interprocess::local_socket::ListenerOptions;

    use super::{valid_name, Endpoint};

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

    pub fn remove(path: &Path) {
        let _ = std::fs::remove_file(path);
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
            if valid_name(name) && Endpoint::at(entry.path()).connect().is_ok() {
                names.push(name.to_string());
            }
        }
        Ok(names)
    }
}

#[cfg(windows)]
mod platform {
    use std::io;
    use std::path::{Path, PathBuf};

    use interprocess::local_socket::ListenerOptions;
    use interprocess::os::windows::local_socket::ListenerOptionsExt;
    use interprocess::os::windows::security_descriptor::SecurityDescriptor;
    use widestring::U16CString;

    use super::valid_name;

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

    pub fn remove(_path: &Path) {}

    pub fn list() -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in std::fs::read_dir(PIPES)?.flatten() {
            let file = entry.file_name();
            let Some(name) = file.to_str().and_then(|file| file.strip_prefix(PREFIX)) else {
                continue;
            };
            if valid_name(name) {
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
}
