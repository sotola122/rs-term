//! The master side of a pseudo-terminal: the way a test plays the fake serial
//! device and the way it hosts rs-term's own terminal.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::Duration;

/// A pty master. Every descriptor is close-on-exec, so a process another test
/// thread spawns never inherits one and never keeps a device alive or busy.
pub struct Master {
    fd: OwnedFd,
    slave: PathBuf,
}

impl Master {
    pub fn open() -> Self {
        // SAFETY: plain libc calls on a descriptor this function owns.
        unsafe {
            let raw = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC);
            assert!(raw >= 0, "posix_openpt: {}", io::Error::last_os_error());
            let fd = OwnedFd::from_raw_fd(raw);
            assert_eq!(libc::grantpt(raw), 0, "grantpt");
            assert_eq!(libc::unlockpt(raw), 0, "unlockpt");
            let mut name = [0 as libc::c_char; 128];
            assert_eq!(libc::ptsname_r(raw, name.as_mut_ptr(), name.len()), 0);
            let flags = libc::fcntl(raw, libc::F_GETFL);
            assert_eq!(libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK), 0);
            let slave = std::ffi::CStr::from_ptr(name.as_ptr())
                .to_string_lossy()
                .into_owned();
            Self {
                fd,
                slave: PathBuf::from(slave),
            }
        }
    }

    /// The path of the slave side (`/dev/pts/N`). It exists while the master
    /// is open and disappears when the master is dropped.
    pub fn slave_path(&self) -> &Path {
        &self.slave
    }

    /// Opens the slave side, as another program that holds the port would.
    /// The kernel can refuse the open while the previous holder is still
    /// closing it, so a refusal is retried for a moment.
    pub fn open_slave(&self) -> File {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let opened = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NOCTTY)
                .open(&self.slave);
            match opened {
                Ok(file) => return file,
                Err(error) if std::time::Instant::now() >= deadline => {
                    panic!("open {}: {error}", self.slave.display())
                }
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    }

    pub fn set_window_size(&self, columns: u16, rows: u16) {
        let size = libc::winsize {
            ws_row: rows,
            ws_col: columns,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: `size` outlives the call.
        let rc = unsafe { libc::ioctl(self.fd.as_raw_fd(), libc::TIOCSWINSZ as _, &size) };
        assert_eq!(rc, 0, "TIOCSWINSZ");
    }

    /// Writes all of `bytes` to the master (the slave's input).
    pub fn write_all(&self, bytes: &[u8]) {
        let mut rest = bytes;
        while !rest.is_empty() {
            // SAFETY: `rest` is a valid buffer of its length.
            let written =
                unsafe { libc::write(self.fd.as_raw_fd(), rest.as_ptr().cast(), rest.len()) };
            if written >= 0 {
                rest = &rest[written as usize..];
                continue;
            }
            let error = io::Error::last_os_error();
            match error.kind() {
                io::ErrorKind::WouldBlock => {
                    self.poll(libc::POLLOUT, Duration::from_millis(10));
                }
                io::ErrorKind::Interrupted => {}
                _ => panic!("write to the pty master: {error}"),
            }
        }
    }

    /// Appends what the slave side wrote to `out`, waiting up to `wait` for
    /// the first bytes. True when something arrived. A slave nobody holds
    /// open reads as nothing (the kernel reports it as a hang-up).
    pub fn read_into(&self, out: &mut Vec<u8>, wait: Duration) -> bool {
        let readable = self.poll(libc::POLLIN, wait);
        let mut got = false;
        let mut buf = [0u8; 8192];
        loop {
            // SAFETY: `buf` is a valid buffer of its length.
            let read =
                unsafe { libc::read(self.fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if read > 0 {
                out.extend_from_slice(&buf[..read as usize]);
                got = true;
                continue;
            }
            if read < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if !got && readable {
            // Hung up with nothing to read: `poll` would return at once on
            // every call, so sleep instead of spinning.
            std::thread::sleep(wait.min(Duration::from_millis(5)));
        }
        got
    }

    /// Waits up to `wait` for `events`. True when the descriptor is ready or
    /// hung up.
    fn poll(&self, events: libc::c_short, wait: Duration) -> bool {
        let mut pollfd = libc::pollfd {
            fd: self.fd.as_raw_fd(),
            events,
            revents: 0,
        };
        let millis = wait.as_millis().min(i32::MAX as u128) as i32;
        // SAFETY: one valid `pollfd`.
        let rc = unsafe { libc::poll(&mut pollfd, 1, millis) };
        rc > 0
    }
}

/// Starts `command` with its three standard streams on `master`'s slave side,
/// as the leader of a new session whose controlling terminal is that pty.
pub fn spawn_on(command: &mut Command, master: &Master) -> Child {
    let slave = master.open_slave();
    command
        .stdin(slave.try_clone().expect("dup the slave"))
        .stdout(slave.try_clone().expect("dup the slave"))
        .stderr(slave);
    // SAFETY: only async-signal-safe calls (`setsid`, `ioctl`) run between
    // fork and exec.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.spawn().expect("spawn rs-term in the pty")
}
