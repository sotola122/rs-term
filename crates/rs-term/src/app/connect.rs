//! Connecting, reconnecting and disconnecting the port, and changing its baud rate.

use std::sync::mpsc::{self, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use rs_term_core::{Link, Message, OpenError, PendingOpen, SerialParams, Severity};

use super::format::{baud_changed_text, released_text, stopped_waiting_text, waiting_text};
use super::settings::keep_startup;
use super::App;

impl App {
    pub(super) fn connect_command(&mut self) {
        if matches!(
            self.session.link(),
            Link::Open { .. } | Link::Opening { .. }
        ) {
            self.session
                .set_message(Message::error(OpenError::AlreadyOpen.to_string()));
            return;
        }
        if self.session.params().path.is_empty() {
            self.open_picker();
        } else {
            let params = self.session.params().clone();
            self.start_connect(params);
        }
    }

    pub(super) fn reconnect(&mut self) {
        if self.session.params().path.is_empty() {
            self.open_picker();
            return;
        }
        let params = self.session.params().clone();
        self.disconnect();
        self.start_connect(params);
    }

    /// Prefix `h`: hands the port to another program (a flashing tool in
    /// another pane) and reopens it once it is free again.
    pub(super) fn release_port_command(&mut self) {
        let settle = Duration::from_millis(self.settings.serial.release_settle_ms);
        let message = match self.session.release(settle) {
            Ok(()) => Message::info(released_text(&self.session.params().path)),
            Err(error) => Message::error(error.to_string()),
        };
        self.session.set_message(message);
    }

    /// Prefix `d`: closes the port for good; a session that was waiting to
    /// reopen stops waiting.
    pub(super) fn disconnect_command(&mut self) {
        let waiting = matches!(self.session.link(), Link::Waiting { .. });
        let path = self.session.params().path.clone();
        self.disconnect();
        let text = if waiting {
            stopped_waiting_text(&path)
        } else {
            "Disconnected".into()
        };
        self.session.set_message(Message::info(text));
    }

    pub(super) fn disconnect(&mut self) {
        self.session.disconnect();
        self.events = None;
    }

    /// The message the status line shows: an error, else the search status
    /// while a search is on, else the note, else what a waiting port is
    /// waiting for.
    pub(super) fn status_message(&self) -> Option<(Severity, String)> {
        let note = self.session.note();
        if note.is_none_or(|note| note.severity != Severity::Error) {
            if let Some(text) = self.search_text() {
                return Some((Severity::Info, text));
            }
        }
        match note {
            Some(note) => Some((note.severity, note.text.clone())),
            None => waiting_text(self.session.link()).map(|text| (Severity::Info, text)),
        }
    }

    pub(super) fn connect_path(&mut self, path: String) {
        let mut params = self.session.params().clone();
        params.path = path;
        if let Err(error) = self.session.set_serial_params(params.clone()) {
            self.session.set_message(Message::error(error.to_string()));
            return;
        }
        self.start_connect(params);
    }

    pub(super) fn start_connect(&mut self, params: SerialParams) {
        match self.session.begin_connect(params) {
            Ok(pending) => self.spawn_open(pending),
            Err(error) => self.session.set_message(Message::error(error.to_string())),
        }
    }

    /// Runs the blocking part of an open on its own thread; `poll_open`
    /// picks up the result. At most one open runs at a time.
    fn spawn_open(&mut self, pending: PendingOpen) {
        let (tx, rx) = mpsc::channel();
        match thread::Builder::new()
            .name("rs-term-open".into())
            .spawn(move || {
                let _ = tx.send(pending.open());
            }) {
            Ok(_) => self.opening = Some(rx),
            Err(error) => {
                self.session.disconnect();
                self.session.set_message(Message::error(format!(
                    "Cannot start the connect thread (OS: {error})"
                )));
            }
        }
    }

    /// A waiting session (port lost, or released) reopens the port when the
    /// core says it is time, on the same thread an ordinary connect uses.
    pub(super) fn poll_reopen(&mut self) {
        if self.opening.is_some() {
            return;
        }
        if let Some(pending) = self.session.due_reopen(Instant::now()) {
            self.spawn_open(pending);
        }
    }

    pub(super) fn poll_open(&mut self) {
        let ready = match self.opening.as_ref() {
            Some(rx) => rx.try_recv(),
            None => return,
        };
        match ready {
            Ok(opened) => {
                self.opening = None;
                let keep = keep_startup(self.session.note(), self.startup.as_ref());
                match self.session.finish_connect(opened) {
                    Ok(events) => {
                        self.events = Some(events);
                        if let Some(message) = keep {
                            self.session.set_message(message);
                        }
                    }
                    Err(OpenError::Cancelled) => {}
                    Err(error) => {
                        if self.session.note().is_none() {
                            self.session.set_message(Message::error(error.to_string()));
                        }
                    }
                }
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.opening = None;
                self.session
                    .set_message(Message::error("Connect thread ended unexpectedly"));
            }
        }
    }

    pub(super) fn set_baud(&mut self, baud: u32) {
        let mut params = self.session.params().clone();
        params.baud_rate = baud;
        match self.session.set_serial_params(params) {
            Ok(()) => {
                self.settings.serial.baud_rate = baud;
                self.session
                    .set_message(Message::info(baud_changed_text(baud)));
            }
            Err(error) => self.session.set_message(Message::error(error.to_string())),
        }
    }
}
