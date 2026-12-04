//! Key and mouse events of any shape become bytes without panicking.

#![no_main]

use arbitrary::{Arbitrary, Unstructured};
use libfuzzer_sys::fuzz_target;
use rs_term_core::{
    encode_key, encode_mouse, Direction, KeyInput, KeypadKey, Modifiers, MouseButton, MouseKind,
    MouseReport, TermModes,
};
use rs_term_core::{MouseEncoding, MouseMode};

fn button(u: &mut Unstructured) -> arbitrary::Result<MouseButton> {
    Ok(*u.choose(&[MouseButton::Left, MouseButton::Middle, MouseButton::Right])?)
}

fn mods(u: &mut Unstructured) -> arbitrary::Result<Modifiers> {
    Ok(Modifiers {
        shift: u.arbitrary()?,
        alt: u.arbitrary()?,
        ctrl: u.arbitrary()?,
    })
}

fn key(u: &mut Unstructured, depth: u8) -> arbitrary::Result<KeyInput> {
    Ok(match u.int_in_range(0..=if depth < 3 { 17 } else { 16 })? {
        0 => KeyInput::Enter,
        1 => KeyInput::Backspace,
        2 => KeyInput::Delete,
        3 => KeyInput::Tab,
        4 => KeyInput::BackTab,
        5 => KeyInput::Escape,
        6 => KeyInput::Char(u.arbitrary()?),
        7 => KeyInput::Ctrl(u.arbitrary()?),
        8 => KeyInput::Alt(u.arbitrary()?),
        9 => KeyInput::Arrow(*u.choose(&[
            Direction::Up,
            Direction::Down,
            Direction::Left,
            Direction::Right,
        ])?),
        10 => KeyInput::Home,
        11 => KeyInput::End,
        12 => KeyInput::Insert,
        13 => KeyInput::PageUp,
        14 => KeyInput::PageDown,
        15 => KeyInput::Function(u.arbitrary()?),
        16 => KeyInput::Keypad(match u.int_in_range(0..=6)? {
            0 => KeypadKey::Digit(u.arbitrary()?),
            1 => KeypadKey::Decimal,
            2 => KeypadKey::Plus,
            3 => KeypadKey::Minus,
            4 => KeypadKey::Multiply,
            5 => KeypadKey::Divide,
            _ => KeypadKey::Enter,
        }),
        _ => KeyInput::Modified {
            mods: mods(u)?,
            key: Box::new(key(u, depth + 1)?),
        },
    })
}

fn mouse(u: &mut Unstructured) -> arbitrary::Result<(MouseReport, TermModes)> {
    let kind = match u.int_in_range(0..=5)? {
        0 => MouseKind::Press(button(u)?),
        1 => MouseKind::Release(button(u)?),
        2 => MouseKind::Drag(button(u)?),
        3 => MouseKind::Move,
        4 => MouseKind::WheelUp,
        _ => MouseKind::WheelDown,
    };
    let report = MouseReport {
        kind,
        column: u.arbitrary()?,
        row: u.arbitrary()?,
        shift: u.arbitrary()?,
        alt: u.arbitrary()?,
        ctrl: u.arbitrary()?,
    };
    let modes = TermModes {
        mouse: *u.choose(&[
            MouseMode::Off,
            MouseMode::X10,
            MouseMode::Normal,
            MouseMode::ButtonEvent,
            MouseMode::AnyEvent,
        ])?,
        mouse_encoding: *u.choose(&[
            MouseEncoding::Default,
            MouseEncoding::Utf8,
            MouseEncoding::Sgr,
        ])?,
        ..TermModes::default()
    };
    Ok((report, modes))
}

fuzz_target!(|data: &[u8]| {
    let mut u = Unstructured::new(data);
    let _ = (|| -> arbitrary::Result<()> {
        let app_cursor = bool::arbitrary(&mut u)?;
        let input = key(&mut u, 0)?;
        let _ = encode_key(&input, app_cursor);
        let (report, modes) = mouse(&mut u)?;
        let _ = encode_mouse(report, &modes);
        Ok(())
    })();
});
