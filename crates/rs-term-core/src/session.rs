//! One serial session and the terminal it feeds.
//!
//! `apply_rx` order is fixed: binary log, decode, receive newline, one
//! processor whose handler also feeds the text log, then raw `PtyWrite`
//! replies. The keyboard and paste enter only through `apply_input`.
//!
//! Opening a port is split in three so the blocking `open` can run off the
//! UI thread: `begin_connect` (UI thread), `PendingOpen::open` (any thread),
//! `finish_connect` (UI thread). Closing never waits on the UI thread: the
//! command sender is dropped and the thread is reaped by `tick`. Only
//! `close` (and `Drop`) wait, and only for `CLOSE_WAIT`, so the port is
//! really released before the process exits.
//!
//! A port can also be closed and reopened by the session itself. With
//! `set_reconnect` a lost port makes the link `Waiting`; `release` hands the
//! port over to another program the same way. The core never opens in the
//! background: the frontend polls `due_reopen`, runs the returned
//! `PendingOpen` on its open thread and hands the result to `finish_connect`,
//! exactly like a manual connect. A failed attempt stays `Waiting`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::codec::{self, Newline, PastePiece, SessionEncoding};
use crate::config::BackspaceKey;
use crate::error::{LogError, OpenError, PortError, SessionError};
use crate::log::{LogCommand, LogEngine, LogSession};
use crate::screen::{
    DeviceEvents, Screen, ScreenSnapshot, SearchStatus, TermModes, TextAtom, Viewport,
};
#[cfg(test)]
use crate::serial::PortIo;
use crate::serial::{self, Command, ModemLines, Readiness, SerialParams, WorkerHandle};
use crate::theme::{default_palette, TerminalPalette};

pub(crate) mod input;
#[cfg(test)]
mod lean_vectors;
mod link;
#[cfg(test)]
mod proptests;
#[cfg(test)]
mod tests;

pub use input::{
    encode_key, encode_mouse, focus_report, line_to_viewport, viewport_to_line, Direction, Input,
    KeyInput, KeypadKey, Modifiers, MouseButton, MouseKind, MouseReport,
};
use link::{
    join_bounded, Opener, Recovery, Wait, BLIND_EVERY, CLOSE_WAIT, PROBE_EVERY, SHUTDOWN_WAIT,
};
pub use link::{EventRx, IoEvent, Link, OpenedPort, PendingOpen, ReconnectPolicy, WaitReason};

#[derive(Debug, Clone)]
pub struct SessionConfig {
    pub screen: ScreenConfig,
    pub encoding: SessionEncoding,
    pub newline: Newline,
    pub local_echo: bool,
    /// Ambiguous-width characters take two cells (already resolved).
    pub ambiguous_wide: bool,
    /// The byte the Backspace key sends.
    pub backspace: BackspaceKey,
    /// The theme colors a color query (OSC 4, 10, 11, 12 with `?`) answers
    /// when the remote has not changed them.
    pub palette: TerminalPalette,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            screen: ScreenConfig {
                columns: 80,
                rows: 24,
                scrollback: 10_000,
            },
            encoding: SessionEncoding::Utf8,
            newline: Newline::default(),
            local_echo: false,
            ambiguous_wide: false,
            backspace: BackspaceKey::Bs,
            palette: default_palette(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenConfig {
    pub columns: usize,
    pub rows: usize,
    pub scrollback: usize,
}

/// How a status-line message is drawn (design §5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// Plain text.
    Info,
    /// Yellow.
    Warn,
    /// Red. Stays until the next message or until its cause is resolved.
    Error,
}

/// One message for the status line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub severity: Severity,
    pub text: String,
}

impl Message {
    pub fn error(text: impl Into<String>) -> Self {
        Self {
            severity: Severity::Error,
            text: text.into(),
        }
    }

    pub fn warn(text: impl Into<String>) -> Self {
        Self {
            severity: Severity::Warn,
            text: text.into(),
        }
    }

    pub fn info(text: impl Into<String>) -> Self {
        Self {
            severity: Severity::Info,
            text: text.into(),
        }
    }
}

/// How long an info note stays on the status line.
pub const INFO_NOTE_TTL: Duration = Duration::from_secs(3);

pub struct Session {
    screen: Screen,
    encoding: SessionEncoding,
    newline: Newline,
    local_echo: bool,
    backspace: BackspaceKey,
    link: Link,
    params: SerialParams,
    worker: Option<WorkerHandle>,
    reaping: Vec<(JoinHandle<()>, Instant)>,
    reap_warned: bool,
    applied: Option<SerialParams>,
    generation: Arc<AtomicU64>,
    log: LogEngine,
    note: Option<Message>,
    /// When the current info note was set; warnings and errors do not expire.
    info_since: Option<Instant>,
    info_ttl: Duration,
    rx_bytes: u64,
    /// Bytes the port threads of every connection have written. Shared with
    /// the workers, so a disconnect or a cancel needs no bookkeeping.
    tx_bytes: Arc<AtomicU64>,
    recovery: Recovery,
    /// Title, bell and clipboard events since `take_device_events`.
    device: DeviceEvents,
    /// Decoded received text for `take_rx_text`, while the tap is on.
    rx_tap: Option<String>,
    /// Raw received bytes for `take_raw_rx`, while a transfer owns the line.
    raw_capture: Option<Vec<u8>>,
    /// The input modem lines last reported by the open port.
    modem: Option<ModemLines>,
    /// A file transfer owns the transmit side (`reserve_tx`).
    tx_lease: bool,
    /// Total bytes handed to the port thread; with `tx_bytes` it gives the
    /// bytes still in flight.
    tx_queued: u64,
}

impl Session {
    pub fn new(config: SessionConfig) -> Self {
        let screen = Screen::new(
            config.screen.columns,
            config.screen.rows,
            config.screen.scrollback,
            config.encoding,
            config.newline,
            config.ambiguous_wide,
            config.palette,
        );
        Self {
            screen,
            encoding: config.encoding,
            newline: config.newline,
            local_echo: config.local_echo,
            backspace: config.backspace,
            link: Link::Disconnected,
            params: SerialParams::default(),
            worker: None,
            reaping: Vec::new(),
            reap_warned: false,
            applied: None,
            generation: Arc::new(AtomicU64::new(1)),
            log: LogEngine::default(),
            note: None,
            info_since: None,
            info_ttl: INFO_NOTE_TTL,
            rx_bytes: 0,
            tx_bytes: Arc::new(AtomicU64::new(0)),
            recovery: Recovery::default(),
            device: DeviceEvents::default(),
            rx_tap: None,
            raw_capture: None,
            modem: None,
            tx_lease: false,
            tx_queued: 0,
        }
    }

    /// Collect the decoded received text for `take_rx_text` (macros and the
    /// control endpoint read it). Off drops what was collected.
    pub fn set_rx_tap(&mut self, on: bool) {
        self.rx_tap = on.then(String::new);
    }

    /// Text received since the last call while the tap is on.
    pub fn take_rx_text(&mut self) -> String {
        self.rx_tap.as_mut().map(std::mem::take).unwrap_or_default()
    }

    /// While on, received bytes bypass the screen and the text log and are
    /// kept for `take_raw_rx` (a file transfer owns the line). The binary log
    /// and the RX counter still see them. Off drops what was kept.
    pub fn set_raw_capture(&mut self, on: bool) {
        self.raw_capture = on.then(Vec::new);
    }

    /// Bytes received since the last call while raw capture is on.
    pub fn take_raw_rx(&mut self) -> Vec<u8> {
        self.raw_capture
            .as_mut()
            .map(std::mem::take)
            .unwrap_or_default()
    }

    pub fn rx_bytes(&self) -> u64 {
        self.rx_bytes
    }

    pub fn tx_bytes(&self) -> u64 {
        self.tx_bytes.load(Ordering::Relaxed)
    }

    /// Give a file transfer the transmit side of the port. While reserved,
    /// keys, pastes, paced sends, `Input::Bytes`, break and cancel are
    /// refused with `LineBusy`, mouse and focus reports and terminal replies
    /// are dropped, and only `send_reserved` writes. Refused with `LineBusy`
    /// when it is reserved already or when earlier writes (a paced send, a
    /// backlog) have not gone out yet: `Input::Cancel` first to drop them.
    pub fn reserve_tx(&mut self) -> Result<(), SessionError> {
        if self.tx_lease || self.tx_in_flight() > 0 {
            return Err(SessionError::LineBusy);
        }
        self.tx_lease = true;
        Ok(())
    }

    /// Give the transmit side back to the keyboard. Whatever the owner still
    /// has queued goes out; `cancel_reserved_tx` drops it first.
    pub fn release_tx(&mut self) {
        self.tx_lease = false;
    }

    pub fn tx_reserved(&self) -> bool {
        self.tx_lease
    }

    /// Write `bytes` as the owner of the line (like `Input::Bytes`, but
    /// allowed while reserved).
    pub fn send_reserved(&mut self, bytes: Vec<u8>) -> Result<(), SessionError> {
        let mut chunks = Vec::new();
        push_chunks(&mut chunks, bytes);
        self.write_chunks(chunks).map(|_| ())
    }

    /// Drop every byte the port has not written yet, so that what
    /// `send_reserved` queues next is the next thing on the wire (an abort
    /// sequence must not wait behind a stale data block).
    pub fn cancel_reserved_tx(&mut self) -> Result<(), SessionError> {
        self.cancel_writes()
    }

    /// Bytes handed to the port thread that it has not written yet.
    pub fn tx_in_flight(&self) -> usize {
        self.tx_queued.saturating_sub(self.tx_bytes()) as usize
    }

    /// The most the owner of the line should keep in flight: about one
    /// second of the current baud rate (ten bits a byte), at least 1 KiB and
    /// at most 16 KiB.
    pub fn tx_window(&self) -> usize {
        (self.params.baud_rate / 10).clamp(1024, 16 * 1024) as usize
    }

    /// The line has room for more of the owner's output: fewer than
    /// `tx_window` bytes are in flight.
    pub fn tx_has_room(&self) -> bool {
        self.tx_in_flight() < self.tx_window()
    }

    /// Move to `Opening` and return the blocking part.
    pub fn begin_connect(&mut self, serial: SerialParams) -> Result<PendingOpen, OpenError> {
        self.begin_connect_with(serial, Box::new(serial::open_port))
    }

    pub(crate) fn begin_connect_with(
        &mut self,
        serial: SerialParams,
        opener: Opener,
    ) -> Result<PendingOpen, OpenError> {
        if matches!(self.link, Link::Opening { .. } | Link::Open { .. }) {
            return Err(OpenError::AlreadyOpen);
        }
        self.recovery.wait = None;
        Ok(self.start_open(serial, opener))
    }

    /// The part of a connect that a retry shares: stop the old thread, move
    /// to `Opening` and hand out the blocking half.
    fn start_open(&mut self, serial: SerialParams, opener: Opener) -> PendingOpen {
        self.stop_worker();
        self.reset_stream();
        let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        self.link = Link::Opening {
            params: serial.clone(),
        };
        self.params = serial.clone();
        let previous = self.reaping.drain(..).map(|(handle, _)| handle).collect();
        self.reap_warned = false;
        PendingOpen {
            params: serial,
            generation,
            previous,
            opener,
        }
    }

    /// Finish an open on the UI thread. An open that was overtaken by a
    /// disconnect or a newer connect is closed and reported as cancelled.
    pub fn finish_connect(&mut self, opened: OpenedPort) -> Result<EventRx, OpenError> {
        let current = self.generation.load(Ordering::Relaxed);
        if opened.generation != current || !matches!(self.link, Link::Opening { .. }) {
            return Err(OpenError::Cancelled);
        }
        match opened.result {
            Ok(port) => {
                let (worker, channels) =
                    match serial::spawn(port, current, Arc::clone(&self.tx_bytes)) {
                        Ok(started) => started,
                        Err(error) => return Err(self.open_failed(&opened.params.path, error)),
                    };
                self.worker = Some(worker);
                self.recovery.wait = None;
                // A line setting changed while the port was opening (the
                // baud dialog) waits in `self.params`; the port was opened
                // with the older values, so apply the wanted ones now.
                let mut effective = opened.params.clone();
                let wanted = &self.params;
                if wanted.path == effective.path && !same_line(wanted, &effective) {
                    effective.baud_rate = wanted.baud_rate;
                    effective.data_bits = wanted.data_bits;
                    effective.parity = wanted.parity;
                    effective.stop_bits = wanted.stop_bits;
                    effective.flow = wanted.flow;
                    let _ = self.send_command(Command::Apply(effective.clone()));
                }
                self.params = effective.clone();
                self.applied = Some(opened.params);
                self.link = Link::Open { params: effective };
                self.note = None;
                Ok(EventRx::new(channels))
            }
            Err(error) => Err(self.open_failed(&opened.params.path, error)),
        }
    }

    /// An open failed. A retry of a waiting session goes back to waiting
    /// with the new error as its reason and starts the settle time again;
    /// but a retry after a loss ends `Lost` when auto-reconnect was turned
    /// off meanwhile (a retry after `release` keeps waiting). A first open
    /// waits the same way when auto-reconnect is on (the port may be busy or
    /// not plugged in yet), else it ends `Disconnected`.
    fn open_failed(&mut self, path: &str, error: PortError) -> OpenError {
        match self.recovery.wait.as_mut() {
            Some(wait) if !wait.released && !self.recovery.policy.enabled => {
                self.recovery.wait = None;
                self.link = Link::Lost {
                    params: self.params.clone(),
                    error: error.clone(),
                };
            }
            Some(wait) => {
                let started = wait.attempt.take().unwrap_or_else(Instant::now);
                wait.free_since = None;
                wait.next_try = started + self.recovery.policy.interval;
                self.link = Link::Waiting {
                    params: self.params.clone(),
                    reason: WaitReason::Lost(error.clone()),
                };
            }
            None if self.recovery.policy.enabled => {
                let params = self.params.clone();
                let first = Instant::now() + self.recovery.policy.interval;
                self.start_waiting(
                    params,
                    WaitReason::Lost(error.clone()),
                    Duration::ZERO,
                    first,
                );
            }
            None => self.link = Link::Disconnected,
        }
        self.note = Some(Message::error(format!("{path}: {error}")));
        OpenError::Port(error)
    }

    #[cfg(test)]
    pub(crate) fn connect_with(
        &mut self,
        serial: SerialParams,
        open: impl FnOnce(&SerialParams) -> Result<Box<dyn PortIo>, PortError> + Send + 'static,
    ) -> Result<EventRx, OpenError> {
        let pending = self.begin_connect_with(serial, Box::new(open))?;
        let opened = pending.open();
        self.finish_connect(opened)
    }

    /// Close the port. The receive stream is finished: an incomplete
    /// Shift_JIS lead becomes U+FFFD, a held CR is completed, and the parser
    /// forgets any half sequence, so nothing leaks into the next connection.
    pub fn disconnect(&mut self) {
        if matches!(self.link, Link::Opening { .. }) {
            self.generation.fetch_add(1, Ordering::Relaxed);
        }
        self.recovery.wait = None;
        self.stop_worker();
        self.reset_stream();
        self.link = Link::Disconnected;
    }

    /// Disconnect and wait (up to `CLOSE_WAIT`) until the port thread has
    /// dropped the port. Use it when the process is about to exit: without
    /// the wait the OS closes the descriptor first, and on Linux a port that
    /// was never closed by `serialport` keeps `TIOCEXCL` set. A thread that
    /// does not finish in time is given up.
    pub fn close(&mut self) {
        self.disconnect();
        self.join_reaping(CLOSE_WAIT);
    }

    fn join_reaping(&mut self, wait: Duration) -> usize {
        let handles = self.reaping.drain(..).map(|(handle, _)| handle).collect();
        join_bounded(handles, wait)
    }

    pub fn link(&self) -> &Link {
        &self.link
    }

    pub fn params(&self) -> &SerialParams {
        &self.params
    }

    pub fn encoding(&self) -> SessionEncoding {
        self.encoding
    }

    pub fn newline(&self) -> Newline {
        self.newline
    }

    pub fn local_echo(&self) -> bool {
        self.local_echo
    }

    /// The current note. An info note older than its lifetime is gone.
    pub fn note(&self) -> Option<&Message> {
        self.note.as_ref().filter(|_| !self.info_expired())
    }

    pub fn clear_note(&mut self) {
        self.note = None;
        self.info_since = None;
    }

    /// Replace the status-line message with a typed one. An info note
    /// disappears after about 3 seconds; warnings and errors stay.
    pub fn set_message(&mut self, message: Message) {
        self.info_since = (message.severity == Severity::Info).then(Instant::now);
        self.note = Some(message);
    }

    fn info_expired(&self) -> bool {
        match (&self.note, self.info_since) {
            (Some(note), Some(since)) => {
                note.severity == Severity::Info && since.elapsed() >= self.info_ttl
            }
            _ => false,
        }
    }

    /// Periodic work, about once a second: flush a quiet log, hand held-back
    /// commands to a port thread whose queue has room again, and reap port
    /// threads that were asked to stop.
    pub fn tick(&mut self) {
        if self.info_expired() {
            self.clear_note();
        }
        self.log.tick();
        if let Some(worker) = self.worker.as_mut() {
            let _ = worker.flush();
        }
        let now = Instant::now();
        let mut still = Vec::new();
        for (handle, since) in self.reaping.drain(..) {
            if handle.is_finished() {
                let _ = handle.join();
            } else {
                if now.duration_since(since) >= SHUTDOWN_WAIT && !self.reap_warned {
                    self.reap_warned = true;
                    self.note = Some(Message::error(
                        "Serial thread did not stop within 2 seconds (the port may be unresponsive)",
                    ));
                }
                still.push((handle, since));
            }
        }
        self.reaping = still;
    }

    pub fn apply_rx(&mut self, bytes: &[u8]) {
        self.rx_bytes = self.rx_bytes.saturating_add(bytes.len() as u64);
        self.log.record_binary(bytes);
        if let Some(raw) = self.raw_capture.as_mut() {
            raw.extend_from_slice(bytes);
            return;
        }
        self.show_rx(bytes);
    }

    /// Received bytes that a transfer took from the line but did not use
    /// (what follows its last frame): the terminal gets them now, as if they
    /// had arrived after the transfer. They were counted and binary-logged
    /// when they arrived, so neither happens again. Call it after
    /// `set_raw_capture(false)`.
    pub fn apply_rx_remainder(&mut self, bytes: &[u8]) {
        self.show_rx(bytes);
    }

    fn show_rx(&mut self, bytes: &[u8]) {
        let mut outcome = self.screen.apply_bytes(bytes);
        self.device.absorb(&mut outcome);
        self.log.record_text(&outcome.text);
        if let Some(tap) = self.rx_tap.as_mut() {
            tap.extend(outcome.text.iter().filter_map(|atom| match atom {
                TextAtom::Char(ch) => Some(*ch),
                TextAtom::Cr => Some('\r'),
                TextAtom::Lf => Some('\n'),
                TextAtom::Tab => Some('\t'),
                TextAtom::Bs => None,
            }));
        }
        self.route_outcome(outcome.notes, outcome.replies, false);
    }

    /// Show the notes of a screen operation and send its replies. With
    /// `quiet_closed` a reply that finds no open port is dropped without a
    /// message: nobody is there to answer.
    fn route_outcome(&mut self, notes: Vec<String>, replies: Vec<Vec<u8>>, quiet_closed: bool) {
        for note in notes {
            self.note = Some(Message::error(note));
        }
        for reply in replies {
            match self.queue_bytes(reply) {
                Ok(()) => {}
                Err(SessionError::NotOpen) if quiet_closed => {}
                // A transfer owns the line: a device query that reaches the
                // terminal now goes unanswered.
                Err(SessionError::LineBusy) => {}
                Err(error) => self.note = Some(Message::error(error.to_string())),
            }
        }
    }

    /// Send pasted text like `Input::Text` and report how many bytes were
    /// queued for the port: the text in the session encoding, with the
    /// transmit newline and the bracketed-paste markers when the screen
    /// asked for them.
    pub fn paste(&mut self, text: &str) -> Result<usize, SessionError> {
        self.send_text(text)
    }

    /// While a transfer owns the line (`reserve_tx`) every sending input is
    /// refused with `LineBusy`; mouse and focus reports, which nobody asked
    /// for by hand, are dropped silently.
    pub fn apply_input(&mut self, input: Input) -> Result<(), SessionError> {
        match input {
            Input::Mouse(_) | Input::Focus(_) if self.tx_lease => Ok(()),
            Input::Key(key) => self.send_key(key),
            Input::Mouse(report) => self.send_mouse(report),
            Input::Focus(gained) => self.send_focus(gained),
            Input::Text(text) => self.send_text(&text).map(|_| ()),
            Input::Bytes(bytes) => self.queue_bytes(bytes),
            Input::Break { hold } => {
                self.ensure_tx_free()?;
                self.send_command(Command::Break { hold })
            }
            Input::Cancel => {
                self.ensure_tx_free()?;
                self.cancel_writes()
            }
        }
    }

    /// The port is gone. With auto-reconnect on the link waits to reopen
    /// (`Waiting`), otherwise it stays `Lost`.
    pub fn note_port_lost(&mut self, error: PortError) {
        let Link::Open { params } = &self.link else {
            return;
        };
        let params = params.clone();
        self.note = Some(Message::error(error.to_string()));
        if self.recovery.policy.enabled {
            let first = Instant::now() + self.recovery.policy.interval;
            self.start_waiting(params, WaitReason::Lost(error), Duration::ZERO, first);
        } else {
            self.link = Link::Lost { params, error };
        }
    }

    pub fn note_command_failed(&mut self, error: PortError) {
        // The port thread dropped what it had waiting (a failed or timed-out
        // write), so nothing is in flight any more.
        self.tx_queued = self.tx_bytes();
        self.note = Some(Message::error(error.to_string()));
    }

    /// The port refused new parameters. Show the reason and go back to the
    /// parameters the port still has (review N25).
    pub fn note_apply_failed(&mut self, error: PortError) {
        if let Some(applied) = self.applied.clone() {
            let path = self.params.path.clone();
            self.params = SerialParams { path, ..applied };
            if let Link::Open { .. } = self.link {
                self.link = Link::Open {
                    params: self.params.clone(),
                };
            }
        }
        self.note = Some(Message::error(format!("Settings reverted: {error}")));
    }

    /// Route one event from `EventRx`.
    pub fn apply_event(&mut self, event: IoEvent) {
        match event {
            IoEvent::Data(bytes) => self.apply_rx(&bytes),
            IoEvent::PortLost(error) => {
                self.note_port_lost(error);
                self.release_port();
            }
            IoEvent::CommandFailed(error) => self.note_command_failed(error),
            IoEvent::ApplyFailed(error) => self.note_apply_failed(error),
            IoEvent::ModemLines(lines) => self.modem = Some(lines),
        }
    }

    /// The input modem lines of the open port (CTS, DSR, CD, RI). `None`
    /// while disconnected or when the port has no modem lines to read.
    pub fn modem_lines(&self) -> Option<ModemLines> {
        self.modem
    }

    /// Stop the port thread and keep the link as `note_port_lost` left it
    /// (`Lost` or `Waiting`). `disconnect` is the transition back to
    /// `Disconnected`.
    pub fn release_port(&mut self) {
        self.stop_worker();
        self.reset_stream();
    }

    /// Turn auto-reconnect on or off. Turning it off makes a session that
    /// waits after a loss `Lost` again, and stops a retry in flight from
    /// waiting again when it fails (`open_failed`); turning it on makes a
    /// `Lost` one wait. A session waiting because of `release` is not
    /// affected, nor is a failed retry of one.
    pub fn set_reconnect(&mut self, policy: ReconnectPolicy) {
        self.recovery.policy = policy;
        let after_loss = self
            .recovery
            .wait
            .as_ref()
            .is_some_and(|wait| !wait.released);
        match self.link.clone() {
            Link::Waiting {
                params,
                reason: WaitReason::Lost(error),
            } if !policy.enabled && after_loss => {
                self.recovery.wait = None;
                self.link = Link::Lost { params, error };
            }
            Link::Lost { params, error } if policy.enabled => {
                let first = Instant::now() + policy.interval;
                self.start_waiting(params, WaitReason::Lost(error), Duration::ZERO, first);
            }
            _ => {}
        }
    }

    pub fn reconnect_policy(&self) -> ReconnectPolicy {
        self.recovery.policy
    }

    /// Hand the port over to another program: close it and wait. The port
    /// is reopened once the device exists and no other process has had it
    /// open for `settle` without a break (`due_reopen`); with an unchanged
    /// free port that is `settle` after this call. Works from any state but
    /// `Disconnected`; `disconnect` cancels the wait.
    pub fn release(&mut self, settle: Duration) -> Result<(), SessionError> {
        let params = match &self.link {
            Link::Open { params }
            | Link::Opening { params }
            | Link::Lost { params, .. }
            | Link::Waiting { params, .. } => params.clone(),
            Link::Disconnected => return Err(SessionError::NotOpen),
        };
        if matches!(self.link, Link::Opening { .. }) {
            // The open that is running finds itself overtaken.
            self.generation.fetch_add(1, Ordering::Relaxed);
        }
        self.stop_worker();
        self.reset_stream();
        self.start_waiting(params, WaitReason::Released, settle, Instant::now());
        self.set_message(Message::info("Port released; reopens once it is free"));
        Ok(())
    }

    fn start_waiting(
        &mut self,
        params: SerialParams,
        reason: WaitReason,
        settle: Duration,
        next_try: Instant,
    ) {
        let released = matches!(reason, WaitReason::Released);
        self.link = Link::Waiting { params, reason };
        self.recovery.wait = Some(Wait {
            settle,
            next_try,
            next_probe: Instant::now(),
            free_since: None,
            attempt: None,
            next_blind: Instant::now(),
            released,
        });
    }

    /// Poll while the link is `Waiting`: `Some` when it is time to reopen the
    /// port. Run `PendingOpen::open` off the UI thread and give the result to
    /// `finish_connect`. The attempt is due when the retry interval has
    /// passed, the device exists, no other process holds it, and (after
    /// `release`) it has been free for the settle time. A port that cannot
    /// be inspected counts as free; opening it then fails if it is held. A
    /// device that cannot be told to be there (the OS listing failed or does
    /// not name it yet) is tried every `BLIND_EVERY`: the open decides.
    pub fn due_reopen(&mut self, now: Instant) -> Option<PendingOpen> {
        self.due_reopen_with(now, Box::new(serial::open_port))
    }

    pub(crate) fn due_reopen_with(&mut self, now: Instant, opener: Opener) -> Option<PendingOpen> {
        let Link::Waiting { params, .. } = &self.link else {
            return None;
        };
        let wait = self.recovery.wait.as_mut()?;
        if wait.attempt.is_some() || now < wait.next_probe {
            return None;
        }
        wait.next_probe = now + PROBE_EVERY;
        match (self.recovery.probe)(&params.path) {
            Readiness::NotReady => {
                wait.free_since = None;
                return None;
            }
            Readiness::Unsure if now < wait.next_blind => return None,
            Readiness::Unsure => wait.next_blind = now + BLIND_EVERY,
            Readiness::Ready => {}
        }
        let free_since = *wait.free_since.get_or_insert(now);
        if now < wait.next_try || now.saturating_duration_since(free_since) < wait.settle {
            return None;
        }
        wait.attempt = Some(now);
        let params = params.clone();
        Some(self.start_open(params, opener))
    }

    /// Apply the events `rx` has queued, up to `budget` bytes of data, and
    /// report whether anything happened. A port thread that is gone without
    /// having reported `PortLost` (it panicked) is treated as lost, so
    /// auto-reconnect applies. `rx` must belong to the current connection.
    pub fn poll_events(&mut self, rx: &mut EventRx, budget: usize) -> bool {
        let mut taken = 0usize;
        let mut any = false;
        while taken < budget {
            let Some(event) = rx.try_recv() else {
                if matches!(self.link, Link::Open { .. }) && rx.is_closed() {
                    let error = PortError::Io {
                        message: "Port thread ended unexpectedly".into(),
                    };
                    self.apply_event(IoEvent::PortLost(error));
                    any = true;
                }
                break;
            };
            if let IoEvent::Data(bytes) = &event {
                taken += bytes.len();
            }
            any = true;
            self.apply_event(event);
        }
        any
    }

    /// Send `bytes` slowly: `char_delay` after every byte and `line_delay`
    /// after every line end (instead of `char_delay`; the last byte of the
    /// transmit newline, so CR for CR and LF for LF and CRLF). Returns the
    /// bytes queued. The bytes are sent as they are (no encoding, no echo)
    /// and stay in order with everything typed meanwhile. `Input::Cancel`, a
    /// disconnect or a lost port ends it; what was not sent is dropped. Both
    /// delays zero is a plain write.
    pub fn send_paced(
        &mut self,
        bytes: Vec<u8>,
        char_delay: Duration,
        line_delay: Duration,
    ) -> Result<usize, SessionError> {
        self.ensure_tx_free()?;
        if !matches!(self.link, Link::Open { .. }) {
            return Err(SessionError::NotOpen);
        }
        let queued = bytes.len();
        if queued > serial::MAX_PENDING {
            return Err(SessionError::TooLarge {
                bytes: queued,
                limit: serial::MAX_PENDING,
            });
        }
        if queued == 0 {
            return Ok(0);
        }
        if char_delay.is_zero() && line_delay.is_zero() {
            return self.queue_bytes(bytes).map(|()| queued);
        }
        let eol = codec::transmit_newline(self.newline.transmit)
            .last()
            .copied()
            .unwrap_or(b'\n');
        let generation = self.generation.load(Ordering::Relaxed);
        self.send_command(Command::Paced {
            generation,
            bytes,
            char_delay,
            line_delay,
            eol,
        })?;
        self.note_queued(queued);
        Ok(queued)
    }

    pub fn resize(&mut self, columns: usize, rows: usize) {
        self.screen.resize(columns, rows);
    }

    pub fn screen_content(&self) -> ScreenSnapshot {
        self.screen.snapshot()
    }

    /// Fill `out` with the viewport, reusing what it holds (no allocation at
    /// a steady screen size). What a frame should call.
    pub fn snapshot_into(&self, out: &mut ScreenSnapshot) {
        self.screen.snapshot_into(out);
    }

    /// Size and scroll position of the viewport; cheaper than a snapshot.
    pub fn viewport(&self) -> Viewport {
        self.screen.viewport()
    }

    /// Search the scrollback and the screen (`re:` starts a regular
    /// expression, anything else is literal text; case is ignored) and move
    /// to the newest match. The error is for the status line.
    pub fn search_start(&mut self, query: &str) -> Result<SearchStatus, String> {
        self.screen.search_start(query)
    }

    /// Move to the next older (`older`) or newer match.
    pub fn search_step(&mut self, older: bool) -> Option<SearchStatus> {
        self.screen.search_step(older)
    }

    /// Drop the search and its highlights.
    pub fn search_clear(&mut self) {
        self.screen.search_clear();
    }

    pub fn search_status(&self) -> Option<SearchStatus> {
        self.screen.search_status()
    }

    /// Output arrived since the matches were found.
    pub fn search_stale(&self) -> bool {
        self.screen.search_stale()
    }

    /// Search again over the grid as it is now.
    pub fn search_refresh(&mut self) {
        self.screen.search_refresh();
    }

    /// The terminal modes that decide what keys, mouse and focus send.
    pub fn modes(&self) -> TermModes {
        self.screen.modes()
    }

    /// The title, bell and clipboard events since the last call. The
    /// frontend decides what to do with a clipboard store.
    pub fn take_device_events(&mut self) -> DeviceEvents {
        std::mem::take(&mut self.device)
    }

    pub fn set_encoding(&mut self, encoding: SessionEncoding) {
        let mut outcome = self.screen.set_encoding(encoding);
        self.device.absorb(&mut outcome);
        self.encoding = encoding;
        self.log.record_text(&outcome.text);
        self.route_outcome(outcome.notes, outcome.replies, true);
    }

    pub fn set_newline(&mut self, newline: Newline) {
        self.screen.set_newline(newline);
        self.newline = newline;
    }

    /// Switch the theme: color queries answer with `palette` from now on.
    pub fn set_palette(&mut self, palette: TerminalPalette) {
        self.screen.set_palette(palette);
    }

    pub fn set_local_echo(&mut self, on: bool) {
        self.local_echo = on;
    }

    pub fn set_serial_params(&mut self, params: SerialParams) -> Result<(), SessionError> {
        if matches!(self.link, Link::Open { .. } | Link::Opening { .. })
            && params.path != self.params.path
        {
            return Err(SessionError::Port(PortError::Unsupported(
                "Disconnect before changing the path",
            )));
        }
        if matches!(self.link, Link::Open { .. }) {
            self.send_command(Command::Apply(params.clone()))?;
            self.applied = Some(self.params.clone());
            self.params = params.clone();
            self.link = Link::Open { params };
            Ok(())
        } else if matches!(self.link, Link::Opening { .. }) {
            // Applied by `finish_connect` once the port is open.
            self.params = params.clone();
            self.link = Link::Opening { params };
            Ok(())
        } else if let Link::Waiting { reason, .. } = &self.link {
            // The retry opens with the new settings.
            let reason = reason.clone();
            self.params = params.clone();
            self.link = Link::Waiting { params, reason };
            Ok(())
        } else {
            self.params = params;
            Ok(())
        }
    }

    pub fn log(&mut self, command: LogCommand) -> Result<(), LogError> {
        self.log.command(command)
    }

    pub fn log_state(&self) -> &LogSession {
        self.log.state()
    }

    pub fn scroll_lines(&mut self, delta: i32) {
        self.screen.scroll_lines(delta);
    }

    pub fn scroll_page(&mut self, up: bool) {
        self.screen.scroll_page(up);
    }

    pub fn scroll_top(&mut self) {
        self.screen.scroll_top();
    }

    pub fn scroll_bottom(&mut self) {
        self.screen.scroll_bottom();
    }

    pub fn select_clear(&mut self) {
        self.screen.select_clear();
    }

    pub fn select_start(&mut self, line: i32, column: usize) {
        self.screen.select_start(line, column);
    }

    pub fn select_update(&mut self, line: i32, column: usize) {
        self.screen.select_update(line, column);
    }

    pub fn selected_text(&self) -> Option<String> {
        self.screen.selected_text()
    }

    fn send_text(&mut self, text: &str) -> Result<usize, SessionError> {
        let (chunks, echo) = self.encode_text(text)?;
        let queued = self.queue_chunks(chunks)?;
        self.echo_sent(echo);
        Ok(queued)
    }

    /// `paste` at the pace of `send_paced`: the same bytes, the same local
    /// echo, but `char_delay` after every byte and `line_delay` after every
    /// line end. Both delays zero is `paste`. Returns the bytes queued.
    pub fn paste_paced(
        &mut self,
        text: &str,
        char_delay: Duration,
        line_delay: Duration,
    ) -> Result<usize, SessionError> {
        let (chunks, echo) = self.encode_text(text)?;
        let queued = self.send_paced(chunks.concat(), char_delay, line_delay)?;
        self.echo_sent(echo);
        Ok(queued)
    }

    /// Send `text` in the session encoding exactly as written, for macros:
    /// no newline translation and no bracketed-paste markers, so a CR stays a
    /// CR. `newline` adds the transmit newline. Paced like `send_paced`
    /// (both delays zero is a plain write), with local echo. Returns the
    /// bytes queued.
    pub fn send_literal(
        &mut self,
        text: &str,
        newline: bool,
        char_delay: Duration,
        line_delay: Duration,
    ) -> Result<usize, SessionError> {
        let mut bytes =
            codec::encode(self.encoding, text).map_err(|ch| SessionError::Unmappable { ch })?;
        if newline {
            bytes.extend_from_slice(codec::transmit_newline(self.newline.transmit));
        }
        let queued = self.send_paced(bytes, char_delay, line_delay)?;
        if self.local_echo {
            self.screen.echo_text(text);
            if newline {
                self.screen.echo_newline();
            }
        }
        Ok(queued)
    }

    /// The bytes `text` becomes on the wire (session encoding, transmit
    /// newline, bracketed-paste markers when the screen asked for them) and
    /// what local echo shows for it.
    fn encode_text(&self, text: &str) -> Result<(Vec<Vec<u8>>, Vec<Echo>), SessionError> {
        let mut chunks: Vec<Vec<u8>> = Vec::new();
        let mut echo: Vec<Echo> = Vec::new();
        if self.screen.bracketed_paste() {
            chunks.push(b"\x1b[200~".to_vec());
        }
        for piece in codec::split_paste(text) {
            match piece {
                PastePiece::Text(part) => {
                    let bytes = codec::encode(self.encoding, &part)
                        .map_err(|ch| SessionError::Unmappable { ch })?;
                    echo.push(Echo::Text(part));
                    push_chunks(&mut chunks, bytes);
                }
                PastePiece::Newline => {
                    echo.push(Echo::Newline);
                    push_chunks(
                        &mut chunks,
                        codec::transmit_newline(self.newline.transmit).to_vec(),
                    );
                }
            }
        }
        if self.screen.bracketed_paste() {
            chunks.push(b"\x1b[201~".to_vec());
        }
        Ok((chunks, echo))
    }

    fn echo_sent(&mut self, echo: Vec<Echo>) {
        if !self.local_echo {
            return;
        }
        for item in echo {
            match item {
                Echo::Text(text) => self.screen.echo_text(&text),
                Echo::Newline => self.screen.echo_newline(),
            }
        }
    }

    fn queue_encoded(&mut self, text: &str, bytes: &[u8]) -> Result<(), SessionError> {
        self.queue_bytes(bytes.to_vec())?;
        if self.local_echo {
            self.screen.echo_text(text);
        }
        Ok(())
    }

    fn queue_bytes(&mut self, bytes: Vec<u8>) -> Result<(), SessionError> {
        let mut chunks = Vec::new();
        push_chunks(&mut chunks, bytes);
        self.queue_chunks(chunks).map(|_| ())
    }

    /// One `Input` is one command, so it is queued whole or not at all
    /// (review N4). Refused while a transfer owns the line.
    fn queue_chunks(&mut self, chunks: Vec<Vec<u8>>) -> Result<usize, SessionError> {
        self.ensure_tx_free()?;
        self.write_chunks(chunks)
    }

    /// `queue_chunks` without the reservation check: what the owner of the
    /// line (`send_reserved`) and everyone else once the line is free go
    /// through.
    fn write_chunks(&mut self, chunks: Vec<Vec<u8>>) -> Result<usize, SessionError> {
        if !matches!(self.link, Link::Open { .. }) {
            return Err(SessionError::NotOpen);
        }
        let bytes: Vec<u8> = chunks.concat();
        if bytes.len() > serial::MAX_PENDING {
            return Err(SessionError::TooLarge {
                bytes: bytes.len(),
                limit: serial::MAX_PENDING,
            });
        }
        let generation = self.generation.load(Ordering::Relaxed);
        let queued = bytes.len();
        self.send_command(Command::Write { generation, bytes })?;
        self.note_queued(queued);
        Ok(queued)
    }

    fn ensure_tx_free(&self) -> Result<(), SessionError> {
        if self.tx_lease {
            Err(SessionError::LineBusy)
        } else {
            Ok(())
        }
    }

    /// Count `bytes` as handed to the port thread. A total that the port
    /// has already passed (a drop the thread did not report) starts over
    /// from what it has written.
    fn note_queued(&mut self, bytes: usize) {
        self.tx_queued = self.tx_queued.max(self.tx_bytes()) + bytes as u64;
    }

    /// Drop everything the port thread has not written yet.
    fn cancel_writes(&mut self) -> Result<(), SessionError> {
        let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        self.tx_queued = self.tx_bytes();
        self.send_command(Command::Cancel { generation })
    }

    fn send_command(&mut self, command: Command) -> Result<(), SessionError> {
        let Some(worker) = self.worker.as_mut() else {
            return Err(SessionError::NotOpen);
        };
        worker.send(command)
    }

    /// Ask the port thread to stop. Nothing here waits (reviews R41, N8):
    /// the thread sees `Shutdown`, or the command channel disconnect, and
    /// returns; `tick` joins it. Commands held back for it are dropped.
    fn stop_worker(&mut self) {
        self.modem = None;
        self.tx_queued = self.tx_bytes();
        let Some(worker) = self.worker.take() else {
            return;
        };
        let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        self.reaping.push((worker.stop(generation), Instant::now()));
    }

    fn reset_stream(&mut self) {
        let outcome = self.screen.finish_stream();
        self.log.record_text(&outcome.text);
        self.route_outcome(outcome.notes, outcome.replies, true);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop_worker();
        self.join_reaping(CLOSE_WAIT);
        let _ = self.log.command(LogCommand::Stop);
    }
}

enum Echo {
    Text(String),
    Newline,
}

/// The settings `Command::Apply` changes on an open port.
fn same_line(a: &SerialParams, b: &SerialParams) -> bool {
    a.baud_rate == b.baud_rate
        && a.data_bits == b.data_bits
        && a.parity == b.parity
        && a.stop_bits == b.stop_bits
        && a.flow == b.flow
}

fn push_chunks(chunks: &mut Vec<Vec<u8>>, bytes: Vec<u8>) {
    if bytes.is_empty() {
        return;
    }
    for piece in bytes.chunks(4096) {
        chunks.push(piece.to_vec());
    }
}
