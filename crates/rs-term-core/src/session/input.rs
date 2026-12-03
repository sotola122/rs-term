//! Keys as bytes on the wire, and viewport rows as screen lines.

use std::time::Duration;

use crate::error::SessionError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    Key(KeyInput),
    Text(String),
    Bytes(Vec<u8>),
    Break { hold: Duration },
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyInput {
    Enter,
    Backspace,
    Delete,
    Tab,
    Escape,
    Char(char),
    Ctrl(char),
    Alt(char),
    Arrow(Direction),
    Home,
    End,
    Function(u8),
}

/// Bytes a key becomes on the wire. `app_cursor` selects SS3 arrows.
/// Character and Enter keys are empty here; use [`key_to_bytes`] for those.
pub fn encode_key(key: &KeyInput, app_cursor: bool) -> Result<Vec<u8>, SessionError> {
    key_bytes(key, app_cursor)
}

/// Visual row 0 is the top of the viewport. Alacritty line 0 is the top of
/// the live screen; lines increase downward, and history is negative once
/// `display_offset` moves the viewport up.
pub fn viewport_to_line(row: usize, rows: usize, display_offset: usize) -> i32 {
    let row = if rows == 0 { 0 } else { row.min(rows - 1) };
    row as i32 - display_offset as i32
}

pub fn line_to_viewport(line: i32, rows: usize, display_offset: usize) -> Option<usize> {
    let rows = rows.max(1);
    let visual = line + display_offset as i32;
    if visual >= 0 && (visual as usize) < rows {
        Some(visual as usize)
    } else {
        None
    }
}

pub(super) fn key_bytes(key: &KeyInput, app_cursor: bool) -> Result<Vec<u8>, SessionError> {
    let bytes: &[u8] = match key {
        KeyInput::Enter | KeyInput::Char(_) | KeyInput::Alt(_) => b"",
        KeyInput::Backspace => &[0x08],
        KeyInput::Tab => &[0x09],
        KeyInput::Escape => &[0x1B],
        KeyInput::Delete => b"\x1b[3~",
        KeyInput::Home => b"\x1b[H",
        KeyInput::End => b"\x1b[F",
        KeyInput::Arrow(direction) => arrow_bytes(*direction, app_cursor),
        KeyInput::Function(1) => b"\x1bOP",
        KeyInput::Function(2) => b"\x1bOQ",
        KeyInput::Function(3) => b"\x1bOR",
        KeyInput::Function(4) => b"\x1bOS",
        KeyInput::Function(5) => b"\x1b[15~",
        KeyInput::Function(6) => b"\x1b[17~",
        KeyInput::Function(7) => b"\x1b[18~",
        KeyInput::Function(8) => b"\x1b[19~",
        KeyInput::Function(9) => b"\x1b[20~",
        KeyInput::Function(10) => b"\x1b[21~",
        KeyInput::Function(11) => b"\x1b[23~",
        KeyInput::Function(12) => b"\x1b[24~",
        KeyInput::Function(_) => b"",
        KeyInput::Ctrl(ch) => {
            return ctrl_byte(*ch)
                .map(|byte| vec![byte])
                .ok_or(SessionError::NoControlCode { ch: *ch })
        }
    };
    Ok(bytes.to_vec())
}

/// Ctrl plus a key, as a C0 byte. `None` for keys without a control code.
pub(crate) fn ctrl_byte(ch: char) -> Option<u8> {
    match ch.to_ascii_lowercase() {
        other if other.is_ascii_lowercase() => Some((other as u8) - b'a' + 1),
        '@' | ' ' | '2' => Some(0x00),
        '[' | '3' => Some(0x1B),
        '\\' | '4' => Some(0x1C),
        ']' | '5' => Some(0x1D),
        '^' | '6' => Some(0x1E),
        '_' | '-' | '7' => Some(0x1F),
        '?' | '8' => Some(0x7F),
        _ => None,
    }
}

fn arrow_bytes(direction: Direction, app_cursor: bool) -> &'static [u8] {
    match (app_cursor, direction) {
        (false, Direction::Up) => b"\x1b[A",
        (false, Direction::Down) => b"\x1b[B",
        (false, Direction::Right) => b"\x1b[C",
        (false, Direction::Left) => b"\x1b[D",
        (true, Direction::Up) => b"\x1bOA",
        (true, Direction::Down) => b"\x1bOB",
        (true, Direction::Right) => b"\x1bOC",
        (true, Direction::Left) => b"\x1bOD",
    }
}
