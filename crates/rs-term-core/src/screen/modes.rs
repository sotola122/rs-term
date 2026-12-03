//! The terminal modes the frontend needs to encode keys, mouse and focus.

use alacritty_terminal::term::TermMode;

/// Which mouse events the application asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MouseMode {
    /// No mouse reporting; the terminal keeps the mouse for itself.
    #[default]
    Off,
    /// DECSET 9: button presses only, without modifiers.
    X10,
    /// DECSET 1000: presses, releases and the wheel.
    Normal,
    /// DECSET 1002: also motion while a button is held.
    ButtonEvent,
    /// DECSET 1003: also motion with no button held.
    AnyEvent,
}

/// How a mouse report is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MouseEncoding {
    /// `CSI M` plus three bytes; positions stop at 223.
    #[default]
    Default,
    /// DECSET 1005: like `Default`, with positions as UTF-8 (up to 2015).
    Utf8,
    /// DECSET 1006: `CSI <` with decimal parameters; no position limit.
    Sgr,
}

/// The modes of the screen that change what the keyboard, the mouse and the
/// window focus send.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TermModes {
    /// DECCKM: arrows (and Home/End) send `SS3` instead of `CSI`.
    pub app_cursor: bool,
    /// DECKPAM: the keypad sends `SS3` sequences instead of characters.
    pub app_keypad: bool,
    /// Which mouse events to report.
    pub mouse: MouseMode,
    /// How to write a mouse report.
    pub mouse_encoding: MouseEncoding,
    /// DECSET 1004: report focus in and out.
    pub focus_reporting: bool,
    /// DECSET 2004: wrap pasted text in markers.
    pub bracketed_paste: bool,
    /// The alternate screen is active (DECSET 1049 and the like): a
    /// full-screen application, which has no scrollback of its own here.
    pub alt_screen: bool,
}

impl TermModes {
    pub(super) fn from_term(mode: TermMode) -> Self {
        let mouse = if mode.contains(TermMode::MOUSE_MOTION) {
            MouseMode::AnyEvent
        } else if mode.contains(TermMode::MOUSE_DRAG) {
            MouseMode::ButtonEvent
        } else if mode.contains(TermMode::MOUSE_REPORT_CLICK) {
            MouseMode::Normal
        } else {
            MouseMode::Off
        };
        let mouse_encoding = if mode.contains(TermMode::SGR_MOUSE) {
            MouseEncoding::Sgr
        } else if mode.contains(TermMode::UTF8_MOUSE) {
            MouseEncoding::Utf8
        } else {
            MouseEncoding::Default
        };
        Self {
            app_cursor: mode.contains(TermMode::APP_CURSOR),
            app_keypad: mode.contains(TermMode::APP_KEYPAD),
            mouse,
            mouse_encoding,
            focus_reporting: mode.contains(TermMode::FOCUS_IN_OUT),
            bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
            alt_screen: mode.contains(TermMode::ALT_SCREEN),
        }
    }
}
