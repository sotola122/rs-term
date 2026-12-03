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

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::codec::{self, Newline, PastePiece, SessionEncoding};
use crate::error::{LogError, OpenError, PortError, SessionError};
use crate::log::{LogCommand, LogEngine, LogSession};
use crate::screen::{Screen, ScreenSnapshot};
#[cfg(test)]
use crate::serial::PortIo;
use crate::serial::{self, Command, SerialParams, WorkerHandle};

mod input;
mod link;
#[cfg(test)]
mod tests;

use input::key_bytes;
pub use input::{encode_key, line_to_viewport, viewport_to_line, Direction, Input, KeyInput};
use link::{join_bounded, Opener, CLOSE_WAIT, SHUTDOWN_WAIT};
pub use link::{EventRx, IoEvent, Link, OpenedPort, PendingOpen};

#[derive(Debug, Clone)]
pub struct SessionConfig {
    pub screen: ScreenConfig,
    pub encoding: SessionEncoding,
    pub newline: Newline,
    pub local_echo: bool,
    /// Ambiguous-width characters take two cells (already resolved).
    pub ambiguous_wide: bool,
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
        );
        Self {
            screen,
            encoding: config.encoding,
            newline: config.newline,
            local_echo: config.local_echo,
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
        }
    }

    pub fn rx_bytes(&self) -> u64 {
        self.rx_bytes
    }

    pub fn tx_bytes(&self) -> u64 {
        self.tx_bytes.load(Ordering::Relaxed)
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
        self.stop_worker();
        self.reset_stream();
        let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        self.link = Link::Opening {
            params: serial.clone(),
        };
        self.params = serial.clone();
        let previous = self.reaping.drain(..).map(|(handle, _)| handle).collect();
        self.reap_warned = false;
        Ok(PendingOpen {
            params: serial,
            generation,
            previous,
            opener,
        })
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
                        Err(error) => {
                            self.link = Link::Disconnected;
                            let error = OpenError::Port(error);
                            self.note =
                                Some(Message::error(format!("{}: {error}", opened.params.path)));
                            return Err(error);
                        }
                    };
                self.worker = Some(worker);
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
            Err(error) => {
                self.link = Link::Disconnected;
                let error = OpenError::Port(error);
                self.note = Some(Message::error(format!("{}: {error}", opened.params.path)));
                Err(error)
            }
        }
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

    /// Periodic work, about once a second: flush a quiet log and reap port
    /// threads that were asked to stop.
    pub fn tick(&mut self) {
        if self.info_expired() {
            self.clear_note();
        }
        self.log.tick();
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
        let outcome = self.screen.apply_bytes(bytes);
        self.log.record_text(&outcome.text);
        for note in outcome.notes {
            self.note = Some(Message::error(note));
        }
        for reply in outcome.replies {
            if let Err(error) = self.queue_bytes(reply) {
                self.note = Some(Message::error(error.to_string()));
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

    pub fn apply_input(&mut self, input: Input) -> Result<(), SessionError> {
        match input {
            Input::Key(KeyInput::Char(ch)) => {
                let text = ch.to_string();
                let bytes = codec::encode(self.encoding, &text)
                    .map_err(|ch| SessionError::Unmappable { ch })?;
                self.queue_encoded(&text, &bytes)
            }
            Input::Key(KeyInput::Alt(ch)) => {
                let encoded = codec::encode(self.encoding, &ch.to_string())
                    .map_err(|ch| SessionError::Unmappable { ch })?;
                let mut bytes = vec![0x1B];
                bytes.extend(encoded);
                self.queue_bytes(bytes)
            }
            Input::Key(KeyInput::Enter) => {
                // Enter jumps back to the latest output; other keys do not.
                self.screen.scroll_bottom();
                let bytes = codec::transmit_newline(self.newline.transmit).to_vec();
                self.queue_bytes(bytes)?;
                if self.local_echo {
                    self.screen.echo_newline();
                }
                Ok(())
            }
            Input::Key(key) => {
                let bytes = key_bytes(&key, self.screen.app_cursor())?;
                self.queue_bytes(bytes)
            }
            Input::Text(text) => self.send_text(&text).map(|_| ()),
            Input::Bytes(bytes) => self.queue_bytes(bytes),
            Input::Break { hold } => self.send_command(Command::Break { hold }),
            Input::Cancel => {
                let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
                self.send_command(Command::Cancel { generation })
            }
        }
    }

    pub fn note_port_lost(&mut self, error: PortError) {
        if let Link::Open { params } = &self.link {
            self.link = Link::Lost {
                params: params.clone(),
                error: error.clone(),
            };
            self.note = Some(Message::error(error.to_string()));
        }
    }

    pub fn note_command_failed(&mut self, error: PortError) {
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
        }
    }

    /// Stop the port thread and keep `Link::Lost`. `disconnect` is the
    /// transition back to `Disconnected`.
    pub fn release_port(&mut self) {
        self.stop_worker();
        self.reset_stream();
    }

    pub fn resize(&mut self, columns: usize, rows: usize) {
        self.screen.resize(columns, rows);
    }

    pub fn screen_content(&self) -> ScreenSnapshot {
        self.screen.snapshot()
    }

    pub fn set_encoding(&mut self, encoding: SessionEncoding) {
        let outcome = self.screen.set_encoding(encoding);
        self.encoding = encoding;
        self.log.record_text(&outcome.text);
        for note in outcome.notes {
            self.note = Some(Message::error(note));
        }
    }

    pub fn set_newline(&mut self, newline: Newline) {
        self.screen.set_newline(newline);
        self.newline = newline;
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
        let queued = self.queue_chunks(chunks)?;
        if self.local_echo {
            for item in echo {
                match item {
                    Echo::Text(text) => self.screen.echo_text(&text),
                    Echo::Newline => self.screen.echo_newline(),
                }
            }
        }
        Ok(queued)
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
    /// (review N4).
    fn queue_chunks(&mut self, chunks: Vec<Vec<u8>>) -> Result<usize, SessionError> {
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
        Ok(queued)
    }

    fn send_command(&mut self, command: Command) -> Result<(), SessionError> {
        let Some(worker) = self.worker.as_ref() else {
            return Err(SessionError::NotOpen);
        };
        worker
            .commands
            .try_send(command)
            .map_err(|_| SessionError::Busy)
    }

    /// Drop the command sender. The thread sees the channel disconnect and
    /// returns; nothing here waits (reviews R41, N8). `tick` joins it.
    fn stop_worker(&mut self) {
        let Some(worker) = self.worker.take() else {
            return;
        };
        let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = worker.commands.try_send(Command::Cancel { generation });
        let _ = worker.commands.try_send(Command::Shutdown);
        drop(worker.commands);
        self.reaping.push((worker.join, Instant::now()));
    }

    fn reset_stream(&mut self) {
        let outcome = self.screen.finish_stream();
        self.log.record_text(&outcome.text);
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
