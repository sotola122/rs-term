//! Properties of the key handling: every crossterm key event is classified
//! and translated without a panic, the translation follows the rules in the
//! module documentation, and every key the frontend hands to the session
//! encodes.

use crossterm::event::{MediaKeyCode, ModifierKeyCode};
use proptest::prelude::*;
use rs_term_core::SessionError;

use super::*;
use crate::proptest_config::config;

fn key_code() -> impl Strategy<Value = KeyCode> {
    prop_oneof![
        6 => any::<char>().prop_map(KeyCode::Char),
        6 => prop::char::range(' ', '~').prop_map(KeyCode::Char),
        2 => prop::sample::select(vec!['\u{1}', '\u{1b}', '\u{1c}', '\u{1d}', '\0', '\u{7f}'])
            .prop_map(KeyCode::Char),
        1 => any::<u8>().prop_map(KeyCode::F),
        1 => (1u8..=20).prop_map(KeyCode::F),
        8 => prop::sample::select(vec![
            KeyCode::Backspace,
            KeyCode::Enter,
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Home,
            KeyCode::End,
            KeyCode::PageUp,
            KeyCode::PageDown,
            KeyCode::Tab,
            KeyCode::BackTab,
            KeyCode::Delete,
            KeyCode::Insert,
            KeyCode::Null,
            KeyCode::Esc,
            KeyCode::CapsLock,
            KeyCode::ScrollLock,
            KeyCode::NumLock,
            KeyCode::PrintScreen,
            KeyCode::Pause,
            KeyCode::Menu,
            KeyCode::KeypadBegin,
            KeyCode::Media(MediaKeyCode::Play),
            KeyCode::Modifier(ModifierKeyCode::LeftShift),
        ]),
    ]
}

/// Any key event: any combination of the modifier and state bits, and every
/// kind of event.
fn key_event() -> impl Strategy<Value = KeyEvent> {
    (
        key_code(),
        any::<u8>(),
        prop::sample::select(vec![
            KeyEventKind::Press,
            KeyEventKind::Repeat,
            KeyEventKind::Release,
        ]),
        any::<u8>(),
    )
        .prop_map(|(code, modifiers, kind, state)| {
            KeyEvent::new_with_kind_and_state(
                code,
                KeyModifiers::from_bits_truncate(modifiers),
                kind,
                KeyEventState::from_bits_truncate(state),
            )
        })
}

/// A key event that is not a release.
fn live_key() -> impl Strategy<Value = KeyEvent> {
    (key_event(), any::<bool>()).prop_map(|(mut key, repeat)| {
        key.kind = if repeat {
            KeyEventKind::Repeat
        } else {
            KeyEventKind::Press
        };
        key
    })
}

fn prefix() -> impl Strategy<Value = Prefix> {
    prop_oneof![
        8 => prop::char::range('a', 'z'),
        1 => Just('\\'),
        1 => Just(']'),
    ]
    .prop_map(|ctrl| Prefix { ctrl })
}

fn focus() -> impl Strategy<Value = Focus> {
    prop::sample::select(vec![Focus::Terminal, Focus::Prefix, Focus::Help])
}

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

/// Every `KeyInput` variant, with modifiers wrapped around it to a few
/// levels, and numbers outside what a keyboard has.
fn key_input() -> impl Strategy<Value = KeyInput> {
    let leaf = prop_oneof![
        Just(KeyInput::Enter),
        Just(KeyInput::Backspace),
        Just(KeyInput::Delete),
        Just(KeyInput::Tab),
        Just(KeyInput::BackTab),
        Just(KeyInput::Escape),
        any::<char>().prop_map(KeyInput::Char),
        any::<char>().prop_map(KeyInput::Ctrl),
        any::<char>().prop_map(KeyInput::Alt),
        direction().prop_map(KeyInput::Arrow),
        Just(KeyInput::Home),
        Just(KeyInput::End),
        Just(KeyInput::Insert),
        Just(KeyInput::PageUp),
        Just(KeyInput::PageDown),
        any::<u8>().prop_map(KeyInput::Function),
        any::<u8>().prop_map(|digit| KeyInput::Keypad(KeypadKey::Digit(digit))),
        prop::sample::select(vec![
            KeypadKey::Decimal,
            KeypadKey::Plus,
            KeypadKey::Minus,
            KeypadKey::Multiply,
            KeypadKey::Divide,
            KeypadKey::Enter,
        ])
        .prop_map(KeyInput::Keypad),
    ];
    leaf.prop_recursive(3, 8, 1, |inner| {
        (modifiers(), inner).prop_map(|(mods, key)| KeyInput::Modified {
            mods,
            key: Box::new(key),
        })
    })
}

fn pressed(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, modifiers)
}

/// A key the session can encode, or the one error a Ctrl key without a
/// control code has.
fn check_encodes(key: &KeyInput) -> Result<(), TestCaseError> {
    for app_cursor in [false, true] {
        match encode_key(key, app_cursor) {
            Ok(bytes) => prop_assert!(bytes.len() <= 12, "{bytes:?}"),
            Err(SessionError::NoControlCode { .. }) => {}
            Err(other) => prop_assert!(false, "unexpected error {other:?}"),
        }
    }
    Ok(())
}

proptest! {
    #![proptest_config(config())]

    /// Whatever the key, the prefix, the focus and the screen: an action, no
    /// panic; and what goes to the session encodes.
    #[test]
    fn classify_is_total_and_its_input_encodes(
        key in key_event(),
        prefix in prefix(),
        focus in focus(),
        alt_screen in any::<bool>(),
    ) {
        match classify(&key, prefix, focus, alt_screen) {
            Action::Input(Input::Key(input)) => check_encodes(&input)?,
            Action::Input(other) => prop_assert!(false, "a key became {other:?}"),
            _ => {}
        }
        if let Some(Input::Key(input)) = key_to_input(&key) {
            check_encodes(&input)?;
        }
        let _ = is_prefix(&key, prefix);
    }

    #[test]
    fn a_released_key_does_nothing(key in key_event(), prefix in prefix(), focus in focus(), alt_screen in any::<bool>()) {
        let mut key = key;
        key.kind = KeyEventKind::Release;
        prop_assert_eq!(classify(&key, prefix, focus, alt_screen), Action::Ignore);
    }

    /// In the help overlay only its own keys act, with any modifiers.
    #[test]
    fn the_help_overlay_takes_only_its_keys(key in live_key(), prefix in prefix(), alt_screen in any::<bool>()) {
        let expected = match key.code {
            KeyCode::Esc | KeyCode::Char('?') => Action::Run(Command::Cancel),
            KeyCode::Char('q') => Action::Run(Command::Quit),
            KeyCode::Up | KeyCode::PageUp => Action::Scroll { up: true, page: key.code == KeyCode::PageUp },
            KeyCode::Down | KeyCode::PageDown => Action::Scroll { up: false, page: key.code == KeyCode::PageDown },
            _ => Action::Ignore,
        };
        prop_assert_eq!(classify(&key, prefix, Focus::Help, alt_screen), expected);
    }

    /// The prefix arms the prefix; PgUp / PgDn scroll the scrollback with
    /// Shift, and without Ctrl and Alt off the alternate screen; every other
    /// key goes to the port as `key_to_input` says. Nothing runs a command.
    #[test]
    fn the_terminal_arms_the_prefix_scrolls_or_forwards(
        key in live_key(),
        prefix in prefix(),
        alt_screen in any::<bool>(),
    ) {
        let action = classify(&key, prefix, Focus::Terminal, alt_screen);
        if is_prefix(&key, prefix) {
            prop_assert_eq!(action, Action::ArmPrefix);
            return Ok(());
        }
        let page = matches!(key.code, KeyCode::PageUp | KeyCode::PageDown);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let ctrl_or_alt = key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if page && (shift || (!alt_screen && !ctrl_or_alt)) {
            prop_assert_eq!(
                action,
                Action::Scroll { up: key.code == KeyCode::PageUp, page: true }
            );
        } else {
            prop_assert_eq!(action, key_to_input(&key).map_or(Action::Ignore, Action::Input));
        }
    }

    /// After the prefix a key either is a command of the table, goes to the
    /// port (only with Ctrl or Alt held), or is dropped.
    #[test]
    fn after_the_prefix_only_table_commands_and_ctrl_alt_keys_act(
        key in live_key(),
        prefix in prefix(),
        alt_screen in any::<bool>(),
    ) {
        let ctrl_or_alt = key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match classify(&key, prefix, Focus::Prefix, alt_screen) {
            Action::LiteralPrefix => prop_assert!(is_prefix(&key, prefix)),
            Action::Run(command) => {
                prop_assert!(!is_prefix(&key, prefix) && !ctrl_or_alt);
                prop_assert!(COMMANDS.iter().any(|spec| spec.command == command));
            }
            Action::Input(input) => {
                prop_assert!(ctrl_or_alt);
                prop_assert_eq!(Some(input), key_to_input(&key));
            }
            Action::Ignore => {}
            other => prop_assert!(false, "unexpected {other:?}"),
        }
    }

    /// Characters, with or without Shift, are the character; Alt puts an Esc
    /// in front, Ctrl makes the control code.
    #[test]
    fn characters_keep_their_modifier_meaning(ch in prop::char::range(' ', '~'), prefix in prefix()) {
        let mods = |shift, alt, ctrl| {
            let mut modifiers = KeyModifiers::NONE;
            modifiers.set(KeyModifiers::SHIFT, shift);
            modifiers.set(KeyModifiers::ALT, alt);
            modifiers.set(KeyModifiers::CONTROL, ctrl);
            modifiers
        };
        let input = |event: KeyEvent| classify(&event, prefix, Focus::Terminal, false);
        prop_assert_eq!(
            input(pressed(KeyCode::Char(ch), mods(false, false, false))),
            Action::Input(Input::Key(KeyInput::Char(ch)))
        );
        prop_assert_eq!(
            input(pressed(KeyCode::Char(ch), mods(true, false, false))),
            Action::Input(Input::Key(KeyInput::Char(ch)))
        );
        prop_assert_eq!(
            input(pressed(KeyCode::Char(ch), mods(false, true, false))),
            Action::Input(Input::Key(KeyInput::Alt(ch)))
        );
        let ctrl = input(pressed(KeyCode::Char(ch), mods(false, false, true)));
        if !is_prefix(&pressed(KeyCode::Char(ch), mods(false, false, true)), prefix) {
            prop_assert_eq!(ctrl, Action::Input(Input::Key(KeyInput::Ctrl(ch))));
        }
    }

    /// The keypad is only a keypad when the terminal says the key came from
    /// it and no Ctrl or Alt is held.
    #[test]
    fn keypad_state_selects_the_keypad_keys(
        digit in 0u8..10,
        ctrl in any::<bool>(),
        alt in any::<bool>(),
    ) {
        let mut modifiers = KeyModifiers::NONE;
        modifiers.set(KeyModifiers::CONTROL, ctrl);
        modifiers.set(KeyModifiers::ALT, alt);
        let code = KeyCode::Char(char::from(b'0' + digit));
        let plain = key_to_input(&pressed(code, modifiers));
        let keypad = key_to_input(&KeyEvent::new_with_kind_and_state(
            code,
            modifiers,
            KeyEventKind::Press,
            KeyEventState::KEYPAD,
        ));
        if ctrl || alt {
            prop_assert_eq!(keypad, plain);
        } else {
            prop_assert_eq!(keypad, Some(Input::Key(KeyInput::Keypad(KeypadKey::Digit(digit)))));
        }
    }

    /// The core encodes any key it is given, with the one error it has.
    #[test]
    fn encode_key_never_panics(key in key_input()) {
        check_encodes(&key)?;
    }
}
