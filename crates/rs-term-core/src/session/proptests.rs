//! Properties of the session without a port: arbitrary received bytes and
//! user actions never panic and leave a well-formed screen; the byte
//! counters and the raw capture account for every byte; key and mouse
//! encodings are total and follow the xterm rules.

use std::time::Duration;

use proptest::prelude::*;

use super::*;
use crate::codec::{ReceiveNewline, TransmitNewline};
use crate::proptest_config::{config, terminal_stream};
use crate::screen::{MouseEncoding, MouseMode};

fn direction() -> impl Strategy<Value = Direction> {
    prop::sample::select(vec![
        Direction::Up,
        Direction::Down,
        Direction::Left,
        Direction::Right,
    ])
}

fn modifiers() -> impl Strategy<Value = Modifiers> {
    (any::<bool>(), any::<bool>(), any::<bool>()).prop_map(|(shift, alt, ctrl)| Modifiers {
        shift,
        alt,
        ctrl,
    })
}

fn keypad() -> impl Strategy<Value = KeypadKey> {
    prop_oneof![
        any::<u8>().prop_map(KeypadKey::Digit),
        Just(KeypadKey::Decimal),
        Just(KeypadKey::Plus),
        Just(KeypadKey::Minus),
        Just(KeypadKey::Multiply),
        Just(KeypadKey::Divide),
        Just(KeypadKey::Enter),
    ]
}

/// Every variant, with modifiers nested to a few levels. `Function` and
/// `Digit` take any `u8`, not only the values a keyboard has.
fn key() -> impl Strategy<Value = KeyInput> {
    let leaf = prop_oneof![
        Just(KeyInput::Enter),
        Just(KeyInput::Backspace),
        Just(KeyInput::Delete),
        Just(KeyInput::Tab),
        Just(KeyInput::BackTab),
        Just(KeyInput::Escape),
        any::<char>().prop_map(KeyInput::Char),
        any::<char>().prop_map(KeyInput::Ctrl),
        prop::sample::select(vec![
            'a', 'Z', '@', '[', '\\', ']', '^', '_', '?', '2', '8', ' '
        ])
        .prop_map(KeyInput::Ctrl),
        any::<char>().prop_map(KeyInput::Alt),
        direction().prop_map(KeyInput::Arrow),
        Just(KeyInput::Home),
        Just(KeyInput::End),
        Just(KeyInput::Insert),
        Just(KeyInput::PageUp),
        Just(KeyInput::PageDown),
        any::<u8>().prop_map(KeyInput::Function),
        (1u8..=20).prop_map(KeyInput::Function),
        keypad().prop_map(KeyInput::Keypad),
    ];
    leaf.prop_recursive(3, 8, 1, |inner| {
        (modifiers(), inner).prop_map(|(mods, key)| KeyInput::Modified {
            mods,
            key: Box::new(key),
        })
    })
}

fn mouse_kind() -> impl Strategy<Value = MouseKind> {
    let button = prop::sample::select(vec![
        MouseButton::Left,
        MouseButton::Middle,
        MouseButton::Right,
    ]);
    prop_oneof![
        button.clone().prop_map(MouseKind::Press),
        button.clone().prop_map(MouseKind::Release),
        button.prop_map(MouseKind::Drag),
        Just(MouseKind::Move),
        Just(MouseKind::WheelUp),
        Just(MouseKind::WheelDown),
    ]
}

/// A position in a terminal: up to 5000 cells, more than any host has.
fn mouse_report() -> impl Strategy<Value = MouseReport> {
    (
        mouse_kind(),
        0usize..5000,
        0usize..5000,
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
    )
        .prop_map(|(kind, column, row, shift, alt, ctrl)| MouseReport {
            kind,
            column,
            row,
            shift,
            alt,
            ctrl,
        })
}

fn term_modes() -> impl Strategy<Value = TermModes> {
    (
        prop::sample::select(vec![
            MouseMode::Off,
            MouseMode::X10,
            MouseMode::Normal,
            MouseMode::ButtonEvent,
            MouseMode::AnyEvent,
        ]),
        prop::sample::select(vec![
            MouseEncoding::Default,
            MouseEncoding::Utf8,
            MouseEncoding::Sgr,
        ]),
        any::<bool>(),
    )
        .prop_map(|(mouse, mouse_encoding, app_cursor)| TermModes {
            mouse,
            mouse_encoding,
            app_cursor,
            ..TermModes::default()
        })
}

fn input() -> impl Strategy<Value = Input> {
    prop_oneof![
        3 => key().prop_map(Input::Key),
        2 => "\\PC{0,12}".prop_map(Input::Text),
        1 => prop::collection::vec(any::<u8>(), 0..16).prop_map(Input::Bytes),
        1 => (0u64..50).prop_map(|ms| Input::Break { hold: Duration::from_millis(ms) }),
        1 => Just(Input::Cancel),
        1 => mouse_report().prop_map(Input::Mouse),
        1 => any::<bool>().prop_map(Input::Focus),
    ]
}

#[derive(Debug, Clone)]
enum Op {
    Rx(Vec<u8>),
    Remainder(Vec<u8>),
    RawCapture(bool),
    TakeRaw,
    RxTap(bool),
    TakeRxText,
    Resize(usize, usize),
    SetEncoding(bool),
    SetNewline(ReceiveNewline, TransmitNewline),
    LocalEcho(bool),
    Input(Input),
    Paste(String),
    Scroll(i32),
    ScrollPage(bool),
    ScrollTop,
    ScrollBottom,
    SelectStart(i32, usize),
    SelectClear,
    SearchStart(String),
    SearchStep(bool),
    SearchRefresh,
    DeviceEvents,
    Tick,
}

fn op() -> impl Strategy<Value = Op> {
    let newline = (
        prop::sample::select(vec![
            ReceiveNewline::Cr,
            ReceiveNewline::CrLf,
            ReceiveNewline::Lf,
            ReceiveNewline::Auto,
        ]),
        prop::sample::select(vec![
            TransmitNewline::Cr,
            TransmitNewline::CrLf,
            TransmitNewline::Lf,
        ]),
    );
    prop_oneof![
        8 => terminal_stream().prop_map(Op::Rx),
        1 => prop::collection::vec(any::<u8>(), 0..32).prop_map(Op::Remainder),
        1 => any::<bool>().prop_map(Op::RawCapture),
        1 => Just(Op::TakeRaw),
        1 => any::<bool>().prop_map(Op::RxTap),
        1 => Just(Op::TakeRxText),
        2 => (2usize..120, 0usize..50).prop_map(|(c, r)| Op::Resize(c, r)),
        1 => any::<bool>().prop_map(Op::SetEncoding),
        1 => newline.prop_map(|(r, t)| Op::SetNewline(r, t)),
        1 => any::<bool>().prop_map(Op::LocalEcho),
        3 => input().prop_map(Op::Input),
        1 => "\\PC{0,20}".prop_map(Op::Paste),
        2 => (-300i32..300).prop_map(Op::Scroll),
        1 => any::<bool>().prop_map(Op::ScrollPage),
        1 => Just(Op::ScrollTop),
        1 => Just(Op::ScrollBottom),
        1 => (-300i32..60, 0usize..200).prop_map(|(l, c)| Op::SelectStart(l, c)),
        1 => Just(Op::SelectClear),
        1 => "[a-e. ]{0,4}".prop_map(Op::SearchStart),
        1 => any::<bool>().prop_map(Op::SearchStep),
        1 => Just(Op::SearchRefresh),
        1 => Just(Op::DeviceEvents),
        1 => Just(Op::Tick),
    ]
}

fn config_for(columns: usize, rows: usize, encoding: SessionEncoding) -> SessionConfig {
    SessionConfig {
        screen: ScreenConfig {
            columns,
            rows,
            scrollback: 200,
        },
        encoding,
        ..SessionConfig::default()
    }
}

/// The modifiers of all the wrappers of `key`, and the key under them.
fn peel(mut key: &KeyInput) -> (Modifiers, &KeyInput) {
    let mut all = Modifiers::default();
    while let KeyInput::Modified { mods, key: inner } = key {
        all.shift |= mods.shift;
        all.alt |= mods.alt;
        all.ctrl |= mods.ctrl;
        key = inner;
    }
    (all, key)
}

/// `key` with every modifier of its wrappers collected into one.
fn flattened(key: &KeyInput) -> KeyInput {
    let (mods, inner) = peel(key);
    inner.clone().with_mods(mods)
}

proptest! {
    #![proptest_config(config())]

    /// Whatever arrives and whatever the user does, with no port open: no
    /// panic, a grid that matches the viewport, and every received byte
    /// counted (and kept, while a transfer's raw capture is on).
    #[test]
    fn a_session_survives_any_traffic_and_input(
        columns in 2usize..100,
        rows in 1usize..40,
        sjis in any::<bool>(),
        ops in prop::collection::vec(op(), 1..16),
    ) {
        let encoding = if sjis { SessionEncoding::ShiftJis } else { SessionEncoding::Utf8 };
        let mut session = Session::new(config_for(columns, rows, encoding));
        let mut counted = 0u64;
        let mut capturing = false;
        let mut captured: Vec<u8> = Vec::new();
        for op in ops {
            match op {
                Op::Rx(bytes) => {
                    let before = session.screen_content();
                    session.apply_rx(&bytes);
                    counted += bytes.len() as u64;
                    if capturing {
                        captured.extend_from_slice(&bytes);
                        prop_assert_eq!(session.screen_content(), before, "the screen changed under a raw capture");
                    }
                }
                Op::Remainder(bytes) => session.apply_rx_remainder(&bytes),
                Op::RawCapture(on) => {
                    session.set_raw_capture(on);
                    capturing = on;
                    captured.clear();
                }
                Op::TakeRaw => {
                    let taken = session.take_raw_rx();
                    prop_assert_eq!(&taken, &captured);
                    captured.clear();
                }
                Op::RxTap(on) => session.set_rx_tap(on),
                Op::TakeRxText => {
                    let _ = session.take_rx_text();
                }
                Op::Resize(c, r) => session.resize(c, r),
                Op::SetEncoding(sjis) => session.set_encoding(if sjis {
                    SessionEncoding::ShiftJis
                } else {
                    SessionEncoding::Utf8
                }),
                Op::SetNewline(receive, transmit) => session.set_newline(Newline { receive, transmit }),
                Op::LocalEcho(on) => session.set_local_echo(on),
                Op::Input(input) => {
                    let _ = session.apply_input(input);
                }
                Op::Paste(text) => {
                    let _ = session.paste(&text);
                }
                Op::Scroll(delta) => session.scroll_lines(delta),
                Op::ScrollPage(up) => session.scroll_page(up),
                Op::ScrollTop => session.scroll_top(),
                Op::ScrollBottom => session.scroll_bottom(),
                Op::SelectStart(line, column) => session.select_start(line, column),
                Op::SelectClear => session.select_clear(),
                Op::SearchStart(query) => {
                    let _ = session.search_start(&query);
                }
                Op::SearchStep(older) => {
                    let _ = session.search_step(older);
                }
                Op::SearchRefresh => session.search_refresh(),
                Op::DeviceEvents => {
                    let _ = session.take_device_events();
                }
                Op::Tick => session.tick(),
            }
            let snapshot = session.screen_content();
            let viewport = session.viewport();
            prop_assert_eq!((snapshot.columns, snapshot.rows), (viewport.columns, viewport.rows));
            prop_assert_eq!(snapshot.cells.len(), snapshot.rows * snapshot.columns);
            prop_assert!((snapshot.cursor.line as usize) < snapshot.rows && snapshot.cursor.line >= 0);
            prop_assert!(snapshot.cursor.column < snapshot.columns);
            prop_assert_eq!(session.rx_bytes(), counted);
        }
    }

    /// `encode_key` answers every key: bytes, or the one error a Ctrl key
    /// without a control code has.
    #[test]
    fn encode_key_is_total(key in key(), app_cursor in any::<bool>()) {
        match encode_key(&key, app_cursor) {
            Ok(bytes) => prop_assert!(bytes.len() <= 12, "{bytes:?}"),
            Err(SessionError::NoControlCode { ch }) => {
                let (_, under) = peel(&key);
                prop_assert_eq!(under, &KeyInput::Ctrl(ch));
            }
            Err(other) => prop_assert!(false, "unexpected error {other:?}"),
        }
    }

    /// Modifiers on nested keys add up, however they are wrapped.
    #[test]
    fn nested_modifiers_encode_like_their_union(key in key(), app_cursor in any::<bool>()) {
        prop_assert_eq!(
            encode_key(&key, app_cursor).ok(),
            encode_key(&flattened(&key), app_cursor).ok()
        );
    }

    /// Application cursor mode changes only the keys that move the cursor
    /// and have no modifier.
    #[test]
    fn application_cursor_mode_only_changes_unmodified_cursor_keys(key in key()) {
        let (mods, under) = peel(&key);
        let cursor_key = matches!(under, KeyInput::Arrow(_) | KeyInput::Home | KeyInput::End);
        if !cursor_key || !mods.is_empty() {
            prop_assert_eq!(encode_key(&key, true).ok(), encode_key(&key, false).ok());
        } else {
            let (normal, application) = (
                encode_key(&key, false).unwrap(),
                encode_key(&key, true).unwrap(),
            );
            prop_assert_eq!(&normal[..2], b"\x1b[");
            prop_assert_eq!(&application[..2], b"\x1bO");
            prop_assert_eq!(&normal[2..], &application[2..]);
        }
    }

    /// A mouse report is only sent when the mode asks for it, and its
    /// position decodes back (SGR always, the byte encodings within range).
    #[test]
    fn mouse_reports_follow_the_mode(report in mouse_report(), modes in term_modes()) {
        let bytes = encode_mouse(report, &modes);
        let reported = match report.kind {
            MouseKind::Press(_) | MouseKind::WheelUp | MouseKind::WheelDown => {
                modes.mouse != MouseMode::Off
            }
            MouseKind::Release(_) => !matches!(modes.mouse, MouseMode::Off | MouseMode::X10),
            MouseKind::Drag(_) => {
                matches!(modes.mouse, MouseMode::ButtonEvent | MouseMode::AnyEvent)
            }
            MouseKind::Move => modes.mouse == MouseMode::AnyEvent,
        } && (modes.mouse != MouseMode::X10 || matches!(report.kind, MouseKind::Press(_)));
        if !reported {
            prop_assert_eq!(bytes, None);
            return Ok(());
        }
        match (modes.mouse_encoding, bytes) {
            (MouseEncoding::Sgr, Some(bytes)) => {
                let text = String::from_utf8(bytes).unwrap();
                let body = text.strip_prefix("\x1b[<").expect("SGR prefix");
                let last = body.chars().last().unwrap();
                prop_assert_eq!(last == 'm', matches!(report.kind, MouseKind::Release(_)));
                let fields: Vec<usize> = body[..body.len() - 1]
                    .split(';')
                    .map(|field| field.parse().unwrap())
                    .collect();
                prop_assert_eq!(&fields[1..], &[report.column + 1, report.row + 1]);
            }
            (MouseEncoding::Sgr, None) => prop_assert!(false, "SGR has no position limit"),
            (MouseEncoding::Default, Some(bytes)) => {
                prop_assert_eq!(bytes.len(), 6);
                prop_assert_eq!(&bytes[..3], b"\x1b[M");
                prop_assert_eq!(usize::from(bytes[4]) - 32, report.column + 1);
                prop_assert_eq!(usize::from(bytes[5]) - 32, report.row + 1);
            }
            (MouseEncoding::Default, None) => {
                prop_assert!(report.column + 1 > 223 || report.row + 1 > 223);
            }
            (MouseEncoding::Utf8, Some(bytes)) => {
                let text = String::from_utf8(bytes[4..].to_vec()).unwrap();
                let positions: Vec<usize> = text.chars().map(|ch| ch as usize - 32).collect();
                prop_assert_eq!(positions, vec![report.column + 1, report.row + 1]);
            }
            (MouseEncoding::Utf8, None) => {
                prop_assert!(report.column + 1 > 2015 || report.row + 1 > 2015);
            }
        }
    }

    /// Row to screen line and back is the identity on the rows of the viewport.
    #[test]
    fn viewport_rows_and_lines_round_trip(
        rows in 1usize..500,
        row in 0usize..500,
        offset in 0usize..100_000,
    ) {
        let line = viewport_to_line(row, rows, offset);
        let back = line_to_viewport(line, rows, offset);
        if row < rows {
            prop_assert_eq!(back, Some(row));
        } else {
            // A row below the viewport is clamped to its last row.
            prop_assert_eq!(back, Some(rows - 1));
        }
    }

    #[test]
    fn lines_outside_the_viewport_have_no_row(
        rows in 1usize..500,
        offset in 0usize..100_000,
        line in -200_000i32..200_000,
    ) {
        let visual = i64::from(line) + offset as i64;
        let expected = (0..rows as i64).contains(&visual).then_some(visual as usize);
        prop_assert_eq!(line_to_viewport(line, rows, offset), expected);
    }
}
