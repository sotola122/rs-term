//! Macro files: scripted sends and waits.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rs_term_core::{Input, MacroAction, MacroEngine, Message, Severity};

use super::format::send_pace;
use super::{read_at_most, App, Modal, BREAK_HOLD};

/// The biggest macro file read.
const MAX_MACRO_BYTES: usize = 1024 * 1024;

/// The macro that is running.
pub(super) struct MacroRun {
    engine: MacroEngine,
    /// The file name, for the status line and messages.
    name: String,
    /// When the macro started: the macro's own clock runs from here, minus
    /// the time a file transfer held the line.
    start: Instant,
    /// The time spent waiting out file transfers so far.
    held: Duration,
    /// When the current wait for a transfer began.
    held_since: Option<Instant>,
}

impl App {
    /// Prefix `m`: asks for a macro file and runs it; while one runs, stops
    /// it.
    pub(super) fn macro_command(&mut self) {
        if self.macro_run.is_some() {
            self.stop_macro();
            return;
        }
        let dir = std::env::current_dir()
            .map(|dir| dir.join("").display().to_string())
            .unwrap_or_default();
        self.open_text(Modal::MacroPath, dir);
    }

    /// Runs the macro file at `path`. Also the entry for `--macro`, once the
    /// connect has started.
    pub(super) fn run_macro_file(&mut self, path: PathBuf) {
        if self.macro_run.is_some() {
            let message = Message::error("A macro is already running; stop it first");
            self.session.set_message(message);
            return;
        }
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into(),
        );
        match load_macro(&path) {
            Ok(engine) => {
                self.session.set_rx_tap(true);
                self.session.clear_note();
                self.macro_run = Some(MacroRun {
                    engine,
                    name,
                    start: Instant::now(),
                    held: Duration::ZERO,
                    held_since: None,
                });
            }
            Err(text) => {
                let message = Message::error(format!("Macro {name}: {text}"));
                self.session.set_message(message);
            }
        }
    }

    /// The status line text while a macro runs.
    pub(super) fn macro_status(&self) -> Option<(Severity, String)> {
        let run = self.macro_run.as_ref()?;
        Some((Severity::Info, format!("MACRO {}", run.name)))
    }

    /// Feeds the running macro the text received since the last loop. True
    /// when the screen should be redrawn.
    pub(super) fn macro_tick(&mut self, received: &str) -> bool {
        self.macro_step(Instant::now(), received)
    }

    /// While a file transfer owns the line the macro is held: it sends
    /// nothing, and its clock stands still, so a `wait` timeout does not
    /// run out during the transfer. It goes on when the transfer ends.
    fn macro_step(&mut self, now: Instant, received: &str) -> bool {
        if self.opening.is_some() {
            return false;
        }
        let busy = self.transfer_active();
        let Some(run) = self.macro_run.as_mut() else {
            return false;
        };
        if busy {
            run.held_since.get_or_insert(now);
            return false;
        }
        if let Some(since) = run.held_since.take() {
            run.held += now.saturating_duration_since(since);
        }
        let own = now.saturating_duration_since(run.start);
        let clock = run.start + own.saturating_sub(run.held);
        let actions = run.engine.step(clock, received);
        let any = !actions.is_empty();
        for action in actions {
            if !self.macro_action(action) {
                break;
            }
        }
        any
    }

    /// Carries out one action. False when the macro ended.
    fn macro_action(&mut self, action: MacroAction) -> bool {
        let done = match action {
            MacroAction::Send(text) => self.macro_send(&text, false),
            MacroAction::SendLine(text) => self.macro_send(&text, true),
            MacroAction::SendBytes(bytes) => self.macro_send_bytes(bytes),
            MacroAction::Break => self.macro_input(Input::Break { hold: BREAK_HOLD }),
            MacroAction::LogOpen(path) => self.macro_log_open(path),
            MacroAction::LogClose => {
                self.stop_log();
                Ok(())
            }
            MacroAction::Message(text) => {
                self.session.set_message(Message::info(text));
                Ok(())
            }
            MacroAction::Finished => {
                self.end_macro(None);
                return false;
            }
            MacroAction::Failed(text) => {
                self.end_macro(Some(text));
                return false;
            }
        };
        match done {
            Ok(()) => true,
            Err(text) => {
                self.end_macro(Some(text));
                false
            }
        }
    }

    fn macro_send(&mut self, text: &str, newline: bool) -> Result<(), String> {
        let (char_delay, line_delay) = send_pace(&self.settings.send).unwrap_or_default();
        self.session
            .send_literal(text, newline, char_delay, line_delay)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn macro_send_bytes(&mut self, bytes: Vec<u8>) -> Result<(), String> {
        let (char_delay, line_delay) = send_pace(&self.settings.send).unwrap_or_default();
        self.session
            .send_paced(bytes, char_delay, line_delay)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn macro_input(&mut self, input: Input) -> Result<(), String> {
        self.session
            .apply_input(input)
            .map_err(|error| error.to_string())
    }

    /// A log that cannot start ends the macro: the rest would go unlogged.
    fn macro_log_open(&mut self, path: PathBuf) -> Result<(), String> {
        let message = self.start_log(path);
        if message.severity == Severity::Error {
            return Err(message.text);
        }
        self.session.set_message(message);
        Ok(())
    }

    /// Ends the macro: `error` is why it stopped, none when it finished.
    fn end_macro(&mut self, error: Option<String>) {
        let Some(run) = self.macro_run.take() else {
            return;
        };
        match error {
            Some(text) => {
                let message = Message::error(format!("Macro {} stopped: {text}", run.name));
                self.session.set_message(message);
            }
            None if self.session.note().is_none() => {
                let message = Message::info(format!("Macro finished: {}", run.name));
                self.session.set_message(message);
            }
            None => {}
        }
    }

    /// Prefix `m` while a macro runs.
    fn stop_macro(&mut self) {
        if let Some(run) = self.macro_run.take() {
            let message = Message::info(format!("Macro stopped: {}", run.name));
            self.session.set_message(message);
        }
    }
}

/// Reads and parses a macro file (UTF-8, with or without a BOM).
fn load_macro(path: &Path) -> Result<MacroEngine, String> {
    let read_error = |error: std::io::Error| format!("Cannot read the file (OS: {error})");
    if !std::fs::metadata(path).map_err(read_error)?.is_file() {
        return Err("Not a regular file".into());
    }
    let file = File::open(path).map_err(read_error)?;
    let bytes = read_at_most(file, MAX_MACRO_BYTES)?.ok_or("The file is larger than 1 MiB")?;
    let text = String::from_utf8(bytes).map_err(|_| "The file is not UTF-8")?;
    MacroEngine::parse(text.trim_start_matches('\u{feff}')).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use rs_term_core::Settings;

    use super::*;
    use crate::cli::Cli;

    fn app() -> App {
        let mut app = App::with_settings(Cli::default(), Settings::default(), None);
        app.close_modal();
        app
    }

    fn script(name: &str, text: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rs-term-macro-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        path
    }

    fn note(app: &App) -> (Severity, String) {
        app.status_view().message.expect("a message")
    }

    fn prefix_m(app: &mut App) {
        app.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        app.on_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
    }

    #[test]
    fn a_missing_file_and_a_bad_script_are_reported_with_the_file_and_line() {
        let mut app = app();
        app.run_macro_file(PathBuf::from("/nonexistent/none.ttl"));
        let (severity, text) = note(&app);
        assert_eq!(severity, Severity::Error);
        assert!(
            text.starts_with("Macro none.ttl: Cannot read the file"),
            "{text}"
        );

        app.run_macro_file(script("bad.ttl", "send 'a'\nfrobnicate\n"));
        assert_eq!(
            note(&app),
            (
                Severity::Error,
                "Macro bad.ttl: line 2: unknown command 'frobnicate'".into()
            )
        );
        assert!(app.macro_run.is_none());
    }

    #[test]
    fn a_running_macro_shows_in_the_status_line_and_stops_with_prefix_m() {
        let mut app = app();
        app.run_macro_file(script("wait.ttl", "wait 'never'\n"));
        assert_eq!(note(&app), (Severity::Info, "MACRO wait.ttl".into()));
        assert!(!app.macro_tick(""));
        prefix_m(&mut app);
        assert!(app.macro_run.is_none());
        assert_eq!(
            note(&app),
            (Severity::Info, "Macro stopped: wait.ttl".into())
        );
    }

    #[test]
    fn received_text_drives_the_waits_of_the_macro() {
        let mut app = app();
        app.run_macro_file(script("rx.ttl", "wait 'login:'\ndispstr 'seen'\n"));
        assert!(!app.macro_tick("boot ... log"));
        assert!(app.macro_tick("in: "));
        assert_eq!(note(&app), (Severity::Info, "seen".into()));
        assert!(app.macro_run.is_none());
    }

    #[test]
    fn a_macro_that_ends_says_so_unless_it_left_a_message() {
        let mut app = app();
        app.run_macro_file(script("quiet.ttl", "x = 1\n"));
        assert!(app.macro_tick(""));
        assert_eq!(
            note(&app),
            (Severity::Info, "Macro finished: quiet.ttl".into())
        );
        app.run_macro_file(script("loud.ttl", "messagebox 'done'\n"));
        assert!(app.macro_tick(""));
        assert_eq!(note(&app), (Severity::Info, "done".into()));
    }

    #[test]
    fn sending_without_a_port_stops_the_macro_with_the_reason() {
        let mut app = app();
        app.run_macro_file(script("send.ttl", "sendln 'AT'\n"));
        assert!(app.macro_tick(""));
        let (severity, text) = note(&app);
        assert_eq!(severity, Severity::Error);
        assert!(text.starts_with("Macro send.ttl stopped: "), "{text}");
        assert!(app.macro_run.is_none());
    }

    #[test]
    fn a_failing_script_reports_its_line() {
        let mut app = app();
        app.run_macro_file(script("div.ttl", "\nx = 1 / 0\n"));
        assert!(app.macro_tick(""));
        assert_eq!(
            note(&app),
            (
                Severity::Error,
                "Macro div.ttl stopped: line 2: division by zero".into()
            )
        );
    }

    #[test]
    fn prefix_m_asks_for_a_path_and_runs_the_file() {
        let mut app = app();
        prefix_m(&mut app);
        assert_eq!(app.modal, Some(Modal::MacroPath));
        assert!(app.input.ends_with(std::path::MAIN_SEPARATOR));
        let path = script("ask.ttl", "wait 'x'\n");
        app.input = path.display().to_string();
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.modal.is_none());
        assert_eq!(note(&app), (Severity::Info, "MACRO ask.ttl".into()));
        app.run_macro_file(path);
        assert_eq!(note(&app).0, Severity::Error);
    }

    #[test]
    fn the_macro_option_runs_the_file_at_startup() {
        let cli = Cli {
            macro_file: Some(script("boot.ttl", "wait 'x'\n")),
            ..Cli::default()
        };
        let app = App::with_settings(cli, Settings::default(), None);
        assert_eq!(note(&app), (Severity::Info, "MACRO boot.ttl".into()));

        let cli = Cli {
            macro_file: Some(PathBuf::from("/nonexistent/boot.macro")),
            ..Cli::default()
        };
        let app = App::with_settings(cli, Settings::default(), None);
        assert!(note(&app).1.starts_with("Macro boot.macro: Cannot read"));
    }

    #[test]
    fn an_empty_path_is_refused() {
        let mut app = app();
        prefix_m(&mut app);
        app.input.clear();
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.modal, Some(Modal::MacroPath));
        assert_eq!(app.modal_error.as_deref(), Some("Path is empty"));
    }

    #[test]
    fn a_macro_waits_for_a_transfer_before_it_sends() {
        let mut app = app();
        app.begin_stub_transfer();
        app.run_macro_file(script("held.ttl", "sendln 'AT'\n"));
        let t0 = app.macro_run.as_ref().unwrap().start;
        // The send would fail without a port and end the macro; it is held.
        assert!(!app.macro_step(t0, ""));
        assert!(!app.macro_step(t0 + Duration::from_secs(5), ""));
        assert!(app.macro_run.is_some());
        app.end_stub_transfer();
        assert!(app.macro_step(t0 + Duration::from_secs(6), ""));
        let (severity, text) = note(&app);
        assert_eq!(severity, Severity::Error);
        assert!(text.starts_with("Macro held.ttl stopped: "), "{text}");
    }

    #[test]
    fn the_wait_timeout_of_a_macro_does_not_run_during_a_transfer() {
        let mut app = app();
        app.run_macro_file(script("clock.ttl", "timeout = 2\nwait 'ok'\nsendln 'AT'\n"));
        let t0 = app.macro_run.as_ref().unwrap().start;
        let at = |secs: u64| t0 + Duration::from_secs(secs);
        assert!(!app.macro_step(at(0), ""));
        app.begin_stub_transfer();
        assert!(!app.macro_step(at(1), ""));
        assert!(!app.macro_step(at(100), ""));
        app.end_stub_transfer();
        // One second of the two has passed on the macro's own clock.
        assert!(!app.macro_step(at(101), ""));
        assert!(app.macro_run.is_some());
        // Now it runs out, the wait gives up and the send ends the macro.
        assert!(app.macro_step(at(103), ""));
        assert!(app.macro_run.is_none());
    }

    #[test]
    fn a_transfer_is_refused_while_a_macro_runs() {
        let mut app = app();
        app.run_macro_file(script("busy.ttl", "wait 'x'\n"));
        app.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        app.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        assert_eq!(
            note(&app),
            (
                Severity::Error,
                "A macro is running; stop it before a transfer".into()
            )
        );
        assert!(app.modal.is_none());
        assert!(!app.transfer_active());
    }
}
