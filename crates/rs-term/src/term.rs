//! Raw mode, the alternate screen, and restoring both on drop or panic.

use std::io::{self, stdout, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::ThreadId;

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
        // terminal is left alone. `REPORT_ALL_KEYS_AS_ESCAPE_CODES` would also
        // tag keypad digits that produce text, but it turns every text key
        // into a `CSI u` code, and crossterm drops the associated text (it
        // reads only the key code and, with `REPORT_ALTERNATE_KEYS`, the
        // shifted code point): Shift, AltGr, dead keys and IME input would
        // no longer arrive as the typed character. So only the keypad keys
        // that produce no text (Enter, arrows, ...) are told apart.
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

/// Whether a panic on `current` is one on the UI thread `ui`. Only that one
/// leaves the terminal unusable: a panic on a worker thread is a lost port,
/// which the UI survives and reports, so the host terminal must stay as it is.
fn panicked_on_ui_thread(ui: ThreadId, current: ThreadId) -> bool {
    ui == current
}

/// Install the panic hook that restores the host terminal. Call it on the UI
/// thread: that thread is the only one whose panic restores the terminal.
pub fn install_panic_hook() {
    let ui = std::thread::current().id();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if panicked_on_ui_thread(ui, std::thread::current().id()) {
            restore_terminal();
        }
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

    #[test]
    fn only_a_panic_on_the_ui_thread_restores_the_terminal() {
        let ui = std::thread::current().id();
        assert!(panicked_on_ui_thread(ui, ui));
        let worker = std::thread::spawn(|| std::thread::current().id())
            .join()
            .unwrap();
        assert!(!panicked_on_ui_thread(ui, worker));
    }
}
