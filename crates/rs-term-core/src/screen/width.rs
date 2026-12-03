//! Ambiguous East Asian Width: the `ambiguous_width` setting, what `auto`
//! looks at, and the rule that applies the answer to the grid.

use alacritty_terminal::index::Column;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::Term;
use alacritty_terminal::vte::ansi::Handler;

use unicode_width::UnicodeWidthChar;

use super::reply::ReplyListener;

/// The `ambiguous_width` setting and `--ambiguous-width` option.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AmbiguousWidth {
    /// Ambiguous characters take one cell.
    One,
    /// Ambiguous characters take two cells.
    Two,
    #[default]
    Auto,
}

impl AmbiguousWidth {
    pub fn parse(text: &str) -> Option<Self> {
        match text.to_ascii_lowercase().as_str() {
            "1" => Some(Self::One),
            "2" => Some(Self::Two),
            "auto" => Some(Self::Auto),
            _ => None,
        }
    }

    /// Whether ambiguous characters are two cells wide on this console.
    pub fn resolve(self) -> bool {
        match self {
            Self::One => false,
            Self::Two => true,
            Self::Auto => ambiguous_wide_auto(&ConsoleEnv::from_process()),
        }
    }
}

/// What `auto` looks at. Kept apart from the process so it can be tested.
/// Environment variables are not used: they are inherited, so a conhost
/// window started from Windows Terminal or VS Code would still carry
/// `WT_SESSION` or `TERM_PROGRAM`. The console is asked instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConsoleEnv {
    pub windows: bool,
    /// The console window is a visible `ConsoleWindowClass` window, as a real
    /// conhost's is. A ConPTY host (Windows Terminal, VS Code, Cursor) gives
    /// a `PseudoConsoleWindow`, which is hidden or empty, and a process
    /// without a console has none.
    pub visible_console_window: bool,
    /// The console output code page (`GetConsoleOutputCP`), if known.
    pub code_page: Option<u32>,
}

impl ConsoleEnv {
    pub fn from_process() -> Self {
        Self {
            windows: cfg!(windows),
            visible_console_window: console_window_visible(),
            code_page: console_output_cp(),
        }
    }
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn GetConsoleOutputCP() -> u32;
        pub fn GetConsoleWindow() -> *mut c_void;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        pub fn IsWindowVisible(hwnd: *mut c_void) -> i32;
        pub fn GetClassNameW(hwnd: *mut c_void, text: *mut u16, max: i32) -> i32;
    }
}

#[cfg(windows)]
fn console_output_cp() -> Option<u32> {
    // SAFETY: no arguments; returns 0 when there is no console.
    match unsafe { win::GetConsoleOutputCP() } {
        0 => None,
        page => Some(page),
    }
}

#[cfg(windows)]
fn console_window_visible() -> bool {
    // SAFETY: GetConsoleWindow takes no arguments and returns null without a
    // window; the other calls accept any handle value, and the buffer is as
    // long as the length passed.
    unsafe {
        let hwnd = win::GetConsoleWindow();
        if hwnd.is_null() || win::IsWindowVisible(hwnd) == 0 {
            return false;
        }
        let mut name = [0u16; 64];
        let len = win::GetClassNameW(hwnd, name.as_mut_ptr(), name.len() as i32);
        let len = usize::try_from(len).unwrap_or(0);
        String::from_utf16_lossy(&name[..len]) == "ConsoleWindowClass"
    }
}

#[cfg(not(windows))]
fn console_output_cp() -> Option<u32> {
    None
}

#[cfg(not(windows))]
fn console_window_visible() -> bool {
    false
}

/// conhost with a CJK output code page (932, 936, 949, 950) draws ambiguous
/// characters two cells wide. ConPTY hosts such as Windows Terminal and VS
/// Code do not, and their console window is a pseudo-window.
pub fn ambiguous_wide_auto(env: &ConsoleEnv) -> bool {
    env.windows
        && env.visible_console_window
        && matches!(env.code_page, Some(932 | 936 | 949 | 950))
}

/// Ambiguous East Asian Width: one cell by `unicode-width`, two by its CJK
/// table. That table leaves Greek and Cyrillic letters at one cell, but
/// conhost draws them two cells wide (measured on code page 932), so they
/// are added. Box drawing and block elements stay narrow (conhost draws
/// them one cell wide).
pub(crate) fn is_ambiguous_wide(c: char) -> bool {
    if c.width() != Some(1) || ('\u{2500}'..='\u{259F}').contains(&c) {
        return false;
    }
    c.width_cjk() == Some(2)
        || matches!(
            c,
            '\u{0391}'..='\u{03A1}'
                | '\u{03A3}'..='\u{03A9}'
                | '\u{03B1}'..='\u{03C1}'
                | '\u{03C3}'..='\u{03C9}'
                | '\u{0401}'
                | '\u{0410}'..='\u{044F}'
                | '\u{0451}'
        )
}

/// `Term::input`, except an ambiguous character takes two cells when `wide`.
/// `Term` stores a real 2-cell character (wrap, insert mode and spacers
/// included); the stand-in is then replaced in the grid. After `input` the
/// cursor sits past the pair (col - 2), or on the pair's spacer with
/// `input_needs_wrap` set when the pair ends the row (col - 1).
pub(super) fn put_char(term: &mut Term<ReplyListener>, c: char, wide: bool) {
    if !(wide && is_ambiguous_wide(c)) {
        term.input(c);
        return;
    }
    term.input('\u{3000}');
    let cursor = &term.grid().cursor;
    let (line, col) = (cursor.point.line, cursor.point.column.0);
    let first = if cursor.input_needs_wrap {
        col.checked_sub(1)
    } else {
        col.checked_sub(2)
    };
    if let Some(first) = first {
        let cell = &mut term.grid_mut()[line][Column(first)];
        if cell.flags.contains(Flags::WIDE_CHAR) {
            cell.c = c;
        }
    }
}
