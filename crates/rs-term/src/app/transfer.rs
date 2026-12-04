//! XMODEM / YMODEM / ZMODEM file transfer: the menu, the path prompt, and
//! the running transfer that owns the line.

use std::path::{PathBuf, MAIN_SEPARATOR};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent};
use rs_term_core::{
    start, Link, Message, Protocol, SessionError, Severity, Transfer, TransferJob,
    TransferProgress, TransferStatus,
};

use crate::keys::{self, Action, Command, Focus};

use super::{App, Modal};

const PROTOCOLS: [Protocol; 4] = [
    Protocol::Xmodem,
    Protocol::Xmodem1k,
    Protocol::Ymodem,
    Protocol::Zmodem,
];

/// What the menu has chosen, and the transfer that is running.
#[derive(Default)]
pub(super) struct TransferUi {
    /// Index into `PROTOCOLS`; kept for the next time the menu opens.
    protocol: usize,
    receive: bool,
    /// The menu row: 0 protocol, 1 direction.
    row: usize,
    active: Option<Active>,
}

struct Active {
    transfer: Box<dyn Transfer>,
    protocol: Protocol,
    receive: bool,
    /// What the status line shows.
    progress: TransferProgress,
    cancelled: bool,
    /// The transfer has ended and the line is kept until its last bytes have
    /// left the port or this time has passed.
    closing: Option<Instant>,
}

impl App {
    /// Prefix `x`: cancels the running transfer, else opens the menu.
    pub(super) fn transfer_command(&mut self) {
        if self.transfer.active.is_some() {
            return self.cancel_transfer();
        }
        if self.macro_run.is_some() {
            self.session.set_message(Message::error(
                "A macro is running; stop it before a transfer",
            ));
            return;
        }
        if !matches!(self.session.link(), Link::Open { .. }) {
            self.session
                .set_message(Message::error("No open port to transfer on"));
            return;
        }
        self.transfer.row = 0;
        self.open_text(Modal::TransferMenu, String::new());
    }

    /// A transfer owns the line: nothing else may write to the port.
    pub(super) fn transfer_active(&self) -> bool {
        self.transfer.active.is_some()
    }

    /// A transfer that never ends by itself, for tests of what runs next to it.
    #[cfg(test)]
    pub(super) fn begin_stub_transfer(&mut self) {
        struct Stub;
        impl Transfer for Stub {
            fn feed(&mut self, bytes: &[u8], _: Instant) -> usize {
                bytes.len()
            }
            fn poll(&mut self, _: Instant) -> TransferStatus {
                TransferStatus::Running
            }
            fn take_output(&mut self) -> Vec<u8> {
                Vec::new()
            }
            fn progress(&self) -> TransferProgress {
                TransferProgress::default()
            }
            fn cancel(&mut self) {}
        }
        self.session.set_raw_capture(true);
        let _ = self.session.reserve_tx();
        self.transfer.active = Some(Active {
            transfer: Box::new(Stub),
            protocol: Protocol::Xmodem,
            receive: false,
            progress: TransferProgress::default(),
            cancelled: false,
            closing: None,
        });
    }

    #[cfg(test)]
    pub(super) fn end_stub_transfer(&mut self) {
        self.end_transfer(Ok("done".into()));
    }

    fn chosen(&self) -> Protocol {
        PROTOCOLS[self.transfer.protocol]
    }

    fn chosen_is_xmodem(&self) -> bool {
        matches!(self.chosen(), Protocol::Xmodem | Protocol::Xmodem1k)
    }

    pub(super) fn transfer_menu_lines(&self) -> Vec<(String, bool)> {
        let ui = &self.transfer;
        let direction = if ui.receive { "Receive" } else { "Send" };
        vec![
            (
                "Up/Down row  Left/Right change  Enter next  Esc cancel".into(),
                false,
            ),
            (
                format!("Protocol   < {} >", protocol_name(self.chosen())),
                ui.row == 0,
            ),
            (format!("Direction  < {direction} >"), ui.row == 1),
        ]
    }

    pub(super) fn transfer_title(&self) -> &'static str {
        match (self.chosen(), self.transfer.receive) {
            (Protocol::Xmodem, false) => "XMODEM send",
            (Protocol::Xmodem, true) => "XMODEM receive",
            (Protocol::Xmodem1k, false) => "XMODEM-1K send",
            (Protocol::Xmodem1k, true) => "XMODEM-1K receive",
            (Protocol::Ymodem, false) => "YMODEM send",
            (Protocol::Ymodem, true) => "YMODEM receive",
            (Protocol::Zmodem, false) => "ZMODEM send",
            (Protocol::Zmodem, true) => "ZMODEM receive",
        }
    }

    pub(super) fn transfer_prompt(&self) -> &'static str {
        match (self.transfer.receive, self.chosen_is_xmodem()) {
            (false, true) => "Path of the file to send",
            (false, false) => "Files to send, separated by spaces (quote a name with spaces)",
            (true, true) => "Path of the file to create",
            (true, false) => "Directory to receive into",
        }
    }

    pub(super) fn transfer_menu_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => self.close_modal(),
            KeyCode::Enter => self.open_transfer_path(),
            KeyCode::Up => self.transfer.row = 0,
            KeyCode::Down => self.transfer.row = 1,
            KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::Char(' ') => {
                let step = if key.code == KeyCode::Left {
                    PROTOCOLS.len() - 1
                } else {
                    1
                };
                if self.transfer.row == 0 {
                    self.transfer.protocol = (self.transfer.protocol + step) % PROTOCOLS.len();
                } else {
                    self.transfer.receive = !self.transfer.receive;
                }
            }
            _ => {}
        }
    }

    /// The menu is done: ask for the path.
    pub(super) fn open_transfer_path(&mut self) {
        let directory = &self.settings.transfer.directory;
        let initial = match (self.transfer.receive, self.chosen_is_xmodem()) {
            (false, _) => String::new(),
            (true, true) if directory.is_empty() => String::new(),
            (true, true) => format!("{directory}{MAIN_SEPARATOR}"),
            (true, false) if directory.is_empty() => ".".into(),
            (true, false) => directory.clone(),
        };
        self.open_text(Modal::TransferPath, initial);
    }

    pub(super) fn confirm_transfer_path(&mut self, input: &str) {
        let job = match self.transfer_job(input.trim()) {
            Ok(job) => job,
            Err(error) => {
                self.modal_error = Some(error);
                return;
            }
        };
        if let Err(error) = self.session.reserve_tx() {
            self.modal_error = Some(match error {
                SessionError::LineBusy => {
                    "The line is busy: an earlier send is still going out; try again when it is done"
                        .into()
                }
                other => other.to_string(),
            });
            return;
        }
        match start(self.chosen(), job, Instant::now()) {
            Ok(transfer) => {
                self.close_modal();
                self.begin_transfer(transfer);
            }
            Err(error) => {
                self.session.release_tx();
                self.modal_error = Some(error);
            }
        }
    }

    fn transfer_job(&self, input: &str) -> Result<TransferJob, String> {
        let xmodem = self.chosen_is_xmodem();
        if self.transfer.receive {
            let target = match input {
                "" if xmodem => return Err("Path is empty".into()),
                "" => ".".to_string(),
                _ => one_path(input)?,
            };
            return Ok(TransferJob::Receive {
                target: PathBuf::from(target),
            });
        }
        if input.is_empty() {
            return Err("Path is empty".into());
        }
        let files = if xmodem {
            vec![one_path(input)?]
        } else {
            split_paths(input)?
        };
        Ok(TransferJob::Send {
            files: files.into_iter().map(PathBuf::from).collect(),
        })
    }

    fn begin_transfer(&mut self, transfer: Box<dyn Transfer>) {
        self.session.set_raw_capture(true);
        self.transfer.active = Some(Active {
            progress: transfer.progress(),
            transfer,
            protocol: self.chosen(),
            receive: self.transfer.receive,
            cancelled: false,
            closing: None,
        });
        // The receiver's first start character goes out now.
        self.transfer_tick();
    }

    /// Stops the running transfer. What the port had not written yet is
    /// dropped, so the protocol's cancel sequence is the next thing on the
    /// wire, and the next tick ends the transfer; the line is released once
    /// the sequence has left the port (`end_transfer`).
    pub(super) fn cancel_transfer(&mut self) {
        let Some(active) = self.transfer.active.as_mut() else {
            return;
        };
        if active.closing.is_some() {
            return;
        }
        active.cancelled = true;
        let _ = self.session.cancel_reserved_tx();
        // Output the transfer has not handed over is as stale as what was queued.
        let _ = active.transfer.take_output();
        active.transfer.cancel();
        let abort = active.transfer.take_output();
        if !abort.is_empty() {
            // A port that is gone is found by the tick.
            let _ = self.session.send_reserved(abort);
        }
        self.transfer_tick();
    }

    /// The quit path: cancels the transfer and waits (bounded by
    /// `drain_wait`) for its cancel sequence to leave the port, so the other
    /// side is not left mid-transfer.
    pub(super) fn shutdown_transfer(&mut self) {
        self.cancel_transfer();
        if self
            .transfer
            .active
            .as_ref()
            .is_some_and(|active| active.closing.is_none())
        {
            self.end_transfer(Err("Shutting down".into()));
        }
        while self.transfer.active.is_some() {
            std::thread::sleep(Duration::from_millis(5));
            self.transfer_tick();
        }
    }

    /// Runs the active transfer, if any, once per loop. True when the screen
    /// should be redrawn.
    ///
    /// Backpressure: the transfer's output is only pulled while fewer than
    /// `Session::tx_window` bytes (about one second of data at the current
    /// baud rate) wait for the port. Without that a protocol that produces
    /// data whenever it is asked (ZMODEM) would queue seconds or minutes of
    /// data on a slow line, and its timers (acknowledgement waits, retries)
    /// would run against data that has not even left this computer. Output
    /// comes in pieces of the protocol's size, so a piece may take the queue
    /// past the window once. The last output of a finished transfer is
    /// always taken.
    pub(super) fn transfer_tick(&mut self) -> bool {
        let Some(active) = self.transfer.active.as_mut() else {
            return false;
        };
        if let Some(deadline) = active.closing {
            return self.finish_closing(deadline);
        }
        if !matches!(self.session.link(), Link::Open { .. }) {
            return self.abort_transfer("Port lost");
        }
        let now = Instant::now();
        let received = self.session.take_raw_rx();
        let taken = if received.is_empty() {
            0
        } else {
            active.transfer.feed(&received, now)
        };
        let status = active.transfer.poll(now);
        let ended = !matches!(status, TransferStatus::Running);
        let output = if ended || self.session.tx_has_room() {
            active.transfer.take_output()
        } else {
            Vec::new()
        };
        let mut redraw = false;
        if !received.is_empty() || !output.is_empty() {
            let progress = active.transfer.progress();
            redraw = progress != active.progress;
            active.progress = progress;
        }
        if !output.is_empty() {
            if let Err(error) = self.session.send_reserved(output) {
                return self.abort_transfer(&format!("Cannot write to the port: {error}"));
            }
        }
        let result = match status {
            TransferStatus::Running => return redraw,
            TransferStatus::Done(text) => Ok(text),
            TransferStatus::Failed(text) => Err(text),
        };
        let redraw = self.end_transfer(result);
        // What follows the transfer's last frame belongs to the terminal.
        if taken < received.len() {
            self.session.apply_rx_remainder(&received[taken..]);
        }
        redraw
    }

    /// Ends the transfer because the app cannot go on with it.
    fn abort_transfer(&mut self, reason: &str) -> bool {
        if let Some(active) = self.transfer.active.as_mut() {
            active.transfer.cancel();
        }
        self.end_transfer(Err(reason.into()))
    }

    /// The transfer is over: the message is shown and the terminal gets the
    /// received bytes again. The line stays reserved until what is still
    /// queued for the port (a cancel sequence, a last acknowledgement) has
    /// been written, or `drain_wait` has passed.
    fn end_transfer(&mut self, result: Result<String, String>) -> bool {
        let Some(active) = self.transfer.active.as_mut() else {
            return false;
        };
        self.session.set_raw_capture(false);
        let message = match result {
            Ok(text) => Message::info(text),
            Err(_) if active.cancelled => Message::warn("Transfer cancelled"),
            Err(text) => Message::error(format!("Transfer failed: {text}")),
        };
        self.session.set_message(message);
        let in_flight = self.session.tx_in_flight();
        if in_flight > 0 && matches!(self.session.link(), Link::Open { .. }) {
            let wait = drain_wait(in_flight, self.session.params().baud_rate);
            active.closing = Some(Instant::now() + wait);
        } else {
            self.transfer.active = None;
            self.session.release_tx();
        }
        true
    }

    /// Waits for the last bytes to leave the port, then lets go of the line;
    /// at the deadline what is left is dropped.
    fn finish_closing(&mut self, deadline: Instant) -> bool {
        let open = matches!(self.session.link(), Link::Open { .. });
        let drained = !open || self.session.tx_in_flight() == 0;
        if !drained && Instant::now() < deadline {
            return false;
        }
        if !drained {
            let _ = self.session.cancel_reserved_tx();
        }
        self.transfer.active = None;
        self.session.release_tx();
        true
    }

    /// Keys while a transfer runs: Esc and prefix `x` cancel it, prefix `q`
    /// and `?` still work, everything else is kept from the device. True
    /// when the key was taken.
    pub(super) fn transfer_key(&mut self, key: KeyEvent) -> bool {
        if self.transfer.active.is_none() {
            return false;
        }
        if !self.prefix_armed && key.code == KeyCode::Esc {
            self.cancel_transfer();
            return true;
        }
        let focus = if self.prefix_armed {
            Focus::Prefix
        } else {
            Focus::Terminal
        };
        match keys::classify(&key, self.prefix, focus, false) {
            Action::ArmPrefix => self.prefix_armed = true,
            Action::Run(
                command @ (Command::Transfer | Command::Quit | Command::Help | Command::Cancel),
            ) => {
                self.prefix_armed = false;
                self.run(command);
            }
            _ => self.prefix_armed = false,
        }
        true
    }

    /// The status-line text of the running transfer.
    pub(super) fn transfer_message(&self) -> Option<(Severity, String)> {
        let active = self
            .transfer
            .active
            .as_ref()
            .filter(|active| active.closing.is_none())?;
        let text = progress_text(active.protocol, active.receive, &active.progress);
        Some((Severity::Info, text))
    }
}

/// How long the last bytes of a transfer get to leave the port: twice their
/// time on the wire (ten bits a byte) plus a quarter second, at most three
/// seconds. A port that holds the line (flow control) does not keep the
/// program waiting longer.
fn drain_wait(bytes: usize, baud: u32) -> Duration {
    let wire = bytes as f64 * 10.0 / f64::from(baud.max(1));
    Duration::from_secs_f64(wire * 2.0 + 0.25).min(Duration::from_secs(3))
}

pub(super) fn protocol_name(protocol: Protocol) -> &'static str {
    match protocol {
        Protocol::Xmodem => "XMODEM",
        Protocol::Xmodem1k => "XMODEM-1K",
        Protocol::Ymodem => "YMODEM",
        Protocol::Zmodem => "ZMODEM",
    }
}

/// `XFER Y send foo.bin 12.3/40.0 KiB`.
fn progress_text(protocol: Protocol, receive: bool, progress: &TransferProgress) -> String {
    let tag = match protocol {
        Protocol::Xmodem => "X",
        Protocol::Xmodem1k => "X-1K",
        Protocol::Ymodem => "Y",
        Protocol::Zmodem => "Z",
    };
    let way = if receive { "receive" } else { "send" };
    let mut text = format!("XFER {tag} {way}");
    if progress.file.is_empty() {
        text.push_str(" waiting");
    } else {
        text.push_str(&format!(" {} {}", progress.file, kib(progress.bytes)));
        if let Some(total) = progress.total {
            text.push_str(&format!("/{}", kib(total)));
        }
        text.push_str(" KiB");
    }
    if progress.files_done > 0 {
        text.push_str(&format!(" ({} done)", progress.files_done));
    }
    text
}

fn kib(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / 1024.0)
}

/// One path: all of `input`, or the one quoted path in it.
fn one_path(input: &str) -> Result<String, String> {
    if !input.starts_with(['"', '\'']) {
        return Ok(input.to_string());
    }
    let mut paths = split_paths(input)?;
    match paths.len() {
        1 => Ok(paths.remove(0)),
        _ => Err("Give one path".into()),
    }
}

/// Splits a line into paths at spaces; single or double quotes keep spaces
/// inside a path. A backslash is a plain character (Windows paths).
fn split_paths(input: &str) -> Result<Vec<String>, String> {
    let mut paths = Vec::new();
    let mut current = String::new();
    let mut in_path = false;
    let mut quote: Option<char> = None;
    for ch in input.chars() {
        match (quote, ch) {
            (Some(open), _) if ch == open => quote = None,
            (Some(_), _) => current.push(ch),
            (None, '"' | '\'') => {
                quote = Some(ch);
                in_path = true;
            }
            (None, ch) if ch.is_whitespace() => {
                if in_path {
                    paths.push(std::mem::take(&mut current));
                    in_path = false;
                }
            }
            (None, _) => {
                current.push(ch);
                in_path = true;
            }
        }
    }
    if quote.is_some() {
        return Err("A quote is not closed".into());
    }
    if in_path {
        paths.push(current);
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn progress(file: &str, bytes: u64, total: Option<u64>, files_done: u32) -> TransferProgress {
        TransferProgress {
            file: file.into(),
            bytes,
            total,
            files_done,
        }
    }

    #[test]
    fn the_status_text_names_protocol_direction_file_and_size() {
        let p = progress("foo.bin", 12_595, Some(40_960), 0);
        assert_eq!(
            progress_text(Protocol::Ymodem, false, &p),
            "XFER Y send foo.bin 12.3/40.0 KiB"
        );
        assert_eq!(
            progress_text(Protocol::Xmodem1k, true, &progress("a", 1024, None, 2)),
            "XFER X-1K receive a 1.0 KiB (2 done)"
        );
        assert_eq!(
            progress_text(Protocol::Zmodem, true, &TransferProgress::default()),
            "XFER Z receive waiting"
        );
    }

    #[test]
    fn paths_split_at_spaces_and_quotes_keep_spaces() {
        let split = |s| split_paths(s).unwrap();
        assert_eq!(split("a.bin b.bin"), ["a.bin", "b.bin"]);
        assert_eq!(split("  a.bin   b.bin "), ["a.bin", "b.bin"]);
        assert_eq!(
            split("\"my file.bin\" 'x y' z"),
            ["my file.bin", "x y", "z"]
        );
        assert_eq!(split(r"C:\dir\a.bin"), [r"C:\dir\a.bin"]);
        assert_eq!(split("\"a b\".bin"), ["a b.bin"]);
        assert_eq!(split("\"\""), [""]);
        assert!(split("").is_empty());
        assert!(split_paths("\"open").is_err());
    }

    #[test]
    fn one_path_takes_the_whole_line_unless_it_is_quoted() {
        assert_eq!(one_path("my file.bin").unwrap(), "my file.bin");
        assert_eq!(one_path("\"my file.bin\"").unwrap(), "my file.bin");
        assert!(one_path("\"a\" \"b\"").is_err());
    }

    #[test]
    fn the_last_bytes_get_twice_their_wire_time_but_never_more_than_three_seconds() {
        assert_eq!(drain_wait(0, 115_200), Duration::from_millis(250));
        // 960 bytes at 9600 baud take one second.
        assert_eq!(drain_wait(960, 9_600), Duration::from_millis(2250));
        assert_eq!(drain_wait(16 * 1024, 300), Duration::from_secs(3));
        assert_eq!(drain_wait(10, 0), Duration::from_secs(3));
    }

    #[test]
    fn a_transfer_reserves_the_line_until_it_ends() {
        let mut app = App::with_settings(crate::cli::Cli::default(), Default::default(), None);
        app.begin_stub_transfer();
        assert!(app.session.tx_reserved());
        app.end_stub_transfer();
        assert!(!app.transfer_active());
        assert!(!app.session.tx_reserved());
    }
}
