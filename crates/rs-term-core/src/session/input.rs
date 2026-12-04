//! Keys, mouse and focus as bytes on the wire, and viewport rows as screen
//! lines.

use std::time::Duration;

use super::{Link, Session};
use crate::codec;
use crate::config::BackspaceKey;
use crate::error::SessionError;
use crate::screen::{MouseEncoding, MouseMode, TermModes};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    Key(KeyInput),
    Text(String),
    Bytes(Vec<u8>),
    Break {
        hold: Duration,
    },
    Cancel,
    /// A mouse event. Sent only when the application asked for mouse
    /// reports (and the port is open); otherwise it does nothing.
    Mouse(MouseReport),
    /// The window gained (`true`) or lost focus. Sent only when the
    /// application asked for focus reports (and the port is open).
    Focus(bool),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

/// The modifier keys held with a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Modifiers {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
}

impl Modifiers {
    /// True when no modifier is held.
    pub fn is_empty(self) -> bool {
        !(self.shift || self.alt || self.ctrl)
    }

    fn union(self, other: Self) -> Self {
        Self {
            shift: self.shift || other.shift,
            alt: self.alt || other.alt,
            ctrl: self.ctrl || other.ctrl,
        }
    }

    /// The xterm modifier parameter: 1 plus shift 1, alt 2, ctrl 4.
    fn xterm_param(self) -> u8 {
        1 + u8::from(self.shift) + 2 * u8::from(self.alt) + 4 * u8::from(self.ctrl)
    }
}

/// A key on the numeric keypad. It sends the character it shows, or an
/// `SS3` sequence while the application keypad mode (DECKPAM) is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeypadKey {
    /// A digit key, 0 to 9. Any other value sends nothing.
    Digit(u8),
    Decimal,
    Plus,
    Minus,
    Multiply,
    Divide,
    Enter,
}

impl KeypadKey {
    /// The final byte of the application keypad sequence `ESC O <byte>`.
    fn application_final(self) -> Option<u8> {
        match self {
            Self::Digit(digit) if digit <= 9 => Some(b'p' + digit),
            Self::Digit(_) => None,
            Self::Decimal => Some(b'n'),
            Self::Plus => Some(b'k'),
            Self::Minus => Some(b'm'),
            Self::Multiply => Some(b'j'),
            Self::Divide => Some(b'o'),
            Self::Enter => Some(b'M'),
        }
    }

    /// The key as typed on the main block.
    fn plain(self) -> Option<KeyInput> {
        let ch = match self {
            Self::Digit(digit) if digit <= 9 => char::from(b'0' + digit),
            Self::Digit(_) => return None,
            Self::Decimal => '.',
            Self::Plus => '+',
            Self::Minus => '-',
            Self::Multiply => '*',
            Self::Divide => '/',
            Self::Enter => return Some(KeyInput::Enter),
        };
        Some(KeyInput::Char(ch))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyInput {
    Enter,
    /// Sends 0x08 or 0x7F, as `SessionConfig::backspace` says.
    Backspace,
    Delete,
    Tab,
    /// Shift+Tab: `ESC [ Z`.
    BackTab,
    Escape,
    Char(char),
    Ctrl(char),
    Alt(char),
    Arrow(Direction),
    Home,
    End,
    Insert,
    PageUp,
    PageDown,
    /// F1 to F20.
    Function(u8),
    Keypad(KeypadKey),
    /// A key with modifiers held. Arrows, Home, End, Insert, Delete, PageUp,
    /// PageDown and the function keys send the xterm `CSI ... ; m` form (alt
    /// included in `m`); any other key sends its bytes with `ESC` in front
    /// for Alt, and Ctrl on a character makes its control code.
    Modified {
        mods: Modifiers,
        key: Box<KeyInput>,
    },
}

impl KeyInput {
    /// This key with `mods` held. No modifier leaves the key as it is.
    pub fn with_mods(self, mods: Modifiers) -> Self {
        if mods.is_empty() {
            self
        } else {
            Self::Modified {
                mods,
                key: Box::new(self),
            }
        }
    }
}

/// The mouse button of a report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

impl MouseButton {
    fn code(self) -> u8 {
        match self {
            Self::Left => 0,
            Self::Middle => 1,
            Self::Right => 2,
        }
    }
}

/// What the mouse did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseKind {
    Press(MouseButton),
    Release(MouseButton),
    /// Motion while a button is held.
    Drag(MouseButton),
    /// Motion with no button held.
    Move,
    WheelUp,
    WheelDown,
}

/// One mouse event for the application. `column` and `row` count from 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseReport {
    pub kind: MouseKind,
    pub column: usize,
    pub row: usize,
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
}

/// The terminal state the key encoding depends on.
#[derive(Debug, Clone, Copy)]
pub(super) struct KeyModes {
    pub app_cursor: bool,
    pub app_keypad: bool,
    pub backspace: BackspaceKey,
}

/// Bytes a key becomes on the wire, with application cursor mode as given,
/// the numeric keypad and Backspace in their default state (characters and
/// 0x08). Character and Enter keys are empty here: they depend on the
/// session encoding and newline.
pub fn encode_key(key: &KeyInput, app_cursor: bool) -> Result<Vec<u8>, SessionError> {
    key_bytes(
        key,
        &KeyModes {
            app_cursor,
            app_keypad: false,
            backspace: BackspaceKey::Bs,
        },
    )
}

/// The bytes of a mouse event, or `None` when the active mouse mode does
/// not report it or the position does not fit the encoding.
pub fn encode_mouse(event: MouseReport, modes: &TermModes) -> Option<Vec<u8>> {
    let sgr = modes.mouse_encoding == MouseEncoding::Sgr;
    let reported = match event.kind {
        MouseKind::Press(_) | MouseKind::WheelUp | MouseKind::WheelDown => {
            modes.mouse != MouseMode::Off
        }
        MouseKind::Release(_) => !matches!(modes.mouse, MouseMode::Off | MouseMode::X10),
        MouseKind::Drag(_) => matches!(modes.mouse, MouseMode::ButtonEvent | MouseMode::AnyEvent),
        MouseKind::Move => modes.mouse == MouseMode::AnyEvent,
    };
    if !reported || (modes.mouse == MouseMode::X10 && !matches!(event.kind, MouseKind::Press(_))) {
        return None;
    }
    let mut code = match event.kind {
        MouseKind::Press(button) => button.code(),
        // The default encodings cannot tell which button was released.
        MouseKind::Release(button) => {
            if sgr {
                button.code()
            } else {
                3
            }
        }
        MouseKind::Drag(button) => 32 + button.code(),
        MouseKind::Move => 32 + 3,
        MouseKind::WheelUp => 64,
        MouseKind::WheelDown => 65,
    };
    if modes.mouse != MouseMode::X10 {
        code += 4 * u8::from(event.shift) + 8 * u8::from(event.alt) + 16 * u8::from(event.ctrl);
    }
    // Saturate: an SGR position has no limit of its own, and a legacy one
    // that far out fails `push_position` whatever it saturates to.
    let (column, row) = (event.column.saturating_add(1), event.row.saturating_add(1));
    if sgr {
        let last = if matches!(event.kind, MouseKind::Release(_)) {
            'm'
        } else {
            'M'
        };
        return Some(format!("\x1b[<{code};{column};{row}{last}").into_bytes());
    }
    let mut bytes = vec![0x1B, b'[', b'M', 32 + code];
    let utf8 = modes.mouse_encoding == MouseEncoding::Utf8;
    for position in [column, row] {
        push_position(&mut bytes, position, utf8)?;
    }
    Some(bytes)
}

/// A 1-based position as a character: one byte up to 223, or UTF-8 up to
/// 2015 in the UTF-8 encoding.
fn push_position(bytes: &mut Vec<u8>, position: usize, utf8: bool) -> Option<()> {
    let value = u32::try_from(position.saturating_add(32)).ok()?;
    if utf8 {
        let ch = char::from_u32(value).filter(|_| value <= 0x7FF)?;
        let mut buffer = [0; 4];
        bytes.extend_from_slice(ch.encode_utf8(&mut buffer).as_bytes());
    } else {
        bytes.push(u8::try_from(value).ok()?);
    }
    Some(())
}

/// What the terminal sends when the window gains or loses focus while the
/// application asked for focus reports.
pub fn focus_report(gained: bool) -> &'static [u8] {
    if gained {
        b"\x1b[I"
    } else {
        b"\x1b[O"
    }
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

/// The modifiers of a key and the key under them, nested wrappers included.
fn peel(mut key: &KeyInput) -> (Modifiers, &KeyInput) {
    let mut mods = Modifiers::default();
    while let KeyInput::Modified {
        mods: inner,
        key: under,
    } = key
    {
        mods = mods.union(*inner);
        key = &**under;
    }
    (mods, key)
}

pub(super) fn key_bytes(key: &KeyInput, modes: &KeyModes) -> Result<Vec<u8>, SessionError> {
    let (mods, key) = peel(key);
    if let Some(sequence) = escape_sequence(key, mods, modes) {
        return Ok(sequence);
    }
    let mut bytes = match key {
        KeyInput::Enter | KeyInput::Char(_) | KeyInput::Alt(_) | KeyInput::Function(_) => vec![],
        KeyInput::Backspace => vec![backspace_byte(modes.backspace)],
        KeyInput::Tab if mods.shift => b"\x1b[Z".to_vec(),
        KeyInput::Tab => vec![0x09],
        KeyInput::BackTab => b"\x1b[Z".to_vec(),
        KeyInput::Escape => vec![0x1B],
        KeyInput::Ctrl(ch) => {
            let byte = ctrl_byte(*ch).ok_or(SessionError::NoControlCode { ch: *ch })?;
            vec![byte]
        }
        KeyInput::Keypad(key) => keypad_bytes(*key, modes.app_keypad),
        // Handled by `escape_sequence`, which takes every other key.
        KeyInput::Delete
        | KeyInput::Arrow(_)
        | KeyInput::Home
        | KeyInput::End
        | KeyInput::Insert
        | KeyInput::PageUp
        | KeyInput::PageDown
        | KeyInput::Modified { .. } => vec![],
    };
    if mods.alt && !bytes.is_empty() {
        bytes.insert(0, 0x1B);
    }
    Ok(bytes)
}

fn backspace_byte(key: BackspaceKey) -> u8 {
    match key {
        BackspaceKey::Bs => 0x08,
        BackspaceKey::Del => 0x7F,
    }
}

fn keypad_bytes(key: KeypadKey, application: bool) -> Vec<u8> {
    if application {
        return key
            .application_final()
            .map(|last| vec![0x1B, b'O', last])
            .unwrap_or_default();
    }
    // Enter is the session's newline, so it is empty here like `Enter`.
    match key.plain() {
        Some(KeyInput::Char(ch)) => vec![ch as u8],
        _ => vec![],
    }
}

/// How a navigation or function key is written.
enum Shape {
    /// `CSI <final>`, or `SS3 <final>` in application cursor mode.
    Cursor(u8),
    /// `SS3 <final>`.
    Function(u8),
    /// `CSI <number> ~`.
    Tilde(u8),
}

fn shape(key: &KeyInput) -> Option<Shape> {
    Some(match key {
        KeyInput::Arrow(Direction::Up) => Shape::Cursor(b'A'),
        KeyInput::Arrow(Direction::Down) => Shape::Cursor(b'B'),
        KeyInput::Arrow(Direction::Right) => Shape::Cursor(b'C'),
        KeyInput::Arrow(Direction::Left) => Shape::Cursor(b'D'),
        KeyInput::Home => Shape::Cursor(b'H'),
        KeyInput::End => Shape::Cursor(b'F'),
        KeyInput::Insert => Shape::Tilde(2),
        KeyInput::Delete => Shape::Tilde(3),
        KeyInput::PageUp => Shape::Tilde(5),
        KeyInput::PageDown => Shape::Tilde(6),
        KeyInput::Function(1) => Shape::Function(b'P'),
        KeyInput::Function(2) => Shape::Function(b'Q'),
        KeyInput::Function(3) => Shape::Function(b'R'),
        KeyInput::Function(4) => Shape::Function(b'S'),
        KeyInput::Function(number) => Shape::Tilde(function_code(*number)?),
        _ => return None,
    })
}

/// The number in `CSI <number> ~` for F5 to F20.
fn function_code(number: u8) -> Option<u8> {
    const CODES: [u8; 16] = [
        15, 17, 18, 19, 20, 21, 23, 24, 25, 26, 28, 29, 31, 32, 33, 34,
    ];
    let index = usize::from(number.checked_sub(5)?);
    CODES.get(index).copied()
}

/// The sequence of a navigation or function key, with the xterm modifier
/// parameter when a modifier is held. `None` for any other key.
fn escape_sequence(key: &KeyInput, mods: Modifiers, modes: &KeyModes) -> Option<Vec<u8>> {
    let shape = shape(key)?;
    let modified = !mods.is_empty();
    let param = mods.xterm_param();
    Some(
        match shape {
            Shape::Cursor(last) if modified => format!("\x1b[1;{param}{}", char::from(last)),
            Shape::Function(last) if modified => format!("\x1b[1;{param}{}", char::from(last)),
            Shape::Cursor(last) if modes.app_cursor => format!("\x1bO{}", char::from(last)),
            Shape::Cursor(last) => format!("\x1b[{}", char::from(last)),
            Shape::Function(last) => format!("\x1bO{}", char::from(last)),
            Shape::Tilde(code) if modified => format!("\x1b[{code};{param}~"),
            Shape::Tilde(code) => format!("\x1b[{code}~"),
        }
        .into_bytes(),
    )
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

impl Session {
    /// One key. Characters go through the session encoding, Enter through
    /// the transmit newline; the rest are fixed sequences.
    pub(super) fn send_key(&mut self, key: KeyInput) -> Result<(), SessionError> {
        let terminal = self.screen.modes();
        let modes = KeyModes {
            app_cursor: terminal.app_cursor,
            app_keypad: terminal.app_keypad,
            backspace: self.backspace,
        };
        let (mods, key) = peel(&key);
        // A keypad key outside application mode is the character it shows.
        let plain = match key {
            KeyInput::Keypad(keypad) if !modes.app_keypad => match keypad.plain() {
                Some(plain) => Some(plain),
                None => return Ok(()),
            },
            _ => None,
        };
        match plain.as_ref().unwrap_or(key) {
            KeyInput::Char(ch) => self.send_char(*ch, mods),
            KeyInput::Alt(ch) => self.send_char(*ch, Modifiers { alt: true, ..mods }),
            KeyInput::Enter => self.send_enter(mods),
            other => {
                let bytes = key_bytes(&other.clone().with_mods(mods), &modes)?;
                if bytes.is_empty() {
                    Ok(())
                } else {
                    self.queue_bytes(bytes)
                }
            }
        }
    }

    fn send_char(&mut self, ch: char, mods: Modifiers) -> Result<(), SessionError> {
        let text = ch.to_string();
        let bytes = if mods.ctrl {
            vec![ctrl_byte(ch).ok_or(SessionError::NoControlCode { ch })?]
        } else {
            codec::encode(self.encoding, &text).map_err(|ch| SessionError::Unmappable { ch })?
        };
        if mods.ctrl || mods.alt {
            let mut prefixed = Vec::with_capacity(bytes.len() + 1);
            if mods.alt {
                prefixed.push(0x1B);
            }
            prefixed.extend(bytes);
            return self.queue_bytes(prefixed);
        }
        self.queue_encoded(&text, &bytes)
    }

    fn send_enter(&mut self, mods: Modifiers) -> Result<(), SessionError> {
        // Enter jumps back to the latest output; other keys do not.
        self.screen.scroll_bottom();
        let mut bytes = Vec::new();
        if mods.alt {
            bytes.push(0x1B);
        }
        bytes.extend_from_slice(codec::transmit_newline(self.newline.transmit));
        self.queue_bytes(bytes)?;
        if self.local_echo {
            self.screen.echo_newline();
        }
        Ok(())
    }

    /// A mouse report, when the application asked for it and the port is
    /// open.
    pub(super) fn send_mouse(&mut self, report: MouseReport) -> Result<(), SessionError> {
        if !matches!(self.link, Link::Open { .. }) {
            return Ok(());
        }
        match encode_mouse(report, &self.screen.modes()) {
            Some(bytes) => self.queue_bytes(bytes),
            None => Ok(()),
        }
    }

    /// A focus report, when the application asked for it and the port is
    /// open.
    pub(super) fn send_focus(&mut self, gained: bool) -> Result<(), SessionError> {
        if !matches!(self.link, Link::Open { .. }) || !self.screen.modes().focus_reporting {
            return Ok(());
        }
        self.queue_bytes(focus_report(gained).to_vec())
    }
}
