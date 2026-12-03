use std::sync::Arc;
use std::time::Instant;

#[cfg(windows)]
use super::errors::{is_access_denied, probe_access_denied};
use super::errors::{open_error_text, serial_error_text};
use super::worker::{spawn_with, ModemPoll, MODEM_POLL};
use super::*;
use crate::IoEvent;

struct DropFlag(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

impl PortIo for DropFlag {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::ErrorKind::TimedOut.into())
    }
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(buf.len())
    }
    fn apply(&mut self, _: &SerialParams) -> Result<(), PortError> {
        Ok(())
    }
    fn set_break(&mut self, _: bool) -> Result<(), PortError> {
        Ok(())
    }
}

#[derive(Default)]
struct LineLog(Vec<(&'static str, bool)>);

impl PortIo for LineLog {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::ErrorKind::TimedOut.into())
    }
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(buf.len())
    }
    fn apply(&mut self, _: &SerialParams) -> Result<(), PortError> {
        Ok(())
    }
    fn set_break(&mut self, _: bool) -> Result<(), PortError> {
        Ok(())
    }
    fn set_dtr(&mut self, on: bool) -> Result<(), PortError> {
        self.0.push(("dtr", on));
        Ok(())
    }
    fn set_rts(&mut self, on: bool) -> Result<(), PortError> {
        self.0.push(("rts", on));
        Ok(())
    }
}

#[test]
fn lines_default_to_low_and_follow_the_params() {
    let mut log = LineLog::default();
    apply_lines(&mut log, &SerialParams::default());
    assert_eq!(log.0, [("dtr", false), ("rts", false)]);
    let mut log = LineLog::default();
    let params = SerialParams {
        dtr: true,
        rts: true,
        ..SerialParams::default()
    };
    apply_lines(&mut log, &params);
    assert_eq!(log.0, [("dtr", true), ("rts", true)]);
}

#[test]
fn hardware_flow_control_leaves_rts_alone() {
    let mut log = LineLog::default();
    let params = SerialParams {
        dtr: true,
        rts: true,
        flow: Flow::RtsCts,
        ..SerialParams::default()
    };
    apply_lines(&mut log, &params);
    assert_eq!(log.0, [("dtr", true)]);
}

/// A port whose modem lines follow a script, one entry per read; once the
/// script is used up the port reports that it has no modem lines.
struct ScriptedLines(std::collections::VecDeque<ModemLines>);

impl PortIo for ScriptedLines {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::ErrorKind::TimedOut.into())
    }
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(buf.len())
    }
    fn apply(&mut self, _: &SerialParams) -> Result<(), PortError> {
        Ok(())
    }
    fn set_break(&mut self, _: bool) -> Result<(), PortError> {
        Ok(())
    }
    fn modem_lines(&mut self) -> Result<ModemLines, PortError> {
        self.0.pop_front().ok_or(PortError::Closed)
    }
}

fn lines(cts: bool, dsr: bool, cd: bool, ri: bool) -> ModemLines {
    ModemLines { cts, dsr, cd, ri }
}

#[test]
fn modem_poll_reports_only_changes() {
    let (a, b) = (
        lines(true, false, false, false),
        lines(true, true, false, false),
    );
    let mut port = ScriptedLines([a, a, b, b, a].into());
    let start = Instant::now();
    let mut poll = ModemPoll::new(start);
    let seen: Vec<_> = (0..5)
        .map(|step| poll.poll(start + MODEM_POLL * step, &mut port))
        .collect();
    assert_eq!(seen, [Some(a), None, Some(b), None, Some(a)]);
}

#[test]
fn modem_poll_reads_at_most_once_per_interval() {
    let (a, b) = (
        lines(false, false, false, true),
        lines(false, false, false, false),
    );
    let mut port = ScriptedLines([a, b].into());
    let start = Instant::now();
    let mut poll = ModemPoll::new(start);
    assert_eq!(poll.poll(start, &mut port), Some(a));
    assert_eq!(poll.poll(start + MODEM_POLL / 2, &mut port), None);
    assert_eq!(port.0.len(), 1, "no read before the interval has passed");
    assert_eq!(poll.poll(start + MODEM_POLL, &mut port), Some(b));
}

#[test]
fn modem_poll_stops_for_good_when_the_port_cannot_report() {
    let start = Instant::now();
    // The default `modem_lines` of a port without lines.
    let mut poll = ModemPoll::new(start);
    assert_eq!(poll.poll(start, &mut LineLog::default()), None);
    // A read that fails after a good one: no further reads, no event.
    let a = lines(true, true, true, true);
    let mut port = ScriptedLines([a].into());
    let mut poll = ModemPoll::new(start);
    assert_eq!(poll.poll(start, &mut port), Some(a));
    assert_eq!(poll.poll(start + MODEM_POLL, &mut port), None);
    port.0.push_back(a);
    assert_eq!(poll.poll(start + MODEM_POLL * 2, &mut port), None);
    assert_eq!(port.0.len(), 1);
}

#[test]
fn the_worker_sends_the_lines_once_after_open_and_on_change() {
    let (a, b) = (
        lines(true, false, false, false),
        lines(false, false, true, false),
    );
    let port = Box::new(ScriptedLines([a, a, b].into()));
    let (handle, mut channels) = spawn_with(port, 1, Arc::default(), |body| {
        std::thread::Builder::new().spawn(body)
    })
    .unwrap();
    let mut seen = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while seen.len() < 2 && Instant::now() < deadline {
        match channels.status.try_recv() {
            Ok(IoEvent::ModemLines(lines)) => seen.push(lines),
            Ok(other) => panic!("unexpected event {other:?}"),
            Err(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    let _ = handle.stop(2).join();
    assert_eq!(seen, [a, b], "the repeated state is not reported again");
}

#[test]
fn a_thread_that_cannot_start_is_an_error_and_closes_the_port() {
    let dropped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let port = Box::new(DropFlag(dropped.clone()));
    let result = spawn_with(port, 1, Arc::default(), |_body| {
        Err(io::Error::other("resource exhausted"))
    });
    let message = match result {
        Err(error) => error.to_string(),
        Ok(_) => panic!("the spawn must fail"),
    };
    assert!(
        message.contains("Cannot start the port thread"),
        "{message}"
    );
    assert!(message.contains("resource exhausted"), "{message}");
    assert!(dropped.load(std::sync::atomic::Ordering::SeqCst));
}

#[test]
fn frame_spellings_are_shared_and_case_insensitive() {
    assert_eq!(DataBits::parse("8"), Some(DataBits::Eight));
    assert_eq!(DataBits::parse("Five"), Some(DataBits::Five));
    assert_eq!(DataBits::parse("9"), None);
    assert_eq!(Parity::parse("E"), Some(Parity::Even));
    assert_eq!(Parity::parse("none"), Some(Parity::None));
    assert_eq!(Parity::parse("mark"), None);
    assert_eq!(parse_switch("ON"), Some(true));
    assert_eq!(parse_switch("off"), Some(false));
    assert_eq!(parse_switch("1"), None);
    assert_eq!(StopBits::parse("2"), Some(StopBits::Two));
    assert_eq!(StopBits::parse("three"), None);
    assert_eq!(Flow::parse("RTS/CTS"), Some(Flow::RtsCts));
    assert_eq!(Flow::parse("xonxoff"), Some(Flow::XonXoff));
    assert_eq!(Flow::parse("dtr"), None);
}

#[test]
fn busy_is_not_reported_as_missing() {
    let busy = serial_error_text(&serialport::ErrorKind::NoDevice, "Device or resource busy");
    assert!(busy.contains("busy"), "{busy}");
    assert!(!busy.contains("not found"), "{busy}");
    assert!(busy.contains("Device or resource busy"), "{busy}");

    let locked = serial_error_text(
        &serialport::ErrorKind::NoDevice,
        "Unable to acquire exclusive lock on serial port",
    );
    assert!(locked.contains("busy"), "{locked}");

    let missing = serial_error_text(&serialport::ErrorKind::NoDevice, "");
    assert!(missing.contains("not found"), "{missing}");
    assert!(!missing.contains("busy"), "{missing}");

    let resource = serial_error_text(&serialport::ErrorKind::Io(io::ErrorKind::ResourceBusy), "");
    assert!(resource.contains("busy"), "{resource}");
}

#[test]
fn access_denied_on_open_is_busy_not_missing() {
    // Windows: serialport reports ERROR_ACCESS_DENIED as NoDevice with
    // localized text, so the text must not matter.
    let text = open_error_text(
        &serialport::ErrorKind::NoDevice,
        "アクセスが拒否されました。",
        true,
    );
    assert!(text.contains("Port is busy"), "{text}");
    assert!(!text.contains("not found"), "{text}");
    assert!(text.contains("アクセスが拒否されました。"), "{text}");
    // A missing port (COM77) stays "not found".
    let missing = open_error_text(
        &serialport::ErrorKind::NoDevice,
        "指定されたファイルが見つかりません。",
        false,
    );
    assert!(missing.contains("not found"), "{missing}");
    assert!(!missing.contains("busy"), "{missing}");
}

#[cfg(windows)]
#[test]
fn access_denied_is_detected_by_code_not_text() {
    assert!(is_access_denied(&io::Error::from(
        io::ErrorKind::PermissionDenied
    )));
    assert!(!is_access_denied(&io::Error::from(io::ErrorKind::NotFound)));
    assert!(is_access_denied(&io::Error::from_raw_os_error(5)));
    assert!(!is_access_denied(&io::Error::from_raw_os_error(2)));
}

#[cfg(windows)]
#[test]
fn a_missing_windows_port_is_not_probed_as_busy() {
    assert!(!probe_access_denied("COM77"));
}

#[cfg(windows)]
#[test]
fn windows_cannot_tell_who_holds_a_port() {
    assert_eq!(port_in_use_by_other("COM77"), InUse::Unknown);
}

#[test]
fn a_listing_that_fails_or_misses_a_port_leaves_it_unknown_not_missing() {
    use super::inuse::{presence_in_listing, Presence};
    let listing = |names: &[&str]| Some(names.iter().map(|name| name.to_string()).collect());
    assert_eq!(
        presence_in_listing("COM3", || listing(&["COM1", "com3"])),
        Presence::Present
    );
    assert_eq!(
        presence_in_listing(r"\\.\COM12", || listing(&["COM12"])),
        Presence::Present
    );
    assert_eq!(
        presence_in_listing("COM3", || listing(&["COM1"])),
        Presence::Unknown
    );
    assert_eq!(presence_in_listing("COM3", || None), Presence::Unknown);
}

#[test]
fn only_a_missing_or_held_device_is_not_ready_and_an_unknown_one_is_tried() {
    use super::inuse::{readiness, Presence, Readiness};
    assert_eq!(readiness(Presence::Present, InUse::Free), Readiness::Ready);
    assert_eq!(
        readiness(Presence::Present, InUse::Unknown),
        Readiness::Ready
    );
    assert_eq!(
        readiness(Presence::Present, InUse::Busy),
        Readiness::NotReady
    );
    assert_eq!(
        readiness(Presence::Missing, InUse::Free),
        Readiness::NotReady
    );
    assert_eq!(
        readiness(Presence::Unknown, InUse::Unknown),
        Readiness::Unsure
    );
    assert_eq!(
        readiness(Presence::Unknown, InUse::Busy),
        Readiness::NotReady
    );
}

#[test]
fn a_paced_line_is_looked_for_in_the_next_chunk_only() {
    use super::worker::{paced_step_len, WRITE_CHUNK};
    let line = Duration::from_millis(1);
    let none = Duration::ZERO;
    let mut bytes = vec![b'x'; 3 * WRITE_CHUNK];
    // No end of line in reach: one chunk.
    assert_eq!(paced_step_len(&bytes, none, line, b'\n'), WRITE_CHUNK);
    // One beyond the chunk does not change that.
    bytes[WRITE_CHUNK + 88] = b'\n';
    assert_eq!(paced_step_len(&bytes, none, line, b'\n'), WRITE_CHUNK);
    // The last byte of the chunk ends the line.
    bytes[WRITE_CHUNK - 1] = b'\n';
    assert_eq!(paced_step_len(&bytes, none, line, b'\n'), WRITE_CHUNK);
    // An earlier one ends it there, end of line included.
    bytes[10] = b'\n';
    assert_eq!(paced_step_len(&bytes, none, line, b'\n'), 11);
    assert_eq!(paced_step_len(&bytes[..4], none, line, b'\n'), 4);
    // A character delay steps by byte; no delay by chunk.
    assert_eq!(paced_step_len(&bytes, line, none, b'\n'), 1);
    assert_eq!(paced_step_len(&bytes, none, none, b'\n'), WRITE_CHUNK);
}
#[cfg(target_os = "linux")]
mod in_use_scan {
    use std::fs::{self, File};
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    use super::super::inuse::scan_proc;
    use super::super::{port_in_use_by_other, InUse};

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rs-term-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_scan_finds_a_holder_other_than_our_own_pid() {
        let dir = scratch("inuse-fake");
        let device = dir.join("ttyFAKE0");
        File::create(&device).unwrap();
        let other = dir.join("other");
        File::create(&other).unwrap();
        // pid 100 holds the device, 200 holds another file, 300 has no
        // readable fd directory, and `self` is not a process.
        let proc_root = dir.join("proc");
        for (pid, held) in [("100", Some(&device)), ("200", Some(&other)), ("300", None)] {
            fs::create_dir_all(proc_root.join(pid)).unwrap();
            if let Some(held) = held {
                fs::create_dir_all(proc_root.join(pid).join("fd")).unwrap();
                symlink(held, proc_root.join(pid).join("fd").join("3")).unwrap();
            }
        }
        fs::create_dir_all(proc_root.join("self").join("fd")).unwrap();
        symlink(&device, proc_root.join("self").join("fd").join("3")).unwrap();

        assert_eq!(scan_proc(&proc_root, &device, 999), InUse::Busy);
        assert_eq!(
            scan_proc(&proc_root, &device, 100),
            InUse::Free,
            "our own pid"
        );
        assert_eq!(scan_proc(&proc_root, &dir.join("nobody"), 999), InUse::Free);
        assert_eq!(
            scan_proc(&dir.join("missing"), &device, 999),
            InUse::Unknown
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_real_process_holding_the_file_makes_it_busy() {
        let dir = scratch("inuse-real");
        let held = dir.join("held");
        let nobody = dir.join("nobody");
        let own = File::create(&held).unwrap();
        File::create(&nobody).unwrap();
        let held_path = held.to_str().unwrap();
        let nobody_path = nobody.to_str().unwrap();

        // Our own handle does not count, and nobody holds the other file.
        assert_eq!(port_in_use_by_other(held_path), InUse::Free);
        assert_eq!(port_in_use_by_other(nobody_path), InUse::Free);

        let mut child = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::from(File::open(&held).unwrap()))
            .spawn()
            .unwrap();
        let while_held = port_in_use_by_other(held_path);
        let other_file = port_in_use_by_other(nobody_path);
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(while_held, InUse::Busy);
        assert_eq!(other_file, InUse::Free);
        assert_eq!(
            port_in_use_by_other(held_path),
            InUse::Free,
            "released again"
        );

        drop(own);
        let missing = dir.join("missing");
        assert_eq!(
            port_in_use_by_other(missing.to_str().unwrap()),
            InUse::Unknown
        );
        let _ = fs::remove_dir_all(&dir);
    }
}

/// The port thread against a scripted port: backpressure, a changed
/// generation, a lost port and the order of what is written.
mod worker_flow {
    use std::collections::VecDeque;
    use std::io;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, MutexGuard};
    use std::thread;
    use std::time::{Duration, Instant};

    use futures_channel::mpsc::TryRecvError;

    use crate::error::PortError;
    use crate::serial::{spawn, Channels, Command, PortIo, SerialParams, WorkerHandle};
    use crate::IoEvent;

    /// What the scripted port was asked to do, and what it answers next.
    #[derive(Default)]
    struct Script {
        reads: VecDeque<io::Result<Vec<u8>>>,
        /// Entries of `reads` handed to the thread so far.
        taken: usize,
        written: Vec<u8>,
        /// When each accepted `write` happened.
        write_times: Vec<Instant>,
        /// `write` calls, accepted or not.
        attempts: usize,
        /// The longest buffer a `write` was offered.
        largest_offer: usize,
        /// Every `write` times out, like a line held by flow control.
        hold_writes: bool,
        /// Most bytes one `write` accepts.
        max_write: Option<usize>,
        closed: bool,
    }

    type Shared = Arc<Mutex<Script>>;

    fn lock(shared: &Shared) -> MutexGuard<'_, Script> {
        shared.lock().unwrap_or_else(|error| error.into_inner())
    }

    struct ScriptPort(Shared);

    impl Drop for ScriptPort {
        fn drop(&mut self) {
            lock(&self.0).closed = true;
        }
    }

    impl PortIo for ScriptPort {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let next = {
                let mut state = lock(&self.0);
                let next = state.reads.pop_front();
                if next.is_some() {
                    state.taken += 1;
                }
                next
            };
            match next {
                Some(Ok(bytes)) => {
                    let count = bytes.len().min(buf.len());
                    buf[..count].copy_from_slice(&bytes[..count]);
                    Ok(count)
                }
                Some(Err(error)) => Err(error),
                None => {
                    thread::sleep(Duration::from_millis(1));
                    Err(io::Error::new(io::ErrorKind::TimedOut, "idle"))
                }
            }
        }

        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let mut state = lock(&self.0);
            state.attempts += 1;
            if state.hold_writes {
                drop(state);
                thread::sleep(Duration::from_micros(200));
                return Err(io::Error::new(io::ErrorKind::TimedOut, "write held"));
            }
            state.largest_offer = state.largest_offer.max(buf.len());
            let count = state.max_write.unwrap_or(buf.len()).min(buf.len());
            state.written.extend_from_slice(&buf[..count]);
            state.write_times.push(Instant::now());
            Ok(count)
        }

        fn apply(&mut self, _params: &SerialParams) -> Result<(), PortError> {
            Ok(())
        }

        fn set_break(&mut self, _on: bool) -> Result<(), PortError> {
            Ok(())
        }
    }

    struct Rig {
        script: Shared,
        handle: WorkerHandle,
        channels: Channels,
        /// The TX count the thread keeps.
        written: Arc<AtomicU64>,
    }

    fn start(script: Script) -> Rig {
        let script = Arc::new(Mutex::new(script));
        let written = Arc::new(AtomicU64::new(0));
        let port = Box::new(ScriptPort(Arc::clone(&script)));
        let (handle, channels) = spawn(port, 0, Arc::clone(&written)).expect("thread starts");
        Rig {
            script,
            handle,
            channels,
            written,
        }
    }

    impl Rig {
        fn send(&mut self, command: Command) {
            self.handle.send(command).expect("command queued");
        }

        fn tx(&self) -> u64 {
            self.written.load(Ordering::Relaxed)
        }
    }

    /// Poll `done` every millisecond; a hang becomes a failure after ten
    /// seconds instead of a stuck test run.
    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Stop the thread and wait for it to end.
    fn join(handle: WorkerHandle, generation: u64) {
        let thread = handle.stop(generation);
        wait_until("the port thread to end", || thread.is_finished());
        thread.join().expect("the port thread did not panic");
    }

    /// Data events until `want` bytes arrived, in arrival order.
    fn collect_data(channels: &mut Channels, want: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        wait_until("the data", || {
            while bytes.len() < want {
                match channels.data.try_recv() {
                    Ok(IoEvent::Data(chunk)) => bytes.extend(chunk),
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
            bytes.len() >= want
        });
        bytes
    }

    /// `count` reads of four bytes each, the big-endian chunk number.
    fn numbered(count: usize) -> VecDeque<io::Result<Vec<u8>>> {
        (0..count as u32)
            .map(|number| Ok(number.to_be_bytes().to_vec()))
            .collect()
    }

    /// More chunks than the data channel holds, so the thread must block.
    const CHUNKS: usize = 2000;

    /// The reads taken once the thread stops taking more: it is blocked on
    /// a full channel (or the script ran dry).
    fn reads_when_stalled(script: &Shared) -> usize {
        wait_until("the reader to start", || lock(script).taken >= 200);
        let mut last = lock(script).taken;
        let mut calm = 0;
        while calm < 10 {
            thread::sleep(Duration::from_millis(2));
            let now = lock(script).taken;
            if now == last {
                calm += 1;
            } else {
                calm = 0;
                last = now;
            }
        }
        last
    }

    #[test]
    fn a_full_data_channel_blocks_the_reader_and_every_byte_arrives_in_order() {
        let mut rig = start(Script {
            reads: numbered(CHUNKS),
            ..Script::default()
        });
        let stalled_at = reads_when_stalled(&rig.script);
        assert!(
            stalled_at < CHUNKS / 2,
            "the reader took {stalled_at} of {CHUNKS} chunks with nobody receiving"
        );
        assert_eq!(lock(&rig.script).reads.len(), CHUNKS - stalled_at);

        let bytes = collect_data(&mut rig.channels, CHUNKS * 4);
        let numbers: Vec<u32> = bytes
            .chunks(4)
            .map(|chunk| u32::from_be_bytes(chunk.try_into().expect("four bytes")))
            .collect();
        assert_eq!(numbers, (0..CHUNKS as u32).collect::<Vec<_>>());
        assert_eq!(lock(&rig.script).taken, CHUNKS);
        assert!(
            rig.channels.status.try_recv() == Err(TryRecvError::Empty),
            "no status event"
        );
        join(rig.handle, 0);
    }

    #[test]
    fn a_blocked_reader_still_writes_and_still_stops() {
        let mut rig = start(Script {
            reads: numbered(CHUNKS),
            ..Script::default()
        });
        let stalled_at = reads_when_stalled(&rig.script);

        rig.send(Command::Write {
            generation: 0,
            bytes: b"ping".to_vec(),
        });
        wait_until("the write to reach the port", || {
            lock(&rig.script).written == b"ping"
        });
        assert_eq!(rig.tx(), 4);
        assert_eq!(
            lock(&rig.script).taken,
            stalled_at,
            "the write did not free the reader"
        );

        // Shutdown arrives while the data channel is still full.
        join(rig.handle, 0);
        assert!(lock(&rig.script).closed);
        drop(rig.channels);
    }

    #[test]
    fn a_new_generation_drops_the_writes_that_were_waiting_and_refuses_stale_ones() {
        let mut rig = start(Script {
            hold_writes: true,
            ..Script::default()
        });
        rig.send(Command::Write {
            generation: 0,
            bytes: b"old".to_vec(),
        });
        rig.send(Command::Paced {
            generation: 0,
            bytes: b"slow".to_vec(),
            char_delay: Duration::from_millis(5),
            line_delay: Duration::ZERO,
            eol: b'\n',
        });
        wait_until("the held write to be tried", || {
            lock(&rig.script).attempts >= 1
        });

        rig.send(Command::Cancel { generation: 1 });
        rig.send(Command::Write {
            generation: 0,
            bytes: b"stale".to_vec(),
        });
        rig.send(Command::Write {
            generation: 1,
            bytes: b"new".to_vec(),
        });
        lock(&rig.script).hold_writes = false;
        wait_until("the new write", || lock(&rig.script).written == b"new");

        // Nothing from the old generation is still on its way.
        rig.send(Command::Write {
            generation: 1,
            bytes: b"!".to_vec(),
        });
        wait_until("the last write", || lock(&rig.script).written == b"new!");
        assert_eq!(rig.tx(), 4, "only accepted bytes are counted");
        join(rig.handle, 1);
    }

    /// A script that reads `ab`, then `end`, then bytes that must stay
    /// unread because the port is gone.
    fn lost_after_ab(end: io::Result<Vec<u8>>) -> Rig {
        start(Script {
            reads: VecDeque::from([Ok(b"ab".to_vec()), end, Ok(b"late".to_vec())]),
            ..Script::default()
        })
    }

    /// End a lost port's thread and return what it reported.
    fn finish_lost(mut rig: Rig) -> (Vec<PortError>, Vec<u8>, Shared, u64) {
        wait_until("the port to be closed", || lock(&rig.script).closed);
        // The thread no longer writes or reads, whatever it is sent.
        rig.send(Command::Write {
            generation: 0,
            bytes: b"x".to_vec(),
        });
        let script = Arc::clone(&rig.script);
        let tx = rig.tx();
        let mut channels = rig.channels;
        join(rig.handle, 0);

        let mut lost = Vec::new();
        loop {
            match channels.status.try_recv() {
                Ok(IoEvent::PortLost(error)) => lost.push(error),
                Ok(_) => panic!("unexpected status event"),
                Err(TryRecvError::Closed) => break,
                Err(TryRecvError::Empty) => {
                    panic!("the status channel stayed open after the thread ended")
                }
            }
        }
        let mut data = Vec::new();
        loop {
            match channels.data.try_recv() {
                Ok(IoEvent::Data(chunk)) => data.extend(chunk),
                Ok(_) => panic!("unexpected data event"),
                Err(TryRecvError::Closed) => break,
                Err(TryRecvError::Empty) => {
                    panic!("the data channel stayed open after the thread ended")
                }
            }
        }
        (lost, data, script, tx)
    }

    fn assert_lost_once(end: io::Result<Vec<u8>>, text: &str) {
        let (lost, data, script, tx) = finish_lost(lost_after_ab(end));
        assert_eq!(lost.len(), 1, "PortLost exactly once");
        assert!(
            matches!(&lost[0], PortError::Io { message } if message.contains(text)),
            "unexpected reason for {text}"
        );
        assert_eq!(
            data, b"ab",
            "what came before the loss is delivered, nothing after"
        );
        let state = lock(&script);
        assert_eq!(state.taken, 2, "the port was not read again");
        assert!(state.written.is_empty());
        assert_eq!(tx, 0);
    }

    #[test]
    fn end_of_file_is_one_port_lost_and_the_port_is_closed() {
        assert_lost_once(Ok(Vec::new()), "EOF");
    }

    #[test]
    fn a_read_error_is_one_port_lost_and_the_port_is_closed() {
        assert_lost_once(
            Err(io::Error::new(io::ErrorKind::ConnectionReset, "unplugged")),
            "unplugged",
        );
    }

    fn pattern(start: usize, len: usize) -> Vec<u8> {
        (start..start + len).map(|i| (i % 251) as u8).collect()
    }

    #[test]
    fn writes_keep_their_order_in_pieces_while_commands_and_reads_run_alongside() {
        let a = pattern(0, 1500);
        let b = pattern(1500, 700);
        let p = b"l1\nl2\n".to_vec();
        let c = pattern(2200, 1300);
        let d = pattern(3500, 40);
        let expected: Vec<u8> = [&a, &b, &p, &c, &d]
            .iter()
            .flat_map(|part| part.iter().copied())
            .collect();
        let largest_command = a.len();

        let Rig {
            script,
            mut handle,
            mut channels,
            written,
        } = start(Script {
            reads: numbered(30),
            max_write: Some(100),
            ..Script::default()
        });
        let commands = vec![
            Command::Write {
                generation: 0,
                bytes: a,
            },
            Command::Apply(SerialParams::default()),
            Command::Write {
                generation: 0,
                bytes: b,
            },
            Command::Paced {
                generation: 0,
                bytes: p,
                char_delay: Duration::ZERO,
                line_delay: Duration::from_millis(2),
                eol: b'\n',
            },
            Command::Write {
                generation: 0,
                bytes: c,
            },
            Command::Break {
                hold: Duration::from_millis(1),
            },
            Command::Write {
                generation: 0,
                bytes: d,
            },
        ];
        let sender = thread::spawn(move || {
            for command in commands {
                handle.send(command).expect("command queued");
                thread::sleep(Duration::from_micros(500));
            }
            handle
        });

        let bytes = collect_data(&mut channels, 30 * 4);
        assert_eq!(bytes.len(), 120);
        wait_until("every byte to be written", || {
            lock(&script).written.len() >= expected.len()
        });
        let handle = sender.join().expect("sender ended");

        let state = lock(&script);
        assert_eq!(state.written, expected, "A, B, paced lines, C, D in order");
        assert!(state.largest_offer > 0 && state.largest_offer < largest_command);
        assert_eq!(written.load(Ordering::Relaxed), expected.len() as u64);
        drop(state);
        join(handle, 0);
    }

    /// `first` is paced with `delay` after its only byte, then `next` is
    /// sent: how long after the first write the second one came.
    fn gap_after_a_paced_byte(delay: Duration, next: Command, expect: &[u8]) -> Duration {
        let mut rig = start(Script::default());
        rig.send(Command::Paced {
            generation: 0,
            bytes: b"a".to_vec(),
            char_delay: delay,
            line_delay: Duration::ZERO,
            eol: b'\n',
        });
        rig.send(next);
        wait_until("both writes", || lock(&rig.script).written == expect);
        let times = lock(&rig.script).write_times.clone();
        join(rig.handle, 0);
        times[1] - times[0]
    }

    #[test]
    fn the_delay_after_the_last_paced_byte_holds_back_a_plain_write() {
        let delay = Duration::from_millis(150);
        let gap = gap_after_a_paced_byte(
            delay,
            Command::Write {
                generation: 0,
                bytes: b"b".to_vec(),
            },
            b"ab",
        );
        assert!(gap >= delay, "written {gap:?} after the paced byte");
    }

    #[test]
    fn the_delay_after_the_last_paced_byte_holds_back_the_next_paced_send() {
        let delay = Duration::from_millis(150);
        let gap = gap_after_a_paced_byte(
            delay,
            Command::Paced {
                generation: 0,
                bytes: b"b".to_vec(),
                char_delay: Duration::ZERO,
                line_delay: Duration::ZERO,
                eol: b'\n',
            },
            b"ab",
        );
        assert!(gap >= delay, "written {gap:?} after the paced byte");
    }
}
