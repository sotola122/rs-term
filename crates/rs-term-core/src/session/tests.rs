//! Tests of the session and the fake port they share.

use super::*;
use crate::codec::{ReceiveNewline, TransmitNewline};
use crate::log::{LogTarget, Rotate};
use crate::serial::{DataBits, Parity, Readiness, StopBits};
use std::collections::VecDeque;
use std::io;
use std::sync::{Mutex, MutexGuard};
use std::thread;

struct SharedPort {
    inner: Arc<Mutex<PortState>>,
}

impl Drop for SharedPort {
    fn drop(&mut self) {
        lock(&self.inner).closed = true;
    }
}

struct PortState {
    reads: VecDeque<io::Result<Vec<u8>>>,
    written: Vec<u8>,
    partial: Option<usize>,
    allow_write: bool,
    write_error: bool,
    /// Total bytes the port still accepts; `None` is unlimited.
    write_budget: Option<usize>,
    applied: Vec<SerialParams>,
    break_on: bool,
    break_count: u32,
    clear_count: u32,
    opened_with: Option<SerialParams>,
    fail_apply: bool,
    closed: bool,
    read_delay: Duration,
    /// How long the port may take no byte before the worker drops the rest.
    write_timeout: Duration,
    /// The next read panics (a port thread that dies without `PortLost`).
    panic_read: bool,
    /// When each accepted write happened and how many bytes it took.
    writes: Vec<(Instant, usize)>,
}

impl PortIo for SharedPort {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let delay = lock(&self.inner).read_delay;
        if !delay.is_zero() {
            thread::sleep(delay);
        }
        let mut state = lock(&self.inner);
        if state.panic_read {
            panic!("fake port thread failure");
        }
        match state.reads.pop_front() {
            Some(Ok(bytes)) => {
                let count = bytes.len().min(buf.len());
                buf[..count].copy_from_slice(&bytes[..count]);
                Ok(count)
            }
            Some(Err(error)) => Err(error),
            None => Err(io::Error::new(io::ErrorKind::TimedOut, "idle")),
        }
    }

    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut state = lock(&self.inner);
        if state.write_error {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "write failed"));
        }
        if !state.allow_write {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "write held"));
        }
        let mut count = state.partial.unwrap_or(buf.len()).min(buf.len());
        if let Some(budget) = state.write_budget {
            count = count.min(budget);
            state.write_budget = Some(budget - count);
        }
        if count == 0 {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "write wait"));
        }
        state.written.extend_from_slice(&buf[..count]);
        state.writes.push((Instant::now(), count));
        Ok(count)
    }

    fn write_timeout(&self) -> Duration {
        lock(&self.inner).write_timeout
    }

    fn apply(&mut self, params: &SerialParams) -> Result<(), PortError> {
        let mut state = lock(&self.inner);
        if state.fail_apply {
            return Err(PortError::Io {
                message: "Port rejected the baud rate".into(),
            });
        }
        state.applied.push(params.clone());
        Ok(())
    }

    fn set_break(&mut self, on: bool) -> Result<(), PortError> {
        let mut state = lock(&self.inner);
        state.break_on = on;
        if on {
            state.break_count += 1;
        } else {
            state.clear_count += 1;
        }
        Ok(())
    }
}

fn lock(inner: &Arc<Mutex<PortState>>) -> MutexGuard<'_, PortState> {
    inner.lock().unwrap_or_else(|error| error.into_inner())
}

type SharedOpen = Box<dyn FnOnce(&SerialParams) -> Result<Box<dyn PortIo>, PortError> + Send>;

fn open_shared(state: PortState) -> (Arc<Mutex<PortState>>, SharedOpen) {
    let inner = Arc::new(Mutex::new(state));
    let opened = Arc::clone(&inner);
    let open = move |params: &SerialParams| {
        opened.lock().unwrap().opened_with = Some(params.clone());
        let port: Box<dyn PortIo> = Box::new(SharedPort {
            inner: Arc::clone(&opened),
        });
        Ok(port)
    };
    (inner, Box::new(open))
}

#[test]
fn an_info_note_expires_but_warnings_and_errors_stay() {
    let mut s = session();
    s.set_message(Message::info("Theme: nord"));
    assert!(s.note().is_some(), "fresh info is shown");
    s.info_ttl = Duration::ZERO;
    assert!(s.note().is_none(), "expired info is hidden at once");
    s.tick();
    assert!(s.note.is_none(), "tick drops the expired info");
    for message in [Message::warn("careful"), Message::error("broken")] {
        s.set_message(message.clone());
        s.tick();
        assert_eq!(s.note(), Some(&message));
    }
    s.info_ttl = INFO_NOTE_TTL;
    s.set_message(Message::info("x"));
    s.tick();
    assert!(s.note().is_some());
}

fn session() -> Session {
    Session::new(SessionConfig {
        newline: Newline {
            receive: ReceiveNewline::Cr,
            transmit: TransmitNewline::Cr,
        },
        ..SessionConfig::default()
    })
}

#[test]
fn hello_is_visible_without_a_port() {
    let mut session = session();
    session.apply_rx(b"hello\r\n");
    let row = visible(&session);
    assert_eq!(row, "hello");
}

#[test]
fn timeout_is_not_disconnect_and_other_errors_are() {
    let (state, open) = open_shared(PortState {
        reads: VecDeque::from([
            Err(io::Error::new(io::ErrorKind::TimedOut, "quiet")),
            Ok(b"hi".to_vec()),
        ]),
        ..empty_state()
    });
    let mut session = session();
    let mut rx = session
        .connect_with(
            SerialParams {
                path: "COM3".into(),
                ..SerialParams::default()
            },
            open,
        )
        .unwrap();
    let event = wait_data(&mut rx);
    assert!(matches!(event, Some(IoEvent::Data(bytes)) if bytes == b"hi"));
    session.apply_rx(b"hi");
    assert!(matches!(session.link(), Link::Open { .. }));
    let _ = state;
    session.disconnect();
    assert!(matches!(session.link(), Link::Disconnected));
    session.disconnect();
    assert!(matches!(session.link(), Link::Disconnected));
}

#[test]
fn read_error_is_reported_as_port_lost() {
    let (_state, open) = open_shared(PortState {
        reads: VecDeque::from([Err(io::Error::new(io::ErrorKind::BrokenPipe, "gone"))]),
        ..empty_state()
    });
    let mut session = session();
    let mut rx = session.connect_with(SerialParams::default(), open).unwrap();
    let event = wait_event(&mut rx);
    match event {
        Some(IoEvent::PortLost(error)) => session.note_port_lost(error),
        other => panic!("unexpected {other:?}"),
    }
    assert!(matches!(session.link(), Link::Lost { .. }));
    // Lost is not Open, so a new connect is attempted. The opener fails
    // here without touching a real device.
    let error = match session.connect_with(SerialParams::default(), |_: &SerialParams| {
        Err(PortError::Io {
            message: "Port not found".into(),
        })
    }) {
        Err(error) => error,
        Ok(_) => panic!("the failing opener must fail"),
    };
    assert!(matches!(error, OpenError::Port(_)));
    assert!(matches!(session.link(), Link::Disconnected));
    assert!(
        session
            .note()
            .is_some_and(|note| note.text.contains("Port not found")),
        "{:?}",
        session.note()
    );
}

#[test]
fn connect_while_open_is_already_open() {
    let (_state, open) = open_shared(empty_state());
    let mut session = session();
    let _rx = session.connect_with(SerialParams::default(), open).unwrap();
    let (_state, open) = open_shared(empty_state());
    let error = match session.connect_with(SerialParams::default(), open) {
        Err(error) => error,
        Ok(_) => panic!("expected AlreadyOpen"),
    };
    assert_eq!(error, OpenError::AlreadyOpen);
}

#[test]
fn seven_even_one_is_recorded_and_partial_writes_resume() {
    let (state, open) = open_shared(PortState {
        partial: Some(1),
        ..empty_state()
    });
    let mut session = session();
    let params = SerialParams {
        path: "COM4".into(),
        data_bits: DataBits::Seven,
        parity: Parity::Even,
        stop_bits: StopBits::One,
        ..SerialParams::default()
    };
    let _rx = session.connect_with(params.clone(), open).unwrap();
    let opened = lock(&state).opened_with.clone().unwrap();
    assert_eq!(opened.data_bits, DataBits::Seven);
    assert_eq!(opened.parity, Parity::Even);
    assert_eq!(opened.stop_bits, StopBits::One);
    assert_eq!(opened.read_timeout, Duration::from_millis(20));
    session.apply_input(Input::Bytes(vec![1, 2, 3])).unwrap();
    let written = wait_written(&state, 3);
    assert_eq!(written, vec![1, 2, 3]);
}

#[test]
fn commands_run_after_a_successful_read() {
    let (state, open) = open_shared(PortState {
        reads: VecDeque::from([Ok(b"x".to_vec())]),
        ..empty_state()
    });
    let mut session = session();
    let mut rx = session.connect_with(SerialParams::default(), open).unwrap();
    let _ = wait_data(&mut rx);
    let next = SerialParams {
        baud_rate: 9600,
        ..session.params().clone()
    };
    session.set_serial_params(next).unwrap();
    let applied = wait_applied(&state);
    assert_eq!(applied.baud_rate, 9600);
}

#[test]
fn break_clears_without_a_sleep_inside_the_port() {
    let (state, open) = open_shared(empty_state());
    let mut session = session();
    let _rx = session.connect_with(SerialParams::default(), open).unwrap();
    session
        .apply_input(Input::Break {
            hold: Duration::from_millis(30),
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        let guard = lock(&state);
        if guard.break_count >= 1 && guard.clear_count >= 1 {
            assert!(!guard.break_on);
            return;
        }
        drop(guard);
        thread::sleep(Duration::from_millis(5));
    }
    panic!("break was not cleared");
}

#[test]
fn keys_match_the_table() {
    let (state, open) = open_shared(empty_state());
    let mut session = session();
    let _rx = session.connect_with(SerialParams::default(), open).unwrap();
    let keys = [
        KeyInput::Ctrl('c'),
        KeyInput::Ctrl('D'),
        KeyInput::Ctrl('z'),
        KeyInput::Ctrl('['),
        KeyInput::Ctrl('@'),
        KeyInput::Backspace,
        KeyInput::Delete,
        KeyInput::Home,
        KeyInput::End,
        KeyInput::Function(1),
        KeyInput::Arrow(Direction::Up),
        KeyInput::Arrow(Direction::Left),
    ];
    for key in keys {
        session.apply_input(Input::Key(key)).unwrap();
    }
    let expected: Vec<u8> = [
        &[0x03u8][..],
        &[0x04],
        &[0x1A],
        &[0x1B],
        &[0x00],
        &[0x08],
        b"\x1b[3~",
        b"\x1b[H",
        b"\x1b[F",
        b"\x1bOP",
        b"\x1b[A",
        b"\x1b[D",
    ]
    .concat();
    let written = wait_written(&state, expected.len());
    assert_eq!(written, expected);
}

#[test]
fn app_cursor_mode_sends_ss3_arrows() {
    let (state, open) = open_shared(empty_state());
    let mut session = session();
    let _rx = session.connect_with(SerialParams::default(), open).unwrap();
    session.apply_rx(b"\x1b[?1h");
    session
        .apply_input(Input::Key(KeyInput::Arrow(Direction::Up)))
        .unwrap();
    session
        .apply_input(Input::Key(KeyInput::Arrow(Direction::Right)))
        .unwrap();
    assert_eq!(wait_written(&state, 6), b"\x1bOA\x1bOC");
}

#[test]
fn ctrl_without_a_control_code_is_an_error() {
    let (_state, open) = open_shared(empty_state());
    let mut session = session();
    let _rx = session.connect_with(SerialParams::default(), open).unwrap();
    let error = session
        .apply_input(Input::Key(KeyInput::Ctrl('é')))
        .unwrap_err();
    assert_eq!(error, SessionError::NoControlCode { ch: 'é' });
}

#[test]
fn a_full_data_channel_keeps_every_byte_and_port_lost() {
    // 200 chunks then a broken pipe. The channel is shallower than that,
    // so the worker blocks instead of dropping. PortLost still arrives
    // (review N2, design v7 §7.5).
    let mut reads: VecDeque<io::Result<Vec<u8>>> = (0..200).map(|_| Ok(vec![b'x'; 100])).collect();
    reads.push_back(Err(io::Error::new(io::ErrorKind::BrokenPipe, "gone")));
    let (_state, open) = open_shared(PortState {
        reads,
        ..empty_state()
    });
    let mut session = session();
    let mut rx = session.connect_with(SerialParams::default(), open).unwrap();
    let mut lost = false;
    let mut data = 0u64;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && !(lost && data == 200 * 100) {
        match rx.try_recv() {
            Some(IoEvent::PortLost(_)) => lost = true,
            Some(IoEvent::Data(bytes)) => data += bytes.len() as u64,
            Some(_) => {}
            None => thread::sleep(Duration::from_millis(1)),
        }
    }
    assert!(lost, "PortLost was swallowed");
    assert_eq!(data, 200 * 100);
}

#[test]
fn a_megabyte_burst_is_not_dropped() {
    const TOTAL: usize = 1024 * 1024;
    let mut reads = VecDeque::new();
    let mut next = 0u8;
    let mut remaining = TOTAL;
    while remaining > 0 {
        let count = remaining.min(100);
        let mut chunk = Vec::with_capacity(count);
        for _ in 0..count {
            chunk.push(next);
            next = next.wrapping_add(1);
        }
        reads.push_back(Ok(chunk));
        remaining -= count;
    }
    let (_state, open) = open_shared(PortState {
        reads,
        ..empty_state()
    });
    let mut session = session();
    let mut rx = session.connect_with(SerialParams::default(), open).unwrap();
    let mut got = Vec::with_capacity(TOTAL);
    let deadline = Instant::now() + Duration::from_secs(20);
    while got.len() < TOTAL && Instant::now() < deadline {
        match rx.try_recv() {
            Some(IoEvent::Data(bytes)) => got.extend(bytes),
            Some(other) => panic!("unexpected {other:?}"),
            None => thread::sleep(Duration::from_millis(1)),
        }
    }
    assert_eq!(got.len(), TOTAL, "short by {}", TOTAL - got.len());
    let mut expect = 0u8;
    for (index, byte) in got.iter().enumerate() {
        assert_eq!(*byte, expect, "mismatch at {index}");
        expect = expect.wrapping_add(1);
    }
}

#[test]
fn enter_snaps_a_scrolled_back_view_to_the_bottom_but_letters_do_not() {
    let (state, open) = open_shared(empty_state());
    let mut session = Session::new(SessionConfig {
        screen: ScreenConfig {
            columns: 20,
            rows: 4,
            scrollback: 100,
        },
        newline: Newline {
            receive: ReceiveNewline::Cr,
            transmit: TransmitNewline::Cr,
        },
        ..SessionConfig::default()
    });
    let _rx = session.connect_with(SerialParams::default(), open).unwrap();
    for index in 0..12 {
        session.apply_rx(format!("L{index:02}\r\n").as_bytes());
    }
    session.scroll_lines(5);
    let offset = session.screen_content().display_offset;
    assert!(offset > 0);
    session
        .apply_input(Input::Key(KeyInput::Char('a')))
        .unwrap();
    assert_eq!(session.screen_content().display_offset, offset);
    session.apply_input(Input::Key(KeyInput::Enter)).unwrap();
    assert_eq!(session.screen_content().display_offset, 0);
    assert_eq!(wait_written(&state, 2), b"a\r");
}

#[test]
fn scrollback_shows_earlier_lines() {
    let mut session = Session::new(SessionConfig {
        screen: ScreenConfig {
            columns: 20,
            rows: 4,
            scrollback: 100,
        },
        newline: Newline {
            receive: ReceiveNewline::Cr,
            transmit: TransmitNewline::Cr,
        },
        ..SessionConfig::default()
    });
    for index in 0..12 {
        session.apply_rx(format!("L{index:02}\r\n").as_bytes());
    }
    let before = visible_rows(&session);
    assert!(before.iter().any(|row| row.contains("L11")), "{before:?}");
    assert!(!before.iter().any(|row| row.contains("L00")), "{before:?}");
    session.scroll_lines(50);
    let snap = session.screen_content();
    assert!(snap.display_offset > 0, "offset {}", snap.display_offset);
    let after = rows_of(&snap);
    assert!(after.iter().any(|row| row.contains("L00")), "{after:?}");
}

#[test]
fn top_row_selection_matches_viewport_lines() {
    let mut session = Session::new(SessionConfig {
        screen: ScreenConfig {
            columns: 20,
            rows: 4,
            scrollback: 100,
        },
        newline: Newline {
            receive: ReceiveNewline::Cr,
            transmit: TransmitNewline::Cr,
        },
        ..SessionConfig::default()
    });
    session.apply_rx(b"hello\r\n");
    for _ in 0..8 {
        session.apply_rx(b"xxxx\r\n");
    }
    session.scroll_lines(50);
    let snap = session.screen_content();
    assert!(snap.display_offset > 0, "offset {}", snap.display_offset);
    let line = viewport_to_line(0, snap.rows, snap.display_offset);
    assert_eq!(line, -(snap.display_offset as i32));
    session.select_start(line, 0);
    session.select_update(line, 19);
    let selected = session.selected_text().unwrap_or_default();
    let top = rows_of(&snap).into_iter().next().unwrap_or_default();
    assert!(
        selected.contains(top.trim()),
        "selected {selected:?} top {top:?} line {line}"
    );
    assert_eq!(
        line_to_viewport(line, snap.rows, snap.display_offset),
        Some(0)
    );
    let bottom = viewport_to_line(snap.rows - 1, snap.rows, snap.display_offset);
    assert_eq!(
        line_to_viewport(bottom, snap.rows, snap.display_offset),
        Some(snap.rows - 1)
    );
}

#[test]
fn counters_follow_rx_and_tx() {
    let (state, open) = open_shared(empty_state());
    let mut session = session();
    let _rx = session.connect_with(SerialParams::default(), open).unwrap();
    session.apply_rx(b"abc");
    assert_eq!(session.rx_bytes(), 3);
    session.apply_input(Input::Bytes(vec![1, 2, 3, 4])).unwrap();
    let written = wait_written(&state, 4);
    assert_eq!(written, vec![1, 2, 3, 4]);
    wait_until(|| session.tx_bytes() == 4);
}

#[test]
fn read_error_releases_the_port_without_shutdown() {
    let (state, open) = open_shared(PortState {
        reads: VecDeque::from([Err(io::Error::new(io::ErrorKind::BrokenPipe, "gone"))]),
        ..empty_state()
    });
    let mut session = session();
    let _rx = session.connect_with(SerialParams::default(), open).unwrap();
    // No disconnect: the thread closes the handle by itself (review N3).
    wait_until(|| lock(&state).closed);
}

#[test]
fn eof_is_port_lost() {
    let (_state, open) = open_shared(PortState {
        reads: VecDeque::from([Ok(Vec::new())]),
        ..empty_state()
    });
    let mut session = session();
    let mut rx = session.connect_with(SerialParams::default(), open).unwrap();
    match wait_event(&mut rx) {
        Some(IoEvent::PortLost(error)) => session.apply_event(IoEvent::PortLost(error)),
        other => panic!("unexpected {other:?}"),
    }
    assert!(matches!(session.link(), Link::Lost { .. }));
}

#[test]
fn a_large_paste_is_sent_whole() {
    let (state, open) = open_shared(empty_state());
    let mut session = session();
    let _rx = session.connect_with(SerialParams::default(), open).unwrap();
    // 300 KiB used to overflow the 32-deep command channel (review N4).
    let text = "a".repeat(300 * 1024);
    session.apply_input(Input::Text(text)).unwrap();
    let written = wait_written(&state, 300 * 1024);
    assert_eq!(written.len(), 300 * 1024);
}

#[test]
fn a_paste_reports_the_bytes_queued_in_the_session_encoding() {
    let (state, open) = open_shared(empty_state());
    let mut session = Session::new(SessionConfig {
        encoding: SessionEncoding::ShiftJis,
        newline: Newline {
            receive: ReceiveNewline::Cr,
            transmit: TransmitNewline::Cr,
        },
        ..SessionConfig::default()
    });
    let _rx = session.connect_with(SerialParams::default(), open).unwrap();
    // Shift_JIS takes two bytes per kana and the transmit newline is one CR.
    let text = "ab
cd\u{3042}";
    let queued = session.paste(text).unwrap();
    assert_eq!(queued, 2 + 1 + 2 + 2);
    assert_eq!(wait_written(&state, queued).len(), queued);
    assert!(session.paste("").unwrap() == 0);
}

#[test]
fn a_paste_over_the_limit_sends_nothing() {
    let (state, open) = open_shared(empty_state());
    let mut session = session();
    let _rx = session.connect_with(SerialParams::default(), open).unwrap();
    let text = "a".repeat(serial::MAX_PENDING + 1);
    let error = session.apply_input(Input::Text(text)).unwrap_err();
    assert!(matches!(error, SessionError::TooLarge { .. }));
    thread::sleep(Duration::from_millis(30));
    assert!(lock(&state).written.is_empty());
}

#[test]
fn disconnect_does_not_wait_for_a_slow_read() {
    let (state, open) = open_shared(PortState {
        read_delay: Duration::from_millis(300),
        ..empty_state()
    });
    let mut session = session();
    let _rx = session.connect_with(SerialParams::default(), open).unwrap();
    thread::sleep(Duration::from_millis(20));
    let started = Instant::now();
    session.disconnect();
    assert!(started.elapsed() < Duration::from_millis(100));
    assert!(matches!(session.link(), Link::Disconnected));
    wait_until(|| {
        session.tick();
        lock(&state).closed
    });
}

#[test]
fn open_is_split_and_a_disconnect_cancels_it() {
    let (state, open) = open_shared(empty_state());
    let mut session = session();
    let pending = session
        .begin_connect_with(
            SerialParams {
                path: "COM9".into(),
                ..SerialParams::default()
            },
            Box::new(open),
        )
        .unwrap();
    assert!(matches!(session.link(), Link::Opening { .. }));
    let opened = thread::spawn(move || pending.open()).join().unwrap();
    session.disconnect();
    assert_eq!(
        session.finish_connect(opened).err(),
        Some(OpenError::Cancelled)
    );
    assert!(matches!(session.link(), Link::Disconnected));
    // The port opened in the background is closed again.
    wait_until(|| lock(&state).closed);
}

#[test]
fn refused_parameters_are_reverted() {
    let (_state, open) = open_shared(PortState {
        fail_apply: true,
        ..empty_state()
    });
    let mut session = session();
    let mut rx = session
        .connect_with(
            SerialParams {
                baud_rate: 115_200,
                ..SerialParams::default()
            },
            open,
        )
        .unwrap();
    let next = SerialParams {
        baud_rate: 12_345,
        ..session.params().clone()
    };
    session.set_serial_params(next).unwrap();
    assert_eq!(session.params().baud_rate, 12_345);
    match wait_event(&mut rx) {
        Some(event @ IoEvent::ApplyFailed(_)) => session.apply_event(event),
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(session.params().baud_rate, 115_200);
    assert!(
        session
            .note()
            .is_some_and(|note| note.text.contains("Settings reverted")),
        "{:?}",
        session.note()
    );
}

#[test]
fn disconnect_finishes_the_receive_stream() {
    let mut session = Session::new(SessionConfig {
        encoding: SessionEncoding::ShiftJis,
        newline: Newline {
            receive: ReceiveNewline::Cr,
            transmit: TransmitNewline::Cr,
        },
        ..SessionConfig::default()
    });
    // A half escape sequence and a lone Shift_JIS lead byte.
    session.apply_rx(b"A\x1b[");
    session.disconnect();
    session.apply_rx(b"31mB\x82");
    session.disconnect();
    session.apply_rx(b"C");
    let row = visible(&session);
    // The parser forgot `ESC [`, so `31m` is printed; the lead became
    // U+FFFD instead of joining `C` (reviews N11, N15).
    assert_eq!(row, "A31mB\u{FFFD}C");
}

#[test]
fn cancel_drops_bytes_not_yet_written() {
    let (state, open) = open_shared(PortState {
        partial: Some(1),
        allow_write: false,
        reads: VecDeque::from([Err(io::Error::new(io::ErrorKind::TimedOut, "hold"))]),
        ..empty_state()
    });
    let mut session = session();
    let _rx = session.connect_with(SerialParams::default(), open).unwrap();
    session.apply_input(Input::Bytes(vec![9, 9, 9, 9])).unwrap();
    thread::sleep(Duration::from_millis(30));
    session.apply_input(Input::Cancel).unwrap();
    thread::sleep(Duration::from_millis(30));
    lock(&state).allow_write = true;
    thread::sleep(Duration::from_millis(40));
    let written = lock(&state).written.clone();
    assert!(written.is_empty(), "{written:?}");
}

#[test]
fn text_log_follows_handler_order_and_pause_discards() {
    let dir = std::env::temp_dir().join(format!("rs-term-session-log-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("text.log");
    let mut session = session();
    session
        .log(LogCommand::Start(LogTarget::Text {
            path: path.clone(),
            append: false,
            rotate: Rotate {
                max_bytes: 64 * 1024,
                keep: 2,
            },
            plain: true,
            timestamp: None,
        }))
        .unwrap();
    session.apply_rx(b"foo\rbar\x1b[31mZ");
    session.log(LogCommand::Stop).unwrap();
    session.apply_rx(b"NO");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("foo\rbar"), "{text}");
    assert!(!text.contains("NO"), "{text}");
    assert!(!text.contains('\u{1b}'), "{text}");
    assert!(text.contains('Z'), "{text}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn text_log_maps_line_drawing_like_the_screen() {
    // One parser feeds both, so `ESC ( 0` changes the log too (R19).
    let dir = std::env::temp_dir().join(format!("rs-term-dec-log-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("dec.log");
    let mut session = session();
    session
        .log(LogCommand::Start(LogTarget::Text {
            path: path.clone(),
            append: false,
            rotate: Rotate {
                max_bytes: 64 * 1024,
                keep: 2,
            },
            plain: false,
            timestamp: None,
        }))
        .unwrap();
    session.apply_rx(b"\x1b(0lqk\x1b(Bq");
    assert_eq!(visible(&session), "┌─┐q");
    session.log(LogCommand::Stop).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "┌─┐q");
    let _ = std::fs::remove_dir_all(&dir);
}

fn empty_state() -> PortState {
    PortState {
        reads: VecDeque::new(),
        written: Vec::new(),
        partial: None,
        allow_write: true,
        write_error: false,
        write_budget: None,
        applied: Vec::new(),
        break_on: false,
        break_count: 0,
        clear_count: 0,
        opened_with: None,
        fail_apply: false,
        closed: false,
        read_delay: Duration::ZERO,
        write_timeout: serial::WRITE_TIMEOUT,
        panic_read: false,
        writes: Vec::new(),
    }
}

fn visible(session: &Session) -> String {
    rows_of(&session.screen_content())
        .into_iter()
        .next()
        .unwrap_or_default()
}

fn visible_rows(session: &Session) -> Vec<String> {
    rows_of(&session.screen_content())
}

fn rows_of(snap: &crate::screen::ScreenSnapshot) -> Vec<String> {
    let mut rows = vec![String::new(); snap.rows];
    for (index, cell) in snap.cells.iter().enumerate() {
        let row = index / snap.columns.max(1);
        if row >= rows.len() || cell.width == 0 {
            continue;
        }
        rows[row].push_str(&cell.text);
    }
    rows.into_iter()
        .map(|row| row.trim_end().to_string())
        .collect()
}

fn wait_data(rx: &mut EventRx) -> Option<IoEvent> {
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        match rx.try_recv() {
            Some(event @ IoEvent::Data(_)) => return Some(event),
            Some(other) => return Some(other),
            None if rx.is_closed() => return None,
            None => thread::sleep(Duration::from_millis(5)),
        }
    }
    None
}

fn wait_event(rx: &mut EventRx) -> Option<IoEvent> {
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        match rx.try_recv() {
            Some(event) => return Some(event),
            None if rx.is_closed() => return None,
            None => thread::sleep(Duration::from_millis(5)),
        }
    }
    None
}

fn wait_until(mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if done() {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!("condition not reached in 3 s");
}

fn wait_written(state: &Arc<Mutex<PortState>>, min: usize) -> Vec<u8> {
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        let written = lock(state).written.clone();
        if written.len() >= min {
            return written;
        }
        thread::sleep(Duration::from_millis(5));
    }
    lock(state).written.clone()
}

fn wait_applied(state: &Arc<Mutex<PortState>>) -> SerialParams {
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if let Some(params) = lock(state).applied.last().cloned() {
            return params;
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!("apply was not called");
}

#[test]
fn close_releases_the_port_without_tick() {
    let (state, open) = open_shared(empty_state());
    let mut session = session();
    let _rx = session.connect_with(SerialParams::default(), open).unwrap();
    assert!(!lock(&state).closed);
    session.close();
    // No tick, no waiting here: close itself joined the thread.
    assert!(lock(&state).closed, "the port was not dropped by close");
    assert!(session.reaping.is_empty());
}

#[test]
fn drop_releases_the_port_without_tick() {
    let (state, open) = open_shared(empty_state());
    let mut session = session();
    let _rx = session.connect_with(SerialParams::default(), open).unwrap();
    drop(session);
    assert!(lock(&state).closed, "the port was not dropped by Drop");
}

#[test]
fn disconnect_stays_non_blocking_and_tick_reaps() {
    let (state, open) = open_shared(PortState {
        read_delay: Duration::from_millis(300),
        ..empty_state()
    });
    let mut session = session();
    let _rx = session.connect_with(SerialParams::default(), open).unwrap();
    let started = Instant::now();
    session.disconnect();
    assert!(started.elapsed() < Duration::from_millis(200));
    assert_eq!(session.reaping.len(), 1);
    wait_until(|| {
        session.tick();
        session.reaping.is_empty()
    });
    assert!(lock(&state).closed);
}

#[test]
fn close_gives_up_on_a_stuck_thread() {
    let (release, hold) = std::sync::mpsc::channel::<()>();
    let stuck = thread::spawn(move || {
        let _ = hold.recv();
    });
    let done = thread::spawn(|| {});
    let started = Instant::now();
    let given_up = join_bounded(vec![done, stuck], Duration::from_millis(100));
    assert_eq!(given_up, 1);
    assert!(started.elapsed() < Duration::from_secs(1));
    let _ = release.send(());
}

#[cfg(target_os = "linux")]
#[test]
fn close_frees_a_pty_slave_that_was_opened_exclusively() {
    use std::os::fd::{FromRawFd, OwnedFd};

    // The master stays open, so TTY_EXCLUSIVE set on the slave survives
    // until the slave is closed by `serialport` (TIOCNXCL on drop).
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
    let _master = unsafe { OwnedFd::from_raw_fd(master) };
    drop(unsafe { OwnedFd::from_raw_fd(slave) });
    let path = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    let params = SerialParams {
        path: path.clone(),
        ..SerialParams::default()
    };

    let mut session = session();
    let _rx = session
        .connect_with(params.clone(), serial::open_port)
        .expect("first open");
    let second = serial::open_port(&params);
    assert!(second.is_err(), "a second open must be refused");
    drop(second);

    session.close();
    let again = serial::open_port(&params);
    assert!(again.is_ok(), "the slave stayed busy after close");
}

/// Apply events until `done` holds or two seconds pass.
fn pump_events(session: &mut Session, rx: &mut EventRx, done: impl Fn(&Session) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && !done(session) {
        match rx.try_recv() {
            Some(event) => session.apply_event(event),
            None => thread::sleep(Duration::from_millis(5)),
        }
    }
}

#[test]
fn tx_does_not_count_bytes_a_write_error_discarded() {
    let (state, open) = open_shared(PortState {
        write_error: true,
        ..empty_state()
    });
    let mut session = session();
    let mut rx = session.connect_with(SerialParams::default(), open).unwrap();
    session
        .apply_input(Input::Bytes(b"abcde".to_vec()))
        .unwrap();
    pump_events(&mut session, &mut rx, |s| s.note().is_some());
    assert!(session.note().is_some());
    assert_eq!(session.tx_bytes(), 0);
    assert!(lock(&state).written.is_empty());
}

#[test]
fn tx_does_not_count_bytes_a_cancel_discarded() {
    let (state, open) = open_shared(PortState {
        allow_write: false,
        ..empty_state()
    });
    let mut session = session();
    let _rx = session.connect_with(SerialParams::default(), open).unwrap();
    session.apply_input(Input::Bytes(b"abc".to_vec())).unwrap();
    session.apply_input(Input::Bytes(b"de".to_vec())).unwrap();
    session.apply_input(Input::Cancel).unwrap();
    thread::sleep(Duration::from_millis(100));
    lock(&state).allow_write = true;
    thread::sleep(Duration::from_millis(100));
    assert_eq!(session.tx_bytes(), 0);
    assert!(lock(&state).written.is_empty());
}

#[test]
fn tx_does_not_count_bytes_the_pending_limit_refused() {
    let (state, open) = open_shared(PortState {
        allow_write: false,
        ..empty_state()
    });
    let mut session = session();
    let mut rx = session.connect_with(SerialParams::default(), open).unwrap();
    let big = serial::MAX_PENDING / 2 + 1;
    session.apply_input(Input::Bytes(vec![b'a'; big])).unwrap();
    session.apply_input(Input::Bytes(vec![b'b'; big])).unwrap();
    pump_events(&mut session, &mut rx, |s| s.note().is_some());
    assert!(session.note().is_some(), "the second input is refused");
    lock(&state).allow_write = true;
    wait_until(|| lock(&state).written.len() == big);
    wait_until(|| session.tx_bytes() == big as u64);
}

#[test]
fn tx_counts_bytes_the_port_accepted() {
    let (state, open) = open_shared(empty_state());
    let mut session = session();
    let _rx = session.connect_with(SerialParams::default(), open).unwrap();
    session.apply_input(Input::Bytes(b"abc".to_vec())).unwrap();
    wait_until(|| lock(&state).written == b"abc");
    wait_until(|| session.tx_bytes() == 3);
}

/// A large send that the port drains slowly, then a disconnect or a
/// reconnect: TX is what the port accepted, not what was queued.
#[test]
fn tx_after_a_disconnect_mid_send_is_what_the_port_accepted() {
    for reconnect in [false, true] {
        let (state, open) = open_shared(PortState {
            write_budget: Some(4110),
            ..empty_state()
        });
        let mut session = session();
        let _rx = session.connect_with(SerialParams::default(), open).unwrap();
        session
            .apply_input(Input::Bytes(vec![b'x'; 1_048_586]))
            .unwrap();
        wait_until(|| lock(&state).written.len() == 4110);
        session.disconnect();
        if reconnect {
            let (_second, open) = open_shared(empty_state());
            let _rx = session.connect_with(SerialParams::default(), open).unwrap();
        }
        session.close();
        assert_eq!(lock(&state).written.len(), 4110);
        assert_eq!(session.tx_bytes(), 4110, "reconnect: {reconnect}");
    }
}

fn begin_opening(session: &mut Session, open: SharedOpen) -> PendingOpen {
    session
        .begin_connect_with(
            SerialParams {
                path: "COM9".into(),
                baud_rate: 115_200,
                ..SerialParams::default()
            },
            open,
        )
        .unwrap()
}

#[test]
fn a_baud_change_while_opening_is_applied_when_the_open_finishes() {
    let (state, open) = open_shared(empty_state());
    let mut session = session();
    let pending = begin_opening(&mut session, open);
    let next = SerialParams {
        baud_rate: 9_600,
        ..session.params().clone()
    };
    session.set_serial_params(next).unwrap();
    assert_eq!(session.params().baud_rate, 9_600);
    assert!(matches!(session.link(), Link::Opening { params } if params.baud_rate == 9_600));
    let opened = pending.open();
    let _rx = session.finish_connect(opened).unwrap();
    assert_eq!(session.params().baud_rate, 9_600);
    assert!(matches!(session.link(), Link::Open { params } if params.baud_rate == 9_600));
    wait_until(|| lock(&state).applied.last().map(|p| p.baud_rate) == Some(9_600));
}

#[test]
fn a_refused_baud_from_the_opening_period_is_reverted() {
    let (_state, open) = open_shared(PortState {
        fail_apply: true,
        ..empty_state()
    });
    let mut session = session();
    let pending = begin_opening(&mut session, open);
    let next = SerialParams {
        baud_rate: 9_600,
        ..session.params().clone()
    };
    session.set_serial_params(next).unwrap();
    let opened = pending.open();
    let mut rx = session.finish_connect(opened).unwrap();
    match wait_event(&mut rx) {
        Some(event @ IoEvent::ApplyFailed(_)) => session.apply_event(event),
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(session.params().baud_rate, 115_200);
}

#[test]
fn a_path_change_while_opening_is_still_refused() {
    let (_state, open) = open_shared(empty_state());
    let mut session = session();
    let _pending = begin_opening(&mut session, open);
    let other = SerialParams {
        path: "COM10".into(),
        ..session.params().clone()
    };
    assert!(session.set_serial_params(other).is_err());
    assert_eq!(session.params().path, "COM9");
}

// ---------------------------------------------------------------------------
// Auto-reconnect, release, worker death, write timeout, paced send, backlog.
// ---------------------------------------------------------------------------

use std::sync::atomic::AtomicBool;

const SEC: Duration = Duration::from_secs(1);

fn com3() -> SerialParams {
    SerialParams {
        path: "COM3".into(),
        ..SerialParams::default()
    }
}

fn lost_read() -> PortState {
    PortState {
        reads: VecDeque::from([Err(io::Error::new(io::ErrorKind::BrokenPipe, "gone"))]),
        ..empty_state()
    }
}

fn reconnecting(interval: Duration) -> Session {
    let mut session = session();
    session.set_reconnect(ReconnectPolicy {
        enabled: true,
        interval,
    });
    session.recovery.probe = Box::new(|_| Readiness::Ready);
    session
}

/// Wait for the `PortLost` of a fake port that was set up to fail, and route
/// it like the frontend does.
fn lose_port(session: &mut Session, rx: &mut EventRx) {
    match wait_event(rx) {
        Some(event @ IoEvent::PortLost(_)) => session.apply_event(event),
        other => panic!("unexpected {other:?}"),
    }
}

fn failing_open(text: &'static str) -> Opener {
    Box::new(move |_| {
        Err(PortError::Io {
            message: text.into(),
        })
    })
}

#[test]
fn a_lost_port_waits_and_is_reopened_when_due() {
    let (_first, open) = open_shared(lost_read());
    let mut session = reconnecting(2 * SEC);
    let mut rx = session.connect_with(com3(), open).unwrap();
    lose_port(&mut session, &mut rx);
    assert!(matches!(
        session.link(),
        Link::Waiting { params, reason: WaitReason::Lost(_) } if params.path == "COM3"
    ));
    assert!(session
        .note()
        .is_some_and(|note| note.severity == Severity::Error));
    assert!(matches!(
        session.apply_input(Input::Bytes(b"x".to_vec())),
        Err(SessionError::NotOpen)
    ));

    let base = Instant::now();
    assert!(
        session
            .due_reopen_with(base, failing_open("unused"))
            .is_none(),
        "interval not over"
    );
    let (second, open) = open_shared(empty_state());
    let pending = session
        .due_reopen_with(base + 3 * SEC, Box::new(open))
        .expect("due after the interval");
    assert!(matches!(session.link(), Link::Opening { .. }));
    assert!(
        session
            .due_reopen_with(base + 10 * SEC, failing_open("unused"))
            .is_none(),
        "one attempt at a time"
    );
    let mut rx = session.finish_connect(pending.open()).unwrap();
    assert!(matches!(session.link(), Link::Open { params } if params.path == "COM3"));
    assert!(session.recovery.wait.is_none());
    assert_eq!(lock(&second).opened_with.as_ref().unwrap().path, "COM3");
    session.apply_input(Input::Bytes(b"hi".to_vec())).unwrap();
    assert_eq!(wait_written(&second, 2), b"hi");
    // The new port is lost again: the policy still applies.
    lock(&second)
        .reads
        .push_back(Err(io::Error::new(io::ErrorKind::BrokenPipe, "again")));
    lose_port(&mut session, &mut rx);
    assert!(matches!(session.link(), Link::Waiting { .. }));
}

#[test]
fn a_failed_retry_stays_waiting_with_the_new_reason() {
    let (_first, open) = open_shared(lost_read());
    let mut session = reconnecting(2 * SEC);
    let mut rx = session.connect_with(com3(), open).unwrap();
    lose_port(&mut session, &mut rx);
    let base = Instant::now();
    let pending = session
        .due_reopen_with(base + 3 * SEC, failing_open("Port not found"))
        .unwrap();
    let error = session
        .finish_connect(pending.open())
        .err()
        .expect("the open fails");
    assert!(matches!(error, OpenError::Port(_)));
    match session.link() {
        Link::Waiting {
            reason: WaitReason::Lost(PortError::Io { message }),
            ..
        } => assert_eq!(message, "Port not found"),
        other => panic!("unexpected {other:?}"),
    }
    assert!(session
        .note()
        .is_some_and(|note| note.text.contains("Port not found")));
    // The next attempt is an interval after the failed one, not at once.
    let (_second, open) = open_shared(empty_state());
    assert!(session
        .due_reopen_with(base + 4 * SEC, failing_open("unused"))
        .is_none());
    let pending = session
        .due_reopen_with(base + 6 * SEC, Box::new(open))
        .expect("an interval after the failed attempt");
    session.finish_connect(pending.open()).unwrap();
    assert!(matches!(session.link(), Link::Open { .. }));
}

#[test]
fn a_missing_or_busy_device_is_not_tried() {
    let (_first, open) = open_shared(lost_read());
    let mut session = reconnecting(SEC);
    let present = Arc::new(AtomicBool::new(false));
    let probe = Arc::clone(&present);
    session.recovery.probe = Box::new(move |_| {
        if probe.load(Ordering::SeqCst) {
            Readiness::Ready
        } else {
            Readiness::NotReady
        }
    });
    let mut rx = session.connect_with(com3(), open).unwrap();
    lose_port(&mut session, &mut rx);
    let base = Instant::now();
    assert!(session
        .due_reopen_with(base + 5 * SEC, failing_open("unused"))
        .is_none());
    present.store(true, Ordering::SeqCst);
    assert!(session
        .due_reopen_with(base + 6 * SEC, failing_open("x"))
        .is_some());
}

#[test]
fn a_device_the_probe_cannot_tell_is_tried_every_few_seconds() {
    let (_first, open) = open_shared(lost_read());
    let mut session = reconnecting(SEC);
    session.recovery.probe = Box::new(|_| Readiness::Unsure);
    let mut rx = session.connect_with(com3(), open).unwrap();
    lose_port(&mut session, &mut rx);
    let base = Instant::now();
    let pending = session
        .due_reopen_with(base + 6 * SEC, failing_open("Port not found"))
        .expect("tried although nothing says the device is there");
    assert!(session.finish_connect(pending.open()).is_err());
    assert!(
        session
            .due_reopen_with(base + 10 * SEC, failing_open("unused"))
            .is_none(),
        "not again before the blind interval is over"
    );
    let (_second, open) = open_shared(empty_state());
    let pending = session
        .due_reopen_with(base + 11 * SEC, Box::new(open))
        .expect("the open decides");
    session.finish_connect(pending.open()).unwrap();
    assert!(matches!(session.link(), Link::Open { .. }));
}

#[test]
fn without_auto_reconnect_a_lost_port_stays_lost() {
    let (_first, open) = open_shared(lost_read());
    let mut session = session();
    session.recovery.probe = Box::new(|_| Readiness::Ready);
    let mut rx = session.connect_with(com3(), open).unwrap();
    lose_port(&mut session, &mut rx);
    assert!(matches!(session.link(), Link::Lost { .. }));
    assert!(session.recovery.wait.is_none());
    let later = Instant::now() + 3600 * SEC;
    assert!(session
        .due_reopen_with(later, failing_open("unused"))
        .is_none());
    assert!(matches!(session.link(), Link::Lost { .. }));
}

#[test]
fn a_failed_first_open_waits_with_auto_reconnect_and_is_reopened() {
    let mut session = reconnecting(2 * SEC);
    let result = session.connect_with(com3(), |_| {
        Err(PortError::Io {
            message: "busy".into(),
        })
    });
    assert!(matches!(result, Err(OpenError::Port(_))));
    match session.link() {
        Link::Waiting {
            params,
            reason: WaitReason::Lost(PortError::Io { message }),
        } => {
            assert_eq!(params.path, "COM3");
            assert_eq!(message, "busy");
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(session
        .note()
        .is_some_and(|note| note.severity == Severity::Error && note.text.contains("busy")));

    let base = Instant::now();
    assert!(session
        .due_reopen_with(base, failing_open("unused"))
        .is_none());
    let (second, open) = open_shared(empty_state());
    let pending = session
        .due_reopen_with(base + 3 * SEC, Box::new(open))
        .expect("due after the interval");
    session.finish_connect(pending.open()).unwrap();
    assert!(matches!(session.link(), Link::Open { params } if params.path == "COM3"));
    assert_eq!(lock(&second).opened_with.as_ref().unwrap().path, "COM3");
}

#[test]
fn a_failed_first_open_wait_is_cancelled_by_a_disconnect() {
    let mut session = reconnecting(SEC);
    let _ = session.connect_with(com3(), |_| {
        Err(PortError::Io {
            message: "busy".into(),
        })
    });
    assert!(matches!(session.link(), Link::Waiting { .. }));
    session.disconnect();
    assert!(matches!(session.link(), Link::Disconnected));
    assert!(session
        .due_reopen_with(Instant::now() + 3600 * SEC, failing_open("unused"))
        .is_none());
}

#[test]
fn a_failed_first_open_stays_disconnected_without_auto_reconnect() {
    let mut session = session();
    session.recovery.probe = Box::new(|_| Readiness::Ready);
    let result = session.connect_with(com3(), |_| {
        Err(PortError::Io {
            message: "busy".into(),
        })
    });
    assert!(matches!(result, Err(OpenError::Port(_))));
    assert!(matches!(session.link(), Link::Disconnected));
    assert!(session.recovery.wait.is_none());
    assert!(session
        .due_reopen_with(Instant::now() + 3600 * SEC, failing_open("unused"))
        .is_none());
}

#[test]
fn switching_the_policy_moves_between_lost_and_waiting() {
    let (_first, open) = open_shared(lost_read());
    let mut session = session();
    let mut rx = session.connect_with(com3(), open).unwrap();
    lose_port(&mut session, &mut rx);
    assert!(matches!(session.link(), Link::Lost { .. }));
    let on = ReconnectPolicy {
        enabled: true,
        interval: SEC,
    };
    session.set_reconnect(on);
    assert_eq!(session.reconnect_policy(), on);
    assert!(matches!(
        session.link(),
        Link::Waiting {
            reason: WaitReason::Lost(_),
            ..
        }
    ));
    session.set_reconnect(ReconnectPolicy::default());
    assert!(matches!(session.link(), Link::Lost { .. }));
    assert!(session.recovery.wait.is_none());
}

#[test]
fn turning_auto_reconnect_off_stops_a_loss_retry_that_is_running() {
    let (_first, open) = open_shared(lost_read());
    let mut session = reconnecting(SEC);
    let mut rx = session.connect_with(com3(), open).unwrap();
    lose_port(&mut session, &mut rx);
    let pending = session
        .due_reopen_with(Instant::now() + 60 * SEC, failing_open("Port not found"))
        .unwrap();
    assert!(matches!(session.link(), Link::Opening { .. }));
    session.set_reconnect(ReconnectPolicy::default());
    let result = session.finish_connect(pending.open());
    assert!(matches!(result, Err(OpenError::Port(_))));
    match session.link() {
        Link::Lost {
            error: PortError::Io { message },
            ..
        } => assert_eq!(message, "Port not found"),
        other => panic!("unexpected {other:?}"),
    }
    assert!(session.recovery.wait.is_none());
    assert!(session
        .due_reopen_with(Instant::now() + 3600 * SEC, failing_open("unused"))
        .is_none());
}

#[test]
fn a_hand_over_keeps_waiting_when_auto_reconnect_is_off() {
    let (_first, open) = open_shared(empty_state());
    let mut session = session();
    session.recovery.probe = Box::new(|_| Readiness::Ready);
    let _rx = session.connect_with(com3(), open).unwrap();
    session.release(Duration::ZERO).unwrap();
    let pending = session
        .due_reopen_with(Instant::now() + 60 * SEC, failing_open("busy"))
        .unwrap();
    assert!(session.finish_connect(pending.open()).is_err());
    // The other program still has the port: still waiting, whatever the
    // policy says, also after the policy is switched.
    assert!(matches!(session.link(), Link::Waiting { .. }));
    session.set_reconnect(ReconnectPolicy::default());
    assert!(matches!(session.link(), Link::Waiting { .. }));
    let (_second, open) = open_shared(empty_state());
    let pending = session
        .due_reopen_with(Instant::now() + 3600 * SEC, Box::new(open))
        .expect("tried again");
    session.finish_connect(pending.open()).unwrap();
    assert!(matches!(session.link(), Link::Open { .. }));
}

#[test]
fn a_disconnect_cancels_waiting_and_a_running_retry() {
    let (_first, open) = open_shared(lost_read());
    let mut session = reconnecting(SEC);
    let mut rx = session.connect_with(com3(), open).unwrap();
    lose_port(&mut session, &mut rx);
    session.disconnect();
    assert!(matches!(session.link(), Link::Disconnected));
    assert!(session
        .due_reopen_with(Instant::now() + 60 * SEC, failing_open("x"))
        .is_none());

    let (_second, open) = open_shared(lost_read());
    let mut rx = session.connect_with(com3(), open).unwrap();
    lose_port(&mut session, &mut rx);
    let (state, open) = open_shared(empty_state());
    let pending = session
        .due_reopen_with(Instant::now() + 60 * SEC, Box::new(open))
        .unwrap();
    session.disconnect();
    let result = session.finish_connect(pending.open());
    assert!(matches!(result, Err(OpenError::Cancelled)));
    assert!(matches!(session.link(), Link::Disconnected));
    assert!(lock(&state).closed, "the overtaken open is closed again");
}

#[test]
fn release_closes_the_port_and_reopens_after_the_settle_time() {
    let (state, open) = open_shared(empty_state());
    let mut session = session();
    let free = Arc::new(AtomicBool::new(true));
    let probe = Arc::clone(&free);
    session.recovery.probe = Box::new(move |_| {
        if probe.load(Ordering::SeqCst) {
            Readiness::Ready
        } else {
            Readiness::NotReady
        }
    });
    let _rx = session.connect_with(com3(), open).unwrap();
    session.release(3 * SEC).unwrap();
    assert!(matches!(
        session.link(),
        Link::Waiting {
            reason: WaitReason::Released,
            ..
        }
    ));
    wait_until(|| lock(&state).closed);
    assert!(matches!(
        session.apply_input(Input::Bytes(b"x".to_vec())),
        Err(SessionError::NotOpen)
    ));

    let base = Instant::now();
    assert!(
        session.due_reopen_with(base, failing_open("x")).is_none(),
        "free just now"
    );
    free.store(false, Ordering::SeqCst);
    assert!(session
        .due_reopen_with(base + SEC, failing_open("x"))
        .is_none());
    free.store(true, Ordering::SeqCst);
    // Free again from 1.5 s on: the settle time counts from there.
    assert!(session
        .due_reopen_with(base + SEC * 3 / 2, failing_open("x"))
        .is_none());
    assert!(
        session
            .due_reopen_with(base + 4 * SEC, failing_open("x"))
            .is_none(),
        "2.5 s free"
    );
    let (second, open) = open_shared(empty_state());
    let pending = session
        .due_reopen_with(base + SEC * 9 / 2, Box::new(open))
        .expect("3 s free");
    session.finish_connect(pending.open()).unwrap();
    assert!(matches!(session.link(), Link::Open { .. }));
    assert_eq!(lock(&second).opened_with.as_ref().unwrap().path, "COM3");
}

#[test]
fn release_works_while_opening_or_lost_and_not_while_disconnected() {
    let mut session = session();
    assert_eq!(session.release(SEC), Err(SessionError::NotOpen));

    let (state, open) = open_shared(empty_state());
    let pending = begin_opening(&mut session, open);
    session.release(SEC).unwrap();
    assert!(matches!(
        session.link(),
        Link::Waiting {
            reason: WaitReason::Released,
            ..
        }
    ));
    assert!(matches!(
        session.finish_connect(pending.open()),
        Err(OpenError::Cancelled)
    ));
    assert!(lock(&state).closed);
    assert!(matches!(session.link(), Link::Waiting { .. }));

    session.disconnect();
    let (_first, open) = open_shared(lost_read());
    let mut rx = session.connect_with(com3(), open).unwrap();
    lose_port(&mut session, &mut rx);
    assert!(matches!(session.link(), Link::Lost { .. }));
    session.release(SEC).unwrap();
    assert!(matches!(
        session.link(),
        Link::Waiting {
            reason: WaitReason::Released,
            ..
        }
    ));
}

#[test]
fn a_port_thread_that_died_without_port_lost_is_treated_as_lost() {
    for reconnect in [false, true] {
        let (_state, open) = open_shared(PortState {
            panic_read: true,
            ..empty_state()
        });
        let mut session = if reconnect {
            reconnecting(SEC)
        } else {
            session()
        };
        let mut rx = session.connect_with(com3(), open).unwrap();
        wait_until(|| {
            session.poll_events(&mut rx, 1024);
            !matches!(session.link(), Link::Open { .. })
        });
        if reconnect {
            assert!(matches!(session.link(), Link::Waiting { .. }));
        } else {
            assert!(matches!(session.link(), Link::Lost { .. }));
        }
        let note = session.note().expect("the loss is reported");
        assert!(note.text.contains("ended unexpectedly"), "{note:?}");
    }
}

#[test]
fn poll_events_applies_data_and_keeps_a_healthy_port_open() {
    let (_state, open) = open_shared(PortState {
        reads: VecDeque::from([Ok(b"hi".to_vec())]),
        ..empty_state()
    });
    let mut session = session();
    let mut rx = session.connect_with(com3(), open).unwrap();
    wait_until(|| {
        session.poll_events(&mut rx, 1024);
        visible(&session) == "hi"
    });
    assert!(matches!(session.link(), Link::Open { .. }));
}

#[test]
fn looking_for_a_closed_channel_never_loses_an_event() {
    let (mut data_tx, data_rx) = futures_channel::mpsc::channel(4);
    let (status_tx, status_rx) = futures_channel::mpsc::unbounded();
    let mut rx = EventRx::new(serial::Channels {
        data: data_rx,
        status: status_rx,
    });
    assert!(!rx.is_closed(), "open and empty");
    data_tx.try_send(IoEvent::Data(b"x".to_vec())).unwrap();
    assert!(!rx.is_closed(), "open, one event queued");
    drop(data_tx);
    drop(status_tx);
    assert!(!rx.is_closed(), "closed but the event is not delivered yet");
    assert_eq!(rx.try_recv(), Some(IoEvent::Data(b"x".to_vec())));
    assert!(rx.is_closed());
    assert_eq!(rx.try_recv(), None);
}

#[test]
fn a_port_that_takes_no_byte_for_the_write_timeout_loses_the_rest() {
    let (state, open) = open_shared(PortState {
        allow_write: false,
        write_timeout: Duration::from_millis(60),
        ..empty_state()
    });
    let mut session = session();
    let mut rx = session.connect_with(com3(), open).unwrap();
    session.apply_input(Input::Bytes(b"abc".to_vec())).unwrap();
    pump_events(&mut session, &mut rx, |s| s.note().is_some());
    let note = session.note().expect("the stalled write is reported");
    assert!(note.text.contains("timed out"), "{note:?}");
    assert!(note.text.contains("3 bytes"), "{note:?}");
    // The port works again; the dropped bytes do not come back.
    lock(&state).allow_write = true;
    session.apply_input(Input::Bytes(b"x".to_vec())).unwrap();
    assert_eq!(wait_written(&state, 1), b"x");
    thread::sleep(Duration::from_millis(50));
    assert_eq!(lock(&state).written, b"x");
}

#[test]
fn close_releases_the_port_while_a_write_is_stuck() {
    let (state, open) = open_shared(PortState {
        allow_write: false,
        ..empty_state()
    });
    let mut session = session();
    let _rx = session.connect_with(com3(), open).unwrap();
    session
        .apply_input(Input::Bytes(vec![b'a'; 100_000]))
        .unwrap();
    thread::sleep(Duration::from_millis(30));
    session.close();
    assert!(lock(&state).closed, "the thread let go of the port");
    assert!(lock(&state).written.is_empty());
}

fn write_gaps(state: &Arc<Mutex<PortState>>) -> Vec<Duration> {
    let guard = lock(state);
    guard
        .writes
        .windows(2)
        .map(|pair| pair[1].0.duration_since(pair[0].0))
        .collect()
}

#[test]
fn a_paced_send_waits_the_character_delay_between_bytes() {
    let (state, open) = open_shared(empty_state());
    let mut session = session();
    let _rx = session.connect_with(com3(), open).unwrap();
    let delay = Duration::from_millis(40);
    assert_eq!(
        session.send_paced(b"abc".to_vec(), delay, Duration::ZERO),
        Ok(3)
    );
    assert_eq!(wait_written(&state, 3), b"abc");
    let sizes: Vec<usize> = lock(&state)
        .writes
        .iter()
        .map(|(_, count)| *count)
        .collect();
    assert_eq!(sizes, [1, 1, 1]);
    for gap in write_gaps(&state) {
        assert!(gap >= delay, "{gap:?}");
    }
    wait_until(|| session.tx_bytes() == 3);
}

#[test]
fn a_paced_send_waits_the_line_delay_after_each_newline() {
    let cases = [
        (TransmitNewline::Cr, &b"ab\rcd\r"[..], 3usize),
        (TransmitNewline::Lf, &b"ab\ncd\n"[..], 3),
        (TransmitNewline::CrLf, &b"a\r\nb\r\n"[..], 3),
    ];
    for (transmit, bytes, line) in cases {
        let (state, open) = open_shared(empty_state());
        let mut session = session();
        session.set_newline(Newline {
            receive: ReceiveNewline::Cr,
            transmit,
        });
        let _rx = session.connect_with(com3(), open).unwrap();
        let delay = Duration::from_millis(80);
        session
            .send_paced(bytes.to_vec(), Duration::ZERO, delay)
            .unwrap();
        assert_eq!(wait_written(&state, bytes.len()), bytes, "{transmit:?}");
        let sizes: Vec<usize> = lock(&state)
            .writes
            .iter()
            .map(|(_, count)| *count)
            .collect();
        assert_eq!(sizes, [line, line], "a line per step with {transmit:?}");
        assert!(write_gaps(&state)[0] >= delay, "{transmit:?}");
    }
}

#[test]
fn text_typed_during_a_paced_send_stays_behind_it() {
    let (state, open) = open_shared(empty_state());
    let mut session = session();
    let _rx = session.connect_with(com3(), open).unwrap();
    session
        .send_paced(b"ab".to_vec(), Duration::from_millis(40), Duration::ZERO)
        .unwrap();
    session.apply_input(Input::Bytes(b"Z".to_vec())).unwrap();
    assert_eq!(wait_written(&state, 3), b"abZ");
}

#[test]
fn cancel_and_disconnect_end_a_paced_send() {
    for use_cancel in [true, false] {
        let (state, open) = open_shared(empty_state());
        let mut session = session();
        let _rx = session.connect_with(com3(), open).unwrap();
        session
            .send_paced(
                b"abcdefgh".to_vec(),
                Duration::from_millis(60),
                Duration::ZERO,
            )
            .unwrap();
        wait_written(&state, 1);
        if use_cancel {
            session.apply_input(Input::Cancel).unwrap();
        } else {
            session.disconnect();
        }
        thread::sleep(Duration::from_millis(100));
        let seen = lock(&state).written.len();
        assert!(seen < 8, "cancel: {use_cancel}, sent {seen}");
        thread::sleep(Duration::from_millis(300));
        assert_eq!(
            lock(&state).written.len(),
            seen,
            "nothing more after the end"
        );
        assert!(lock(&state).written.starts_with(b"a"));
    }
}

#[test]
fn a_paced_send_without_delays_is_a_plain_write_and_needs_an_open_port() {
    let mut session = session();
    assert_eq!(
        session.send_paced(b"x".to_vec(), SEC, SEC),
        Err(SessionError::NotOpen)
    );
    let (state, open) = open_shared(empty_state());
    let _rx = session.connect_with(com3(), open).unwrap();
    assert_eq!(session.send_paced(Vec::new(), SEC, SEC), Ok(0));
    assert_eq!(
        session.send_paced(b"hello".to_vec(), Duration::ZERO, Duration::ZERO),
        Ok(5)
    );
    assert_eq!(wait_written(&state, 5), b"hello");
    let too_big = vec![0u8; serial::MAX_PENDING + 1];
    assert!(matches!(
        session.send_paced(too_big, SEC, SEC),
        Err(SessionError::TooLarge { .. })
    ));
}

fn paste_session(local_echo: bool) -> (Arc<Mutex<PortState>>, Session) {
    let (state, open) = open_shared(empty_state());
    let mut session = Session::new(SessionConfig {
        encoding: SessionEncoding::ShiftJis,
        newline: Newline {
            receive: ReceiveNewline::Cr,
            transmit: TransmitNewline::CrLf,
        },
        local_echo,
        ..SessionConfig::default()
    });
    let _rx = session.connect_with(com3(), open).unwrap();
    session.apply_rx(b"\x1b[?2004h");
    (state, session)
}

#[test]
fn a_paced_paste_sends_the_bytes_of_the_plain_paste_and_echoes_alike() {
    let text = "ab\ncd\u{3042}";
    let (plain_state, mut plain) = paste_session(true);
    let queued = plain.paste(text).unwrap();
    let expected = b"\x1b[200~ab\r\ncd\x82\xa0\x1b[201~".to_vec();
    assert_eq!(queued, expected.len());
    assert_eq!(wait_written(&plain_state, queued), expected);

    let (paced_state, mut paced) = paste_session(true);
    let delay = Duration::from_millis(1);
    assert_eq!(paced.paste_paced(text, delay, delay), Ok(queued));
    assert_eq!(wait_written(&paced_state, queued), expected);
    assert_eq!(visible_rows(&paced), visible_rows(&plain));
    assert_eq!(visible_rows(&paced)[1], "cd\u{3042}");

    let (silent_state, mut silent) = paste_session(false);
    silent.paste_paced(text, delay, delay).unwrap();
    assert_eq!(wait_written(&silent_state, queued), expected);
    assert!(visible_rows(&silent).iter().all(String::is_empty));
}

#[test]
fn a_paste_is_paced_only_with_a_non_zero_delay() {
    let sizes = |state: &Arc<Mutex<PortState>>| -> Vec<usize> {
        lock(state).writes.iter().map(|(_, count)| *count).collect()
    };
    let (state, mut session) = paste_session(false);
    session
        .paste_paced("abc", Duration::ZERO, Duration::ZERO)
        .unwrap();
    let total = b"\x1b[200~abc\x1b[201~".len();
    wait_written(&state, total);
    assert_eq!(sizes(&state), [total], "one write without a delay");

    let (state, mut session) = paste_session(false);
    session
        .paste_paced("abc", Duration::from_millis(1), Duration::ZERO)
        .unwrap();
    wait_written(&state, total);
    assert_eq!(
        sizes(&state),
        vec![1; total],
        "a write per byte with a delay"
    );
}

#[test]
fn a_failed_paced_paste_does_not_echo() {
    let mut closed = Session::new(SessionConfig {
        local_echo: true,
        ..SessionConfig::default()
    });
    assert_eq!(
        closed.paste_paced("zzz", SEC, SEC),
        Err(SessionError::NotOpen)
    );
    assert!(!visible(&closed).contains("zzz"));
    let (_state, mut session) = paste_session(true);
    assert!(matches!(
        session.paste_paced("\u{1F600}", SEC, SEC),
        Err(SessionError::Unmappable { .. })
    ));
}

/// A port thread that is slow to read drains its command channel only a few
/// commands at a time.
fn slow_port() -> PortState {
    PortState {
        read_delay: Duration::from_millis(50),
        ..empty_state()
    }
}

#[test]
fn a_full_command_queue_holds_input_back_instead_of_dropping_it() {
    let (state, open) = open_shared(slow_port());
    let mut session = session();
    let _rx = session.connect_with(com3(), open).unwrap();
    for byte in 0..100u8 {
        session.apply_input(Input::Bytes(vec![byte])).unwrap();
    }
    let held = session.worker.as_ref().unwrap().backlog_bytes();
    assert!(held > 0, "more than the channel holds was queued");
    // A terminal reply joins the backlog in order, too.
    session.apply_rx(b"\x1b[5n");
    assert!(session.note().is_none(), "{:?}", session.note());
    let mut expected: Vec<u8> = (0..100u8).collect();
    expected.extend_from_slice(b"\x1b[0n");
    wait_until(|| {
        session.tick();
        lock(&state).written.len() == expected.len()
    });
    assert_eq!(lock(&state).written, expected);
}

#[test]
fn input_is_refused_only_when_the_backlog_itself_is_full() {
    let (_state, open) = open_shared(PortState {
        read_delay: Duration::from_millis(100),
        ..empty_state()
    });
    let mut session = session();
    let _rx = session.connect_with(com3(), open).unwrap();
    let mut accepted = 0;
    let mut refused = Vec::new();
    for byte in 0..400u16 {
        match session.apply_input(Input::Bytes(vec![byte as u8])) {
            Ok(()) => accepted += 1,
            Err(error) => refused.push(error),
        }
    }
    assert!(
        accepted >= 288,
        "channel (32) plus backlog (256), got {accepted}"
    );
    assert!(!refused.is_empty());
    assert!(refused.iter().all(|error| *error == SessionError::Busy));
    session.close();
}

#[test]
fn replies_of_a_screen_operation_are_sent_and_notes_shown() {
    let (state, open) = open_shared(empty_state());
    let mut session = session();
    session.route_outcome(vec!["quiet".into()], vec![b"x".to_vec()], true);
    assert!(session.note().is_some_and(|note| note.text == "quiet"));
    session.clear_note();
    // No port: a reply is dropped silently when the caller says nobody is
    // there to answer, and reported otherwise.
    session.route_outcome(Vec::new(), vec![b"x".to_vec()], true);
    assert!(session.note().is_none());
    session.route_outcome(Vec::new(), vec![b"x".to_vec()], false);
    assert!(session.note().is_some());
    let _rx = session.connect_with(com3(), open).unwrap();
    session.route_outcome(Vec::new(), vec![b"\x1b[0n".to_vec()], true);
    assert_eq!(wait_written(&state, 4), b"\x1b[0n");
}

// ---------------------------------------------------------------------------
// Keys, mouse, focus and device events.

fn key_config() -> SessionConfig {
    SessionConfig {
        newline: Newline {
            receive: ReceiveNewline::Cr,
            transmit: TransmitNewline::Cr,
        },
        ..SessionConfig::default()
    }
}

/// Open a port, let the screen see `setup`, send `inputs`, and expect
/// exactly `expected` on the wire.
fn assert_sent(config: SessionConfig, setup: &[u8], inputs: Vec<Input>, expected: &[u8]) {
    let (state, open) = open_shared(empty_state());
    let mut session = Session::new(config);
    let _rx = session.connect_with(SerialParams::default(), open).unwrap();
    session.apply_rx(setup);
    for input in inputs {
        session.apply_input(input).unwrap();
    }
    assert_eq!(wait_written(&state, expected.len()), expected);
}

fn keys(keys: impl IntoIterator<Item = KeyInput>) -> Vec<Input> {
    keys.into_iter().map(Input::Key).collect()
}

fn mods(shift: bool, alt: bool, ctrl: bool) -> Modifiers {
    Modifiers { shift, alt, ctrl }
}

const NO_MODS: Modifiers = Modifiers {
    shift: false,
    alt: false,
    ctrl: false,
};

#[test]
fn editing_and_function_keys_use_xterm_sequences() {
    let table: Vec<(KeyInput, &[u8])> = vec![
        (KeyInput::BackTab, b"\x1b[Z"),
        (KeyInput::Insert, b"\x1b[2~"),
        (KeyInput::Delete, b"\x1b[3~"),
        (KeyInput::PageUp, b"\x1b[5~"),
        (KeyInput::PageDown, b"\x1b[6~"),
        (KeyInput::Function(1), b"\x1bOP"),
        (KeyInput::Function(4), b"\x1bOS"),
        (KeyInput::Function(5), b"\x1b[15~"),
        (KeyInput::Function(10), b"\x1b[21~"),
        (KeyInput::Function(12), b"\x1b[24~"),
        (KeyInput::Function(13), b"\x1b[25~"),
        (KeyInput::Function(14), b"\x1b[26~"),
        (KeyInput::Function(15), b"\x1b[28~"),
        (KeyInput::Function(16), b"\x1b[29~"),
        (KeyInput::Function(17), b"\x1b[31~"),
        (KeyInput::Function(18), b"\x1b[32~"),
        (KeyInput::Function(19), b"\x1b[33~"),
        (KeyInput::Function(20), b"\x1b[34~"),
    ];
    let (inputs, expected): (Vec<_>, Vec<_>) = table.into_iter().unzip();
    assert_sent(key_config(), b"", keys(inputs), &expected.concat());
}

#[test]
fn keys_without_a_sequence_send_nothing() {
    let (state, open) = open_shared(empty_state());
    let mut session = Session::new(key_config());
    let _rx = session.connect_with(SerialParams::default(), open).unwrap();
    for key in [KeyInput::Function(0), KeyInput::Function(21)] {
        session.apply_input(Input::Key(key)).unwrap();
    }
    session.apply_input(Input::Bytes(b"!".to_vec())).unwrap();
    assert_eq!(wait_written(&state, 1), b"!");
}

#[test]
fn modifiers_use_the_xterm_csi_parameter() {
    let table: Vec<(KeyInput, &[u8])> = vec![
        (
            KeyInput::Arrow(Direction::Up).with_mods(mods(true, false, false)),
            b"\x1b[1;2A",
        ),
        (
            KeyInput::Arrow(Direction::Right).with_mods(mods(false, false, true)),
            b"\x1b[1;5C",
        ),
        (
            KeyInput::Arrow(Direction::Left).with_mods(mods(false, true, false)),
            b"\x1b[1;3D",
        ),
        (
            KeyInput::Home.with_mods(mods(true, true, true)),
            b"\x1b[1;8H",
        ),
        (
            KeyInput::End.with_mods(mods(false, false, true)),
            b"\x1b[1;5F",
        ),
        (
            KeyInput::Insert.with_mods(mods(true, false, false)),
            b"\x1b[2;2~",
        ),
        (
            KeyInput::Delete.with_mods(mods(false, false, true)),
            b"\x1b[3;5~",
        ),
        (
            KeyInput::PageUp.with_mods(mods(false, true, false)),
            b"\x1b[5;3~",
        ),
        (
            KeyInput::PageDown.with_mods(mods(false, true, true)),
            b"\x1b[6;7~",
        ),
        (
            KeyInput::Function(1).with_mods(mods(true, false, false)),
            b"\x1b[1;2P",
        ),
        (
            KeyInput::Function(4).with_mods(mods(false, false, true)),
            b"\x1b[1;5S",
        ),
        (
            KeyInput::Function(5).with_mods(mods(false, false, true)),
            b"\x1b[15;5~",
        ),
        (
            KeyInput::Function(12).with_mods(mods(true, false, false)),
            b"\x1b[24;2~",
        ),
        (
            KeyInput::Function(20).with_mods(mods(true, false, false)),
            b"\x1b[34;2~",
        ),
    ];
    let (inputs, expected): (Vec<_>, Vec<_>) = table.into_iter().unzip();
    assert_sent(key_config(), b"", keys(inputs), &expected.concat());
}

#[test]
fn modified_cursor_keys_ignore_application_cursor_mode() {
    let inputs = keys([
        KeyInput::Arrow(Direction::Up).with_mods(mods(false, false, true)),
        KeyInput::Arrow(Direction::Up),
    ]);
    assert_sent(key_config(), b"\x1b[?1h", inputs, b"\x1b[1;5A\x1bOA");
}

#[test]
fn no_modifier_leaves_the_key_alone() {
    assert_eq!(KeyInput::Home.with_mods(NO_MODS), KeyInput::Home);
    let nested = KeyInput::Arrow(Direction::Down)
        .with_mods(mods(true, false, false))
        .with_mods(mods(false, false, true));
    assert_sent(key_config(), b"", keys([nested]), b"\x1b[1;6B");
}

#[test]
fn alt_puts_an_escape_in_front_of_any_key() {
    let table: Vec<(KeyInput, &[u8])> = vec![
        (KeyInput::Alt('x'), b"\x1bx"),
        (
            KeyInput::Char('x').with_mods(mods(false, true, false)),
            b"\x1bx",
        ),
        (
            KeyInput::Enter.with_mods(mods(false, true, false)),
            b"\x1b\r",
        ),
        (KeyInput::Tab.with_mods(mods(false, true, false)), b"\x1b\t"),
        (
            KeyInput::Escape.with_mods(mods(false, true, false)),
            b"\x1b\x1b",
        ),
        (
            KeyInput::Backspace.with_mods(mods(false, true, false)),
            b"\x1b\x08",
        ),
        (
            KeyInput::Char('c').with_mods(mods(false, true, true)),
            b"\x1b\x03",
        ),
        (
            KeyInput::Ctrl('c').with_mods(mods(false, true, false)),
            b"\x1b\x03",
        ),
        (KeyInput::Tab.with_mods(mods(true, false, false)), b"\x1b[Z"),
    ];
    let (inputs, expected): (Vec<_>, Vec<_>) = table.into_iter().unzip();
    assert_sent(key_config(), b"", keys(inputs), &expected.concat());
}

#[test]
fn ctrl_on_a_character_sends_its_control_code() {
    let inputs = keys([KeyInput::Char('a').with_mods(mods(false, false, true))]);
    assert_sent(key_config(), b"", inputs, &[0x01]);
    let (_state, open) = open_shared(empty_state());
    let mut session = Session::new(key_config());
    let _rx = session.connect_with(SerialParams::default(), open).unwrap();
    let error = session
        .apply_input(Input::Key(
            KeyInput::Char('é').with_mods(mods(false, false, true)),
        ))
        .unwrap_err();
    assert_eq!(error, SessionError::NoControlCode { ch: 'é' });
}

#[test]
fn alt_character_uses_the_session_encoding() {
    let config = SessionConfig {
        encoding: SessionEncoding::ShiftJis,
        ..key_config()
    };
    assert_sent(config, b"", keys([KeyInput::Alt('あ')]), b"\x1b\x82\xA0");
}

#[test]
fn home_and_end_follow_application_cursor_mode() {
    let inputs = || keys([KeyInput::Home, KeyInput::End]);
    assert_sent(key_config(), b"", inputs(), b"\x1b[H\x1b[F");
    assert_sent(key_config(), b"\x1b[?1h", inputs(), b"\x1bOH\x1bOF");
}

#[test]
fn the_keypad_sends_characters_until_the_application_keypad_mode() {
    let pad = [
        KeypadKey::Digit(0),
        KeypadKey::Digit(5),
        KeypadKey::Digit(9),
        KeypadKey::Decimal,
        KeypadKey::Plus,
        KeypadKey::Minus,
        KeypadKey::Multiply,
        KeypadKey::Divide,
        KeypadKey::Enter,
        KeypadKey::Digit(10),
    ];
    let inputs = || keys(pad.map(KeyInput::Keypad));
    assert_sent(key_config(), b"", inputs(), b"059.+-*/\r");
    assert_sent(
        key_config(),
        b"\x1b=",
        inputs(),
        b"\x1bOp\x1bOu\x1bOy\x1bOn\x1bOk\x1bOm\x1bOj\x1bOo\x1bOM",
    );
    // DECKPNM puts the characters back.
    assert_sent(key_config(), b"\x1b=\x1b>", inputs(), b"059.+-*/\r");
}

#[test]
fn backspace_follows_the_setting() {
    let backspace = |key| SessionConfig {
        backspace: key,
        ..key_config()
    };
    let inputs = || {
        keys([
            KeyInput::Backspace,
            KeyInput::Backspace.with_mods(mods(false, true, false)),
        ])
    };
    assert_sent(key_config(), b"", inputs(), b"\x08\x1b\x08");
    assert_sent(backspace(BackspaceKey::Bs), b"", inputs(), b"\x08\x1b\x08");
    assert_sent(backspace(BackspaceKey::Del), b"", inputs(), b"\x7f\x1b\x7f");
}

fn mouse(kind: MouseKind, column: usize, row: usize) -> MouseReport {
    MouseReport {
        kind,
        column,
        row,
        shift: false,
        alt: false,
        ctrl: false,
    }
}

fn modes(mouse: crate::screen::MouseMode, encoding: crate::screen::MouseEncoding) -> TermModes {
    TermModes {
        mouse,
        mouse_encoding: encoding,
        ..TermModes::default()
    }
}

#[test]
fn sgr_mouse_reports_carry_the_button_modifiers_and_release() {
    use crate::screen::{MouseEncoding::Sgr, MouseMode::AnyEvent};
    let any = modes(AnyEvent, Sgr);
    let encode = |report| encode_mouse(report, &any).map(|bytes| String::from_utf8(bytes).unwrap());
    let left = MouseButton::Left;
    assert_eq!(
        encode(mouse(MouseKind::Press(left), 0, 0)).as_deref(),
        Some("\x1b[<0;1;1M")
    );
    assert_eq!(
        encode(mouse(MouseKind::Release(left), 9, 4)).as_deref(),
        Some("\x1b[<0;10;5m")
    );
    assert_eq!(
        encode(mouse(MouseKind::Press(MouseButton::Middle), 1, 1)).as_deref(),
        Some("\x1b[<1;2;2M")
    );
    assert_eq!(
        encode(mouse(MouseKind::Release(MouseButton::Right), 1, 1)).as_deref(),
        Some("\x1b[<2;2;2m")
    );
    let all_mods = MouseReport {
        shift: true,
        alt: true,
        ctrl: true,
        ..mouse(MouseKind::Press(MouseButton::Right), 0, 0)
    };
    assert_eq!(encode(all_mods).as_deref(), Some("\x1b[<30;1;1M"));
    assert_eq!(
        encode(mouse(MouseKind::Drag(left), 2, 3)).as_deref(),
        Some("\x1b[<32;3;4M")
    );
    assert_eq!(
        encode(mouse(MouseKind::Move, 2, 3)).as_deref(),
        Some("\x1b[<35;3;4M")
    );
    assert_eq!(
        encode(mouse(MouseKind::WheelUp, 0, 0)).as_deref(),
        Some("\x1b[<64;1;1M")
    );
    assert_eq!(
        encode(mouse(MouseKind::WheelDown, 0, 0)).as_deref(),
        Some("\x1b[<65;1;1M")
    );
    // SGR has no position limit.
    assert_eq!(
        encode(mouse(MouseKind::Press(left), 4999, 2999)).as_deref(),
        Some("\x1b[<0;5000;3000M")
    );
}

#[test]
fn default_mouse_reports_are_three_bytes_and_stop_at_223() {
    use crate::screen::{MouseEncoding, MouseMode::Normal};
    let normal = modes(Normal, MouseEncoding::Default);
    let left = MouseButton::Left;
    assert_eq!(
        encode_mouse(mouse(MouseKind::Press(left), 0, 0), &normal),
        Some(vec![0x1B, b'[', b'M', 32, 33, 33])
    );
    // A release cannot name its button.
    assert_eq!(
        encode_mouse(mouse(MouseKind::Release(MouseButton::Right), 4, 6), &normal),
        Some(vec![0x1B, b'[', b'M', 32 + 3, 32 + 5, 32 + 7])
    );
    assert_eq!(
        encode_mouse(mouse(MouseKind::WheelDown, 0, 0), &normal),
        Some(vec![0x1B, b'[', b'M', 32 + 65, 33, 33])
    );
    let ctrl_right = MouseReport {
        ctrl: true,
        alt: true,
        ..mouse(MouseKind::Press(MouseButton::Right), 0, 0)
    };
    assert_eq!(
        encode_mouse(ctrl_right, &normal),
        Some(vec![0x1B, b'[', b'M', 32 + 2 + 8 + 16, 33, 33])
    );
    // Column 222 is position 223 (byte 255), the last one that fits.
    assert_eq!(
        encode_mouse(mouse(MouseKind::Press(left), 222, 222), &normal),
        Some(vec![0x1B, b'[', b'M', 32, 255, 255])
    );
    assert_eq!(
        encode_mouse(mouse(MouseKind::Press(left), 223, 0), &normal),
        None
    );
    assert_eq!(
        encode_mouse(mouse(MouseKind::Press(left), 0, 223), &normal),
        None
    );
}

#[test]
fn utf8_mouse_reports_reach_position_2015() {
    use crate::screen::{MouseEncoding::Utf8, MouseMode::Normal};
    let utf8 = modes(Normal, Utf8);
    let left = MouseButton::Left;
    assert_eq!(
        encode_mouse(mouse(MouseKind::Press(left), 0, 0), &utf8),
        Some(vec![0x1B, b'[', b'M', 32, 33, 33])
    );
    // Position 223 is U+00FF, two bytes; position 2015 is U+07FF.
    assert_eq!(
        encode_mouse(mouse(MouseKind::Press(left), 222, 2014), &utf8),
        Some(vec![0x1B, b'[', b'M', 32, 0xC3, 0xBF, 0xDF, 0xBF])
    );
    assert_eq!(
        encode_mouse(mouse(MouseKind::Press(left), 2015, 0), &utf8),
        None
    );
}

#[test]
fn a_position_beyond_the_integer_range_saturates_instead_of_overflowing() {
    use crate::screen::MouseEncoding::{Default as Legacy, Sgr, Utf8};
    use crate::screen::MouseMode::Normal;
    let press = MouseKind::Press(MouseButton::Left);
    let huge = mouse(press, usize::MAX, usize::MAX);
    assert_eq!(
        encode_mouse(huge, &modes(Normal, Sgr)),
        Some(format!("\x1b[<0;{0};{0}M", usize::MAX).into_bytes())
    );
    assert_eq!(encode_mouse(huge, &modes(Normal, Legacy)), None);
    assert_eq!(encode_mouse(huge, &modes(Normal, Utf8)), None);
}

#[test]
fn the_mouse_mode_decides_which_events_are_reported() {
    use crate::screen::MouseEncoding::Sgr;
    use crate::screen::MouseMode::{AnyEvent, ButtonEvent, Normal, Off, X10};
    let left = MouseButton::Left;
    let kinds = [
        MouseKind::Press(left),
        MouseKind::Release(left),
        MouseKind::Drag(left),
        MouseKind::Move,
        MouseKind::WheelUp,
    ];
    let reported =
        |mode| kinds.map(|kind| encode_mouse(mouse(kind, 0, 0), &modes(mode, Sgr)).is_some());
    assert_eq!(reported(Off), [false; 5]);
    assert_eq!(reported(X10), [true, false, false, false, false]);
    assert_eq!(reported(Normal), [true, true, false, false, true]);
    assert_eq!(reported(ButtonEvent), [true, true, true, false, true]);
    assert_eq!(reported(AnyEvent), [true; 5]);
    // X10 reports a press without its modifiers.
    let ctrl = MouseReport {
        ctrl: true,
        ..mouse(MouseKind::Press(left), 0, 0)
    };
    assert_eq!(
        encode_mouse(ctrl, &modes(X10, crate::screen::MouseEncoding::Default)),
        Some(vec![0x1B, b'[', b'M', 32, 33, 33])
    );
}

#[test]
fn mouse_input_is_sent_only_when_the_application_asked() {
    let click = Input::Mouse(mouse(MouseKind::Press(MouseButton::Left), 2, 1));
    let marker = Input::Bytes(b"!".to_vec());
    assert_sent(key_config(), b"", vec![click.clone(), marker.clone()], b"!");
    assert_sent(
        key_config(),
        b"\x1b[?1000h\x1b[?1006h",
        vec![click.clone(), marker.clone()],
        b"\x1b[<0;3;2M!",
    );
    assert_sent(
        key_config(),
        b"\x1b[?1000h",
        vec![click.clone()],
        &[0x1B, b'[', b'M', 32, 35, 34],
    );
    // Turning the mode off again stops the reports.
    assert_sent(
        key_config(),
        b"\x1b[?1000h\x1b[?1000l",
        vec![click, marker],
        b"!",
    );
}

#[test]
fn mouse_and_focus_input_without_an_open_port_is_ignored() {
    let mut session = Session::new(key_config());
    session.apply_rx(b"\x1b[?1000h\x1b[?1004h");
    assert!(session
        .apply_input(Input::Mouse(mouse(MouseKind::WheelUp, 0, 0)))
        .is_ok());
    assert!(session.apply_input(Input::Focus(true)).is_ok());
}

#[test]
fn focus_reports_follow_mode_1004() {
    assert_eq!(focus_report(true), b"\x1b[I");
    assert_eq!(focus_report(false), b"\x1b[O");
    let focus = vec![
        Input::Focus(true),
        Input::Focus(false),
        Input::Bytes(b"!".to_vec()),
    ];
    assert_sent(key_config(), b"", focus.clone(), b"!");
    assert_sent(
        key_config(),
        b"\x1b[?1004h",
        focus.clone(),
        b"\x1b[I\x1b[O!",
    );
    assert_sent(key_config(), b"\x1b[?1004h\x1b[?1004l", focus, b"!");
}

#[test]
fn session_modes_report_the_screen_modes() {
    let mut session = Session::new(key_config());
    assert_eq!(session.modes(), TermModes::default());
    session.apply_rx(b"\x1b[?1h\x1b=\x1b[?1004h\x1b[?2004h\x1b[?1002h\x1b[?1006h");
    let modes = session.modes();
    assert!(modes.app_cursor && modes.app_keypad && modes.focus_reporting);
    assert!(modes.bracketed_paste);
    assert_eq!(modes.mouse, crate::screen::MouseMode::ButtonEvent);
    assert_eq!(modes.mouse_encoding, crate::screen::MouseEncoding::Sgr);
}

#[test]
fn device_events_are_taken_once() {
    let mut session = Session::new(key_config());
    assert!(session.take_device_events().is_empty());
    session.apply_rx(b"\x1b]2;boot\x07\x07\x1b]52;c;aGk=\x07");
    assert_eq!(
        session.take_device_events(),
        DeviceEvents {
            title: Some(Some("boot".to_string())),
            bell: true,
            clipboard: Some("hi".to_string()),
        }
    );
    assert!(session.take_device_events().is_empty());
    // A later title replaces an earlier one that was not taken.
    session.apply_rx(b"\x1b]2;one\x07\x1b]2;two\x07");
    assert_eq!(
        session.take_device_events().title,
        Some(Some("two".to_string()))
    );
}

#[test]
fn a_color_query_is_answered_on_the_wire() {
    let (state, open) = open_shared(empty_state());
    let config = SessionConfig {
        palette: crate::theme::default_palette(),
        ..key_config()
    };
    let mut session = Session::new(config);
    let _rx = session.connect_with(SerialParams::default(), open).unwrap();
    session.apply_rx(b"\x1b]11;rgb:12/34/56\x07\x1b]11;?\x07");
    assert_eq!(
        wait_written(&state, 24),
        b"\x1b]11;rgb:1212/3434/5656\x07".to_vec()
    );
}

#[test]
fn a_theme_switch_changes_the_answer_to_a_color_query() {
    let (state, open) = open_shared(empty_state());
    let mut session = Session::new(key_config());
    let _rx = session.connect_with(SerialParams::default(), open).unwrap();
    session.set_palette(crate::theme::palette_by_name("light").unwrap());
    session.apply_rx(b"\x1b]11;?\x07");
    assert_eq!(
        wait_written(&state, 24),
        b"\x1b]11;rgb:ffff/ffff/ffff\x07".to_vec()
    );
}

/// A port that reports fixed modem lines and has nothing to read.
struct LinesPort(crate::serial::ModemLines);

impl PortIo for LinesPort {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        thread::sleep(Duration::from_millis(2));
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
    fn modem_lines(&mut self) -> Result<crate::serial::ModemLines, PortError> {
        Ok(self.0)
    }
}

#[test]
fn the_modem_lines_are_known_only_while_the_port_reports_them() {
    let lines = crate::serial::ModemLines {
        cts: true,
        dsr: false,
        cd: true,
        ri: false,
    };
    let mut session = session();
    assert_eq!(session.modem_lines(), None, "disconnected");
    let open: SharedOpen = Box::new(move |_| Ok(Box::new(LinesPort(lines))));
    let mut rx = session.connect_with(SerialParams::default(), open).unwrap();
    assert_eq!(session.modem_lines(), None, "nothing reported yet");
    pump_events(&mut session, &mut rx, |s| s.modem_lines().is_some());
    assert_eq!(session.modem_lines(), Some(lines));
    session.disconnect();
    assert_eq!(session.modem_lines(), None);

    // A lost port forgets them too.
    session.apply_event(IoEvent::ModemLines(lines));
    assert_eq!(session.modem_lines(), Some(lines));
    session.apply_event(IoEvent::PortLost(PortError::Closed));
    assert_eq!(session.modem_lines(), None);
}

/// A file transfer owns the transmit side of the port (`reserve_tx`).
mod tx_reservation {
    use super::*;

    fn open_session(state: PortState, baud: u32) -> (Session, Arc<Mutex<PortState>>, EventRx) {
        let (state, open) = open_shared(state);
        let mut session = session();
        let params = SerialParams {
            baud_rate: baud,
            ..SerialParams::default()
        };
        let rx = session.connect_with(params, open).unwrap();
        (session, state, rx)
    }

    fn settled(state: &Arc<Mutex<PortState>>, expected: &[u8]) {
        wait_written(state, expected.len());
        thread::sleep(Duration::from_millis(40));
        assert_eq!(lock(state).written, expected);
    }

    #[test]
    fn every_other_writer_is_refused_or_dropped_while_the_line_is_reserved() {
        let (mut session, state, _rx) = open_session(empty_state(), 115_200);
        // Mouse and focus reporting on, so that they would write if allowed.
        session.apply_rx(b"\x1b[?1000h\x1b[?1006h\x1b[?1004h");
        session.reserve_tx().unwrap();
        assert!(session.tx_reserved());
        assert_eq!(session.reserve_tx(), Err(SessionError::LineBusy));

        let busy = |result: Result<(), SessionError>| {
            assert_eq!(result, Err(SessionError::LineBusy));
        };
        busy(session.apply_input(Input::Key(KeyInput::Char('a'))));
        busy(session.apply_input(Input::Key(KeyInput::Enter)));
        busy(session.apply_input(Input::Text("hi".into())));
        busy(session.apply_input(Input::Bytes(vec![1, 2])));
        busy(session.apply_input(Input::Break {
            hold: Duration::from_millis(10),
        }));
        busy(session.apply_input(Input::Cancel));
        busy(session.paste("pasted").map(|_| ()));
        busy(
            session
                .paste_paced("p", Duration::from_millis(1), Duration::ZERO)
                .map(|_| ()),
        );
        busy(
            session
                .send_paced(vec![1], Duration::ZERO, Duration::ZERO)
                .map(|_| ()),
        );
        busy(
            session
                .send_paced(vec![1], Duration::from_millis(1), Duration::ZERO)
                .map(|_| ()),
        );
        busy(
            session
                .send_literal("x", true, Duration::ZERO, Duration::ZERO)
                .map(|_| ()),
        );

        // Reports nobody asked for by hand are dropped without an error.
        let click = MouseReport {
            kind: MouseKind::Press(MouseButton::Left),
            column: 0,
            row: 0,
            shift: false,
            alt: false,
            ctrl: false,
        };
        assert_eq!(session.apply_input(Input::Mouse(click)), Ok(()));
        assert_eq!(session.apply_input(Input::Focus(true)), Ok(()));
        // A device status query is answered by nobody, and says nothing.
        session.apply_rx(b"\x1b[5n");
        assert!(session.note().is_none(), "{:?}", session.note());

        session.send_reserved(b"xfer".to_vec()).unwrap();
        settled(&state, b"xfer");

        session.release_tx();
        assert!(!session.tx_reserved());
        session.apply_input(Input::Text("ok".into())).unwrap();
        settled(&state, b"xferok");
    }

    #[test]
    fn mouse_and_focus_reports_resume_after_the_release() {
        let (mut session, state, _rx) = open_session(empty_state(), 115_200);
        session.apply_rx(b"\x1b[?1004h");
        session.reserve_tx().unwrap();
        session.apply_input(Input::Focus(true)).unwrap();
        session.release_tx();
        session.apply_input(Input::Focus(false)).unwrap();
        settled(&state, b"\x1b[O");
    }

    #[test]
    fn a_transfer_does_not_start_behind_a_paced_send_or_a_backlog() {
        let (mut session, _state, _rx) = open_session(empty_state(), 115_200);
        session
            .send_paced(vec![b'x'; 20], Duration::from_millis(100), Duration::ZERO)
            .unwrap();
        assert_eq!(session.reserve_tx(), Err(SessionError::LineBusy));
        assert!(!session.tx_reserved());
        // Dropping what is waiting frees the line.
        session.apply_input(Input::Cancel).unwrap();
        assert_eq!(session.tx_in_flight(), 0);
        session.reserve_tx().unwrap();
    }

    #[test]
    fn the_window_is_one_second_of_data_between_one_and_sixteen_kib() {
        let (mut session, _state, _rx) = open_session(empty_state(), 300);
        assert_eq!(session.tx_window(), 1024);
        session.params.baud_rate = 9_600;
        assert_eq!(session.tx_window(), 1024);
        session.params.baud_rate = 38_400;
        assert_eq!(session.tx_window(), 3_840);
        session.params.baud_rate = 921_600;
        assert_eq!(session.tx_window(), 16 * 1024);
    }

    #[test]
    fn the_in_flight_bound_stops_output_pulls_until_the_port_drains() {
        let (mut session, state, _rx) = open_session(
            PortState {
                allow_write: false,
                ..empty_state()
            },
            9_600,
        );
        session.reserve_tx().unwrap();
        assert!(session.tx_has_room());
        session.send_reserved(vec![1; 600]).unwrap();
        assert_eq!(session.tx_in_flight(), 600);
        assert!(session.tx_has_room(), "600 of 1024 bytes in flight");
        session.send_reserved(vec![2; 600]).unwrap();
        assert_eq!(session.tx_in_flight(), 1200);
        assert!(!session.tx_has_room(), "the window is full");

        lock(&state).allow_write = true;
        wait_until(|| session.tx_has_room());
        wait_until(|| session.tx_in_flight() == 0);
        assert_eq!(lock(&state).written.len(), 1200);
    }

    #[test]
    fn cancel_drops_queued_data_before_the_abort_bytes() {
        let (mut session, state, _rx) = open_session(
            PortState {
                allow_write: false,
                ..empty_state()
            },
            115_200,
        );
        session.reserve_tx().unwrap();
        session.send_reserved(vec![7; 3000]).unwrap();
        thread::sleep(Duration::from_millis(30));
        session.cancel_reserved_tx().unwrap();
        assert_eq!(
            session.tx_in_flight(),
            0,
            "the dropped data is not in flight"
        );
        session.send_reserved(b"ABORT".to_vec()).unwrap();
        assert_eq!(session.tx_in_flight(), 5);
        lock(&state).allow_write = true;
        settled(&state, b"ABORT");
        wait_until(|| session.tx_in_flight() == 0);
    }

    #[test]
    fn bytes_after_the_transfer_reach_the_screen_without_being_counted_again() {
        let dir = std::env::temp_dir().join(format!("rs-term-remainder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("raw.bin");
        let mut session = session();
        session
            .log(LogCommand::Start(LogTarget::Binary {
                path: path.clone(),
                append: false,
                rotate: Rotate {
                    max_bytes: 64 * 1024,
                    keep: 2,
                },
            }))
            .unwrap();
        session.set_rx_tap(true);
        session.set_raw_capture(true);
        session.apply_rx(b"\x06login:");
        let raw = session.take_raw_rx();
        assert_eq!(raw, b"\x06login:");
        assert_eq!(
            visible(&session),
            "",
            "a transfer's bytes stay off the screen"
        );
        // The transfer took the ACK; the rest is the terminal's.
        session.set_raw_capture(false);
        session.apply_rx_remainder(&raw[1..]);
        assert_eq!(visible(&session), "login:");
        assert_eq!(session.take_rx_text(), "login:");
        assert_eq!(session.rx_bytes(), 7);
        session.log(LogCommand::Stop).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"\x06login:");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
