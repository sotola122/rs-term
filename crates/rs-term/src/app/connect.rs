//! Connecting, reconnecting and disconnecting the port, and changing its baud rate.

use std::sync::mpsc::{self, TryRecvError};
use std::thread;

use rs_term_core::{Link, Message, OpenError, SerialParams};

use super::format::baud_changed_text;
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

    /// Prefix `h`: hands the port to another program and reopens it once it
    /// is free again.
    pub(super) fn release_port_command(&mut self) {
        self.session
            .set_message(Message::warn("Not available yet: release port"));
    }

    pub(super) fn disconnect(&mut self) {
        self.session.disconnect();
        self.events = None;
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
        let pending = match self.session.begin_connect(params) {
            Ok(pending) => pending,
            Err(error) => {
                self.session.set_message(Message::error(error.to_string()));
                return;
            }
        };
        let (tx, rx) = mpsc::channel();
        match thread::Builder::new()
            .name("rs-term-open".into())
            .spawn(move || {
                let _ = tx.send(pending.open());
            }) {
            Ok(_) => self.opening = Some(rx),
            Err(error) => self.session.set_message(Message::error(format!(
                "Cannot start the connect thread (OS: {error})"
            ))),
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
