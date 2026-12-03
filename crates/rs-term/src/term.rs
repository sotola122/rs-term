//! Raw mode, the alternate screen, and restoring both on drop or panic.

use std::io::{self, stdout, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use crossterm::cursor::{SetCursorStyle, Show};
use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, supports_keyboard_enhancement, EnterAlternateScreen,
    LeaveAlternateScreen,
};

/// Push the host terminal's window title onto its title stack.
const PUSH_TITLE: &str = "\x1b[22;0t";
/// Pop it again: the title the host had before we started.
const POP_TITLE: &str = "\x1b[23;0t";

/// Set while the keyboard enhancement flags are pushed, so `restore_terminal`
/// pops them only when we pushed them.
static KEYBOARD_ENHANCED: AtomicBool = AtomicBool::new(false);
/// Set while the host title is pushed on the title stack.
static TITLE_PUSHED: AtomicBool = AtomicBool::new(false);

pub struct TermGuard;

impl TermGuard {
    pub fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        // From here the guard exists, so a failure below drops it and
        // `restore_terminal` undoes whatever was already switched on.
        let guard = Self;
        execute!(
            stdout(),
            EnterAlternateScreen,
            EnableMouseCapture,
            EnableBracketedPaste,
            EnableFocusChange
        )?;
        // Disambiguated escape codes let the keypad and modified keys come
        // through on terminals that speak the kitty protocol; any other
        // terminal is left alone.
        if matches!(supports_keyboard_enhancement(), Ok(true)) {
            KEYBOARD_ENHANCED.store(true, Ordering::SeqCst);
            execute!(
                stdout(),
                PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
            )?;
        }
        Ok(guard)
    }
}

impl Drop for TermGuard {
    fn drop(&mut self) {
        restore_terminal();
    }
}

/// Save the host's pane title so `restore_terminal` can bring it back. Call
/// it once, only when the title feature is on.
pub fn push_host_title() -> io::Result<()> {
    TITLE_PUSHED.store(true, Ordering::SeqCst);
    let mut out = stdout();
    out.write_all(PUSH_TITLE.as_bytes())?;
    out.flush()
}

pub fn restore_terminal() {
    let mut out = stdout();
    let _ = disable_raw_mode();
    if KEYBOARD_ENHANCED.swap(false, Ordering::SeqCst) {
        let _ = execute!(out, PopKeyboardEnhancementFlags);
    }
    // The cursor is the host's own again: shown, in the shape the user set.
    let _ = execute!(
        out,
        DisableFocusChange,
        DisableBracketedPaste,
        DisableMouseCapture,
        Show,
        SetCursorStyle::DefaultUserShape,
        LeaveAlternateScreen
    );
    if TITLE_PUSHED.swap(false, Ordering::SeqCst) {
        let _ = out.write_all(POP_TITLE.as_bytes());
    }
    let _ = out.flush();
}

/// Sends `wanted` to the host terminal when it differs from `sent`, the style
/// sent last, and records it. `None` (the cursor is hidden or drawn in its
/// cell) leaves the host cursor as it is.
pub fn apply_cursor_style(
    out: &mut impl Write,
    wanted: Option<SetCursorStyle>,
    sent: &mut Option<SetCursorStyle>,
) -> io::Result<()> {
    let Some(style) = wanted else {
        return Ok(());
    };
    if *sent == Some(style) {
        return Ok(());
    }
    execute!(out, style)?;
    *sent = Some(style);
    Ok(())
}

pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        previous(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cursor_style_is_sent_once_until_it_changes() {
        let mut out = Vec::new();
        let mut sent = None;
        let steady = Some(SetCursorStyle::SteadyBar);
        apply_cursor_style(&mut out, steady, &mut sent).unwrap();
        let first = out.len();
        assert!(first > 0);
        apply_cursor_style(&mut out, steady, &mut sent).unwrap();
        assert_eq!(out.len(), first);
        // A frame without a host cursor sends nothing and forgets nothing.
        apply_cursor_style(&mut out, None, &mut sent).unwrap();
        apply_cursor_style(&mut out, steady, &mut sent).unwrap();
        assert_eq!(out.len(), first);
        let blinking = Some(SetCursorStyle::BlinkingBar);
        apply_cursor_style(&mut out, blinking, &mut sent).unwrap();
        assert!(out.len() > first);
        assert_eq!(sent, blinking);
    }
}
