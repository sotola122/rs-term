//! A throwaway home for one test (settings file, control sockets, the port
//! symlink), a fake serial device, and the running rs-term in its pty.

use std::fs;
use std::os::unix::fs::{symlink, DirBuilderExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use super::pty::{spawn_on, Master};
use super::screen::Screen;

/// How long the tests give rs-term for anything that must happen.
pub const PATIENCE: Duration = Duration::from_secs(8);

/// The timing every test starts from: the port is looked at again every
/// 100 ms, and a released port needs one second of quiet before it reopens.
pub const RELEASE_SETTLE: Duration = Duration::from_millis(1000);
const BASE_CONFIG: &str = "[serial]\nreconnect_interval_ms = 100\nrelease_settle_ms = 1000\n";

/// A directory removed again when dropped. The name is unique per process
/// and call, so tests running side by side never share one.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(label: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rt-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        Self(dir)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The fake serial device: the master side of a pty. It sees what rs-term
/// writes to the port and writes what the device would send.
pub struct Device {
    master: Master,
    received: Vec<u8>,
}

impl Device {
    pub fn new() -> Self {
        Self {
            master: Master::open(),
            received: Vec::new(),
        }
    }

    pub fn slave_path(&self) -> &Path {
        self.master.slave_path()
    }

    /// Another program that has the port open.
    pub fn open_slave(&self) -> fs::File {
        self.master.open_slave()
    }

    pub fn write(&self, bytes: &[u8]) {
        self.master.write_all(bytes);
    }

    /// Reads what rs-term sent, waiting up to `wait` for the first bytes.
    pub fn collect(&mut self, wait: Duration) -> bool {
        self.master.read_into(&mut self.received, wait)
    }

    /// Everything received so far and not yet taken.
    pub fn received(&self) -> &[u8] {
        &self.received
    }

    pub fn take(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.received)
    }
}

/// One test's home: settings file, runtime directory and port symlink.
pub struct Rig {
    dir: TempDir,
}

impl Rig {
    pub fn new(label: &str) -> Self {
        let rig = Self {
            dir: TempDir::new(label),
        };
        fs::DirBuilder::new()
            .mode(0o700)
            .create(rig.runtime_dir())
            .unwrap();
        fs::write(rig.config(), BASE_CONFIG).unwrap();
        rig
    }

    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    pub fn config(&self) -> PathBuf {
        self.dir().join("settings.toml")
    }

    pub fn runtime_dir(&self) -> PathBuf {
        self.dir().join("run")
    }

    /// The port name given to rs-term: a symlink the test points at a device
    /// or removes, like a USB adapter that is plugged and unplugged.
    pub fn port(&self) -> PathBuf {
        self.dir().join("tty")
    }

    pub fn plug(&self, device: &Device) {
        self.unplug();
        symlink(device.slave_path(), self.port()).unwrap();
    }

    pub fn unplug(&self) {
        let _ = fs::remove_file(self.port());
    }

    /// Starts rs-term on the port in a pty of 120 x 30 cells, with the
    /// settings file, the home and the runtime directory of this rig.
    pub fn spawn(&self, args: &[&str]) -> Instance {
        let master = Master::open();
        let mut command = Command::new(env!("CARGO_BIN_EXE_rs-term"));
        command
            .arg(self.port())
            .arg("--config")
            .arg(self.config())
            .args(args);
        self.environment(&mut command);
        let screen = Screen::new(master);
        let child = spawn_on(&mut command, screen.master());
        Instance {
            child: Some(child),
            screen,
            runtime_dir: self.runtime_dir(),
            home: self.dir().to_path_buf(),
        }
    }

    fn environment(&self, command: &mut Command) {
        command
            .env_clear()
            .env("HOME", self.dir())
            .env("XDG_CONFIG_HOME", self.dir().join("config"))
            .env("XDG_DATA_HOME", self.dir().join("data"))
            .env("XDG_STATE_HOME", self.dir().join("state"))
            .env("XDG_RUNTIME_DIR", self.runtime_dir())
            .env("TERM", "xterm-256color")
            .env("RUST_BACKTRACE", "1");
    }
}

/// A running rs-term and the terminal it draws in.
pub struct Instance {
    child: Option<Child>,
    pub screen: Screen,
    runtime_dir: PathBuf,
    home: PathBuf,
}

impl Instance {
    pub fn pid(&self) -> u32 {
        self.child.as_ref().expect("rs-term has exited").id()
    }

    /// Waits for the link symbol at the start of the status row.
    pub fn wait_link(&mut self, symbol: char) {
        self.screen
            .wait_until(&format!("link symbol {symbol:?}"), PATIENCE, |screen| {
                screen.status().starts_with(symbol)
            });
    }

    /// Pumps rs-term's terminal and the device until the device has received
    /// `needle`.
    pub fn wait_device_gets(&mut self, device: &mut Device, needle: &[u8]) {
        let deadline = Instant::now() + PATIENCE;
        while !contains(device.received(), needle) {
            assert!(
                Instant::now() < deadline,
                "the device did not receive {:?}; it got {:?}\n--- screen ---\n{}\n--- end ---",
                String::from_utf8_lossy(needle),
                String::from_utf8_lossy(device.received()),
                self.screen.text()
            );
            device.collect(Duration::from_millis(10));
            self.screen.pump(Duration::ZERO);
        }
    }

    /// Runs `rs-term ctl NAME ARGS...` against this instance's runtime
    /// directory.
    pub fn spawn_ctl(&self, args: &[&str]) -> Child {
        Command::new(env!("CARGO_BIN_EXE_rs-term"))
            .arg("ctl")
            .args(args)
            .env_clear()
            .env("HOME", &self.home)
            .env("XDG_RUNTIME_DIR", &self.runtime_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn rs-term ctl")
    }

    /// Waits for a `ctl` child while the terminal keeps being read, calling
    /// `tick` on every turn.
    pub fn finish_ctl(&mut self, mut ctl: Child, mut tick: impl FnMut(&mut Self)) -> Output {
        let deadline = Instant::now() + PATIENCE;
        loop {
            if ctl.try_wait().unwrap().is_some() {
                return ctl.wait_with_output().unwrap();
            }
            if Instant::now() >= deadline {
                let _ = ctl.kill();
                let _ = ctl.wait();
                panic!("rs-term ctl did not finish\n{}", self.screen.text());
            }
            tick(self);
            self.screen.pump(Duration::from_millis(10));
        }
    }

    pub fn ctl(&mut self, args: &[&str]) -> Output {
        let ctl = self.spawn_ctl(args);
        self.finish_ctl(ctl, |_| {})
    }

    pub fn signal(&self, signal: libc::c_int) {
        // SAFETY: plain `kill` on the child this instance owns.
        let rc = unsafe { libc::kill(self.pid() as libc::pid_t, signal) };
        assert_eq!(rc, 0, "kill");
    }

    /// Waits for rs-term to exit, reads what it still wrote, and returns the
    /// exit status.
    pub fn wait_exit(&mut self) -> ExitStatus {
        let deadline = Instant::now() + PATIENCE;
        let status = loop {
            let child = self.child.as_mut().expect("rs-term has exited");
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "rs-term did not exit\n--- screen ---\n{}\n--- end ---",
                self.screen.text()
            );
            self.screen.pump(Duration::from_millis(10));
        };
        self.child = None;
        while self.screen.pump(Duration::from_millis(20)) {}
        status
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

pub fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}
