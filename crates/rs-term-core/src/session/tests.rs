//! Tests of the session and the fake port they share.

use super::*;
use crate::codec::{ReceiveNewline, TransmitNewline};
use crate::log::{LogEncoding, LogTarget, Rotate};
use crate::serial::{DataBits, Parity, StopBits};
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
}

impl PortIo for SharedPort {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let delay = lock(&self.inner).read_delay;
        if !delay.is_zero() {
            thread::sleep(delay);
        }
        let mut state = lock(&self.inner);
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
        Ok(count)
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
            encoding: LogEncoding::Utf8,
            plain: true,
            bom: false,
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
            encoding: LogEncoding::Utf8,
            plain: false,
            bom: false,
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
