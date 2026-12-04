//! Tests of what the app does around the port: resizing, draining the
//! serial events and reopening a port that was lost.
//!
//! The reopen tests drive a real pty through the real open thread (the only
//! port the app can open without a seam in the core). They are Linux-only.

use ratatui::backend::TestBackend;
use ratatui::Terminal;

use super::*;

/// An app with no port and no dialog open.
fn idle_app() -> App {
    let mut app = App::with_settings(Cli::default(), Settings::default(), None);
    app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.modal.is_none());
    app
}

/// The text of every row of a `width` x `height` frame.
fn drawn_rows(app: &App, width: u16, height: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            crate::view::draw(frame, app);
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
        .collect()
}

#[test]
fn a_resize_gives_the_session_every_row_but_the_status_row() {
    let mut app = idle_app();
    app.on_resize(100, 30);
    let snapshot = app.snapshot();
    assert_eq!((snapshot.columns, snapshot.rows), (100, 29));
    assert_eq!(app.size, (100, 30));

    app.on_resize(40, 10);
    let snapshot = app.snapshot();
    assert_eq!((snapshot.columns, snapshot.rows), (40, 9));
}

#[test]
fn a_resize_keeps_the_status_row_below_the_terminal_rows() {
    let mut app = idle_app();
    app.on_resize(40, 6);
    // More lines than rows, so the grid is full up to its last row.
    app.session
        .apply_rx(b"a\r\nb\r\nc\r\nd\r\ne\r\nf\r\ng\r\nh");
    let rows = drawn_rows(&app, 40, 6);
    assert!(rows[5].contains("no port"), "status row: {:?}", rows[5]);
    assert!(
        rows[..5].iter().all(|row| !row.contains("no port")),
        "the status text leaked into the terminal rows: {rows:?}"
    );
    assert!(rows[4].starts_with('h'), "last terminal row: {:?}", rows[4]);
}

#[test]
fn a_resize_never_leaves_the_session_without_a_row_or_two_columns() {
    let mut app = idle_app();
    app.on_resize(20, 1);
    let snapshot = app.snapshot();
    assert_eq!((snapshot.columns, snapshot.rows), (20, 1));
    assert_eq!(app.size, (20, 1));

    // The grid keeps two columns so a wide character always fits; the view
    // clips it to the pane.
    app.on_resize(0, 0);
    let snapshot = app.snapshot();
    assert_eq!((snapshot.columns, snapshot.rows), (2, 1));
    assert_eq!(app.size, (1, 1));
}

#[cfg(target_os = "linux")]
mod pty {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::fs::symlink;
    use std::thread;

    use rs_term_core::{Link, ReconnectPolicy, Severity};

    use super::super::*;
    use crate::status::{status_line, LinkState};

    /// The master side of a pty. The slave stays reachable by `path` while
    /// the master is open and disappears when it is dropped, which is what
    /// the app sees as a port that was unplugged.
    struct Pty {
        master: OwnedFd,
        path: PathBuf,
    }

    fn open_pty() -> Pty {
        let mut master = 0;
        let mut slave = 0;
        let mut name = [0 as libc::c_char; 128];
        let rc = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                name.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        assert_eq!(rc, 0, "openpty");
        let master = unsafe { OwnedFd::from_raw_fd(master) };
        drop(unsafe { OwnedFd::from_raw_fd(slave) });
        let path = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        Pty {
            master,
            path: PathBuf::from(path),
        }
    }

    impl Pty {
        /// Bytes the device sends to the app.
        fn send(&self, bytes: &[u8]) {
            let written =
                unsafe { libc::write(self.master.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) };
            assert_eq!(written, bytes.len() as isize, "write to the pty master");
        }
    }

    /// A directory with the `tty` symlink the app opens, so that the device
    /// behind the name can be swapped like a re-plugged adapter.
    struct Symlink {
        dir: PathBuf,
        name: PathBuf,
    }

    impl Symlink {
        fn new(label: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("rs-term-flow-{label}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let name = dir.join("tty");
            Self { dir, name }
        }

        fn point_at(&self, pty: &Pty) {
            self.unplug();
            symlink(&pty.path, &self.name).unwrap();
        }

        fn unplug(&self) {
            let _ = std::fs::remove_file(&self.name);
        }

        fn text(&self) -> String {
            self.name.display().to_string()
        }
    }

    impl Drop for Symlink {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Call `drain_serial` until `done` holds; fail after five seconds.
    fn drain_until(app: &mut App, what: &str, done: impl Fn(&App) -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut reported = false;
        while !done(app) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            reported |= app.drain_serial();
            thread::sleep(Duration::from_millis(1));
        }
        reported
    }

    fn is_open(app: &App) -> bool {
        matches!(app.session.link(), Link::Open { .. })
    }

    /// An app that opened `link` with auto-reconnect on. The long interval
    /// keeps a lost port waiting until the test says otherwise.
    fn connected_app(link: &Symlink) -> App {
        let mut settings = Settings::default();
        settings.serial.reconnect = true;
        settings.serial.reconnect_interval_ms = 60_000;
        let cli = Cli {
            port: Some(link.text()),
            ..Cli::default()
        };
        let mut app = App::with_settings(cli, settings, None);
        drain_until(&mut app, "the port to open", is_open);
        app
    }

    #[test]
    fn drain_serial_reports_data_and_is_quiet_when_idle() {
        let device = open_pty();
        let link = Symlink::new("drain");
        link.point_at(&device);
        let mut app = connected_app(&link);
        for _ in 0..3 {
            assert!(!app.drain_serial(), "nothing arrived");
        }

        device.send(b"hello");
        let reported = drain_until(&mut app, "the data", |app| app.session.rx_bytes() == 5);
        assert!(reported, "the drain that took the data said so");
        assert!(!app.drain_serial(), "idle again");
        app.shutdown();
    }

    #[test]
    fn a_lost_port_waits_with_a_tilde_and_reopens_through_the_open_thread() {
        let first = open_pty();
        let second = open_pty();
        let link = Symlink::new("reopen");
        link.point_at(&first);
        let mut app = connected_app(&link);

        // The adapter is unplugged: its device name is gone and the master
        // side hangs up.
        link.unplug();
        drop(first);
        let reported = drain_until(&mut app, "the loss", |app| {
            matches!(app.session.link(), Link::Waiting { .. })
        });
        assert!(reported, "the drain that saw the loss said so");

        let (severity, text) = app.status_view().message.expect("the loss is reported");
        assert_eq!(severity, Severity::Error);
        assert!(text.contains("lost"), "{text}");
        app.session.clear_note();
        let view = app.status_view();
        assert_eq!(view.link, LinkState::Waiting);
        assert_eq!(
            view.message,
            Some((Severity::Info, format!("Waiting for {}", link.text())))
        );
        assert_eq!(status_line(&view, 80).spans[0].content, "~");

        // While the device is missing the app keeps waiting and opens nothing.
        for _ in 0..5 {
            assert!(!app.drain_serial());
            assert!(app.opening.is_none());
            thread::sleep(Duration::from_millis(1));
        }
        assert!(matches!(app.session.link(), Link::Waiting { .. }));

        // The device is back. The core takes its clock from the system, so
        // the retry is made due by restarting the wait with no interval.
        link.point_at(&second);
        let policy = app.session.reconnect_policy();
        app.session.set_reconnect(ReconnectPolicy {
            enabled: false,
            ..policy
        });
        app.session.set_reconnect(ReconnectPolicy {
            enabled: true,
            interval: Duration::ZERO,
        });
        app.drain_serial();
        assert!(app.opening.is_some(), "the open runs on its own thread");
        assert!(matches!(app.session.link(), Link::Opening { .. }));

        drain_until(&mut app, "the port to open again", is_open);
        assert!(app.opening.is_none());
        let view = app.status_view();
        assert_eq!(view.link, LinkState::Open);
        assert_ne!(status_line(&view, 80).spans[0].content, "~");

        let before = app.session.rx_bytes();
        second.send(b"back");
        drain_until(&mut app, "data from the reopened port", |app| {
            app.session.rx_bytes() == before + 4
        });
        app.shutdown();
    }
}
