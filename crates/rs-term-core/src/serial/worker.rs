use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use futures_channel::mpsc as async_mpsc;

use crate::error::{PortError, SessionError};
use crate::IoEvent;

use super::{ModemLines, PortIo, SerialParams, MAX_PENDING};

/// 256 chunks of `MAX_CHUNK` is about 1 MiB waiting for the UI.
const DATA_DEPTH: usize = 256;
const COMMAND_DEPTH: usize = 32;
const MAX_CHUNK: usize = 4096;
/// How long a full data channel waits before trying to send again.
/// Short enough that a draining UI unblocks the read without a long stall,
/// long enough that shutdown is observed while the buffer stays full.
const SEND_WAIT: Duration = Duration::from_micros(200);
/// Most bytes handed to the port in one `write`. The descriptor blocks, so a
/// write returns only when the driver has taken every byte it was given: a
/// large one would hold this thread (no reads, no commands, no cancel) for as
/// long as the line needs to drain, and forever behind XOFF or a low CTS.
pub(super) const WRITE_CHUNK: usize = 512;
/// How long one pump keeps writing chunks before it goes back to reading.
const PUMP_BUDGET: Duration = Duration::from_millis(10);
/// Commands the session may hold back while the command channel is full.
const BACKLOG_COMMANDS: usize = 256;
/// How often the input modem lines are read while the port is open.
pub(super) const MODEM_POLL: Duration = Duration::from_millis(250);

pub(crate) enum Command {
    /// One whole `Input`. The thread writes it in pieces; a paste is never
    /// split across commands, so it is sent completely or not at all.
    Write {
        generation: u64,
        bytes: Vec<u8>,
    },
    /// Like `Write`, with a pause after each byte (`char_delay`) and after
    /// each `eol` byte (`line_delay`, instead of `char_delay`). A zero
    /// `char_delay` sends a whole line per step.
    Paced {
        generation: u64,
        bytes: Vec<u8>,
        char_delay: Duration,
        line_delay: Duration,
        eol: u8,
    },
    Apply(SerialParams),
    Break {
        hold: Duration,
    },
    Cancel {
        generation: u64,
    },
    Shutdown,
}

impl Command {
    /// Bytes the command asks the port to send.
    fn payload(&self) -> usize {
        match self {
            Command::Write { bytes, .. } | Command::Paced { bytes, .. } => bytes.len(),
            _ => 0,
        }
    }

    fn carries_bytes(&self) -> bool {
        matches!(self, Command::Write { .. } | Command::Paced { .. })
    }
}

pub(crate) struct WorkerHandle {
    commands: SyncSender<Command>,
    pub join: JoinHandle<()>,
    backlog: VecDeque<Command>,
    backlog_bytes: usize,
}

impl WorkerHandle {
    /// Queue `command` for the thread, behind every command that is already
    /// waiting. A full command channel does not drop it: the command waits
    /// here (up to `MAX_PENDING` bytes) until `flush` or the next `send` can
    /// hand it over.
    pub(crate) fn send(&mut self, command: Command) -> Result<(), SessionError> {
        if matches!(command, Command::Cancel { .. }) {
            // What was held back is cancelled too; only the settings stay.
            self.backlog.retain(|held| !held.carries_bytes());
            self.backlog_bytes = 0;
        }
        self.flush()?;
        if self.backlog.is_empty() {
            return match self.commands.try_send(command) {
                Ok(()) => Ok(()),
                Err(TrySendError::Full(command)) => self.hold(command),
                Err(TrySendError::Disconnected(_)) => Err(SessionError::Port(PortError::Closed)),
            };
        }
        self.hold(command)
    }

    fn hold(&mut self, command: Command) -> Result<(), SessionError> {
        let payload = command.payload();
        if self.backlog.len() >= BACKLOG_COMMANDS || self.backlog_bytes + payload > MAX_PENDING {
            return Err(SessionError::Busy);
        }
        self.backlog_bytes += payload;
        self.backlog.push_back(command);
        Ok(())
    }

    /// Hand over what was held back, as far as the channel takes it.
    pub(crate) fn flush(&mut self) -> Result<(), SessionError> {
        while let Some(command) = self.backlog.pop_front() {
            let payload = command.payload();
            match self.commands.try_send(command) {
                Ok(()) => self.backlog_bytes -= payload,
                Err(TrySendError::Full(command)) => {
                    self.backlog.push_front(command);
                    return Ok(());
                }
                Err(TrySendError::Disconnected(_)) => {
                    self.backlog.clear();
                    self.backlog_bytes = 0;
                    return Err(SessionError::Port(PortError::Closed));
                }
            }
        }
        Ok(())
    }

    /// Bytes held back in the session because the channel was full.
    #[cfg(test)]
    pub(crate) fn backlog_bytes(&self) -> usize {
        self.backlog_bytes
    }

    /// Ask the thread to stop without waiting for it. Whatever was held back
    /// is dropped; the sender is dropped, which also ends a thread that never
    /// saw the commands (full channel). Returns the thread to reap.
    pub(crate) fn stop(self, generation: u64) -> JoinHandle<()> {
        let _ = self.commands.try_send(Command::Cancel { generation });
        let _ = self.commands.try_send(Command::Shutdown);
        self.join
    }
}

/// Status events travel on their own unbounded channel. A full data channel
/// blocks the worker inside `send_data` instead of discarding the chunk, and
/// that wait still polls the command channel (review N2, design v7 §7.5).
pub(crate) struct Channels {
    pub data: async_mpsc::Receiver<IoEvent>,
    pub status: async_mpsc::UnboundedReceiver<IoEvent>,
}

/// Start the port thread. A thread that cannot be created is an error, and
/// the port is closed again (it was moved into the thread body).
pub(crate) fn spawn(
    port: Box<dyn PortIo>,
    generation: u64,
    written: Arc<AtomicU64>,
) -> Result<(WorkerHandle, Channels), PortError> {
    spawn_with(port, generation, written, |body| {
        thread::Builder::new()
            .name("rs-term-serial".into())
            .spawn(body)
    })
}

type ThreadBody = Box<dyn FnOnce() + Send>;

pub(super) fn spawn_with(
    port: Box<dyn PortIo>,
    generation: u64,
    written: Arc<AtomicU64>,
    start: impl FnOnce(ThreadBody) -> io::Result<JoinHandle<()>>,
) -> Result<(WorkerHandle, Channels), PortError> {
    let (data_tx, data_rx) = async_mpsc::channel(DATA_DEPTH);
    let (status_tx, status_rx) = async_mpsc::unbounded();
    let (cmd_tx, cmd_rx) = mpsc::sync_channel(COMMAND_DEPTH);
    let join = start(Box::new(move || {
        let outlet = Outlet {
            written,
            data: data_tx,
            status: status_tx,
        };
        worker_loop(port, outlet, cmd_rx, generation)
    }))
    .map_err(|error| PortError::Io {
        message: format!("Cannot start the port thread (OS: {error})"),
    })?;
    Ok((
        WorkerHandle {
            commands: cmd_tx,
            join,
            backlog: VecDeque::new(),
            backlog_bytes: 0,
        },
        Channels {
            data: data_rx,
            status: status_rx,
        },
    ))
}

struct Outlet {
    /// Bytes the port has accepted, shared with the session (its TX count).
    written: Arc<AtomicU64>,
    data: async_mpsc::Sender<IoEvent>,
    status: async_mpsc::UnboundedSender<IoEvent>,
}

impl Outlet {
    fn status(&mut self, event: IoEvent) {
        let _ = self.status.unbounded_send(event);
    }

    /// Deliver `bytes` or wait until the UI takes them. Commands, including
    /// shutdown, are handled while the wait is blocked so a full buffer
    /// cannot pin the port open.
    fn send_data(
        &mut self,
        commands: &Receiver<Command>,
        ctx: &mut IoCtx<'_>,
        mut payload: Vec<u8>,
    ) -> Step {
        loop {
            match self.data.try_send(IoEvent::Data(payload)) {
                Ok(()) => return Step::Continue,
                Err(error) if error.is_full() => {
                    payload = match error.into_inner() {
                        IoEvent::Data(bytes) => bytes,
                        other => {
                            self.status(other);
                            return Step::Continue;
                        }
                    };
                    let step = match commands.try_recv() {
                        Ok(command) => handle_command(ctx, self, command),
                        Err(TryRecvError::Empty) => Step::Continue,
                        Err(TryRecvError::Disconnected) => Step::Stop,
                    };
                    if step == Step::Stop {
                        return Step::Stop;
                    }
                    pump_tx(ctx, self);
                    thread::park_timeout(SEND_WAIT);
                }
                Err(_) => return Step::Stop,
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Continue,
    Stop,
}

/// A paced send waiting for the port, or (zero delays) a plain write that
/// had to queue behind one so the order of the bytes is kept.
struct Paced {
    bytes: Vec<u8>,
    at: usize,
    char_delay: Duration,
    line_delay: Duration,
    eol: u8,
}

/// Bytes of the next paced step in `rest`: one byte with a character delay,
/// a line with only a line delay, a chunk without delays. Only the next
/// chunk is searched for the end of line, never the whole buffer.
pub(super) fn paced_step_len(
    rest: &[u8],
    char_delay: Duration,
    line_delay: Duration,
    eol: u8,
) -> usize {
    let chunk = &rest[..rest.len().min(WRITE_CHUNK)];
    if !char_delay.is_zero() {
        1
    } else if line_delay.is_zero() {
        chunk.len()
    } else {
        chunk
            .iter()
            .position(|byte| *byte == eol)
            .map_or(chunk.len(), |at| at + 1)
    }
}

impl Paced {
    fn remaining(&self) -> usize {
        self.bytes.len() - self.at
    }

    /// Bytes of the next step: see `paced_step_len`.
    fn step_len(&self) -> usize {
        paced_step_len(
            &self.bytes[self.at..],
            self.char_delay,
            self.line_delay,
            self.eol,
        )
    }

    fn delay_after(&self, last: u8) -> Duration {
        if last == self.eol {
            self.line_delay
        } else {
            self.char_delay
        }
    }

    fn has_delay(&self) -> bool {
        !(self.char_delay.is_zero() && self.line_delay.is_zero())
    }
}

/// Everything the port thread keeps for sending.
struct Tx {
    pending: Vec<u8>,
    pending_at: usize,
    paced: VecDeque<Paced>,
    break_until: Option<Instant>,
    /// Earliest time the next byte may be written: the pacing delay after
    /// the last paced line or character, which also holds back what is
    /// queued behind it.
    next_write_at: Option<Instant>,
    generation: u64,
    /// Since when the port has accepted no byte although some wait.
    stalled_since: Option<Instant>,
    /// The read timeout last asked of the port while a paced send runs.
    short_timeout: Option<Duration>,
}

impl Tx {
    fn new(generation: u64) -> Self {
        Self {
            pending: Vec::new(),
            pending_at: 0,
            paced: VecDeque::new(),
            break_until: None,
            next_write_at: None,
            generation,
            stalled_since: None,
            short_timeout: None,
        }
    }

    fn queued(&self) -> usize {
        self.pending.len() - self.pending_at
            + self.paced.iter().map(Paced::remaining).sum::<usize>()
    }

    /// Forget the bytes still waiting for the port. They were never counted
    /// in the TX total, which only grows when the port accepts bytes.
    fn drop_pending(&mut self) {
        self.pending.clear();
        self.pending_at = 0;
        self.paced.clear();
        self.next_write_at = None;
        self.stalled_since = None;
    }

    /// The pacing delay after the last written byte has passed.
    fn write_due(&self, now: Instant) -> bool {
        self.next_write_at.is_none_or(|at| at <= now)
    }

    /// Something is ready to be written now (not merely waiting for a delay).
    fn has_ready_work(&self, now: Instant) -> bool {
        (self.pending_at < self.pending.len() || !self.paced.is_empty()) && self.write_due(now)
    }

    /// The read timeout the port should have: short enough to meet the next
    /// write while one waits for a pacing delay or is a paced step, the
    /// port's own otherwise.
    fn wanted_timeout(&self, now: Instant) -> Option<Duration> {
        let queued = self.pending_at < self.pending.len() || !self.paced.is_empty();
        let delayed = self.next_write_at.filter(|at| queued && *at > now);
        if let Some(at) = delayed {
            return Some(
                at.saturating_duration_since(now)
                    .max(Duration::from_millis(1)),
            );
        }
        if self.pending_at < self.pending.len() {
            return None;
        }
        self.paced
            .front()
            .filter(|front| front.has_delay())
            .map(|_| Duration::from_millis(1))
    }

    fn start_queue(&mut self) {
        if self.pending_at >= self.pending.len() {
            self.pending.clear();
            self.pending_at = 0;
        }
    }
}

struct IoCtx<'a> {
    port: &'a mut Box<dyn PortIo>,
    tx: &'a mut Tx,
}

fn read_lost(error: &io::Error) -> PortError {
    PortError::Io {
        message: format!("Port connection lost (OS: {error})"),
    }
}

fn refuse_backlog(out: &mut Outlet, bytes: usize) {
    out.status(IoEvent::CommandFailed(PortError::Io {
        message: format!(
            "Send backlog would exceed the {} MiB limit; {} bytes not sent",
            MAX_PENDING / (1024 * 1024),
            bytes
        ),
    }));
}

fn handle_command(ctx: &mut IoCtx<'_>, out: &mut Outlet, command: Command) -> Step {
    match command {
        Command::Shutdown => Step::Stop,
        Command::Cancel { generation: next } => {
            ctx.tx.generation = next;
            ctx.tx.drop_pending();
            Step::Continue
        }
        Command::Write {
            generation: write_generation,
            bytes,
        } => {
            if bytes.is_empty() || write_generation != ctx.tx.generation {
                return Step::Continue;
            }
            ctx.tx.start_queue();
            if ctx.tx.queued() + bytes.len() > MAX_PENDING {
                refuse_backlog(out, bytes.len());
                return Step::Continue;
            }
            if ctx.tx.paced.is_empty() {
                ctx.tx.pending.extend(bytes);
            } else {
                // A paced send is still running: keep the order.
                ctx.tx.paced.push_back(Paced {
                    bytes,
                    at: 0,
                    char_delay: Duration::ZERO,
                    line_delay: Duration::ZERO,
                    eol: b'\n',
                });
            }
            Step::Continue
        }
        Command::Paced {
            generation: write_generation,
            bytes,
            char_delay,
            line_delay,
            eol,
        } => {
            if bytes.is_empty() || write_generation != ctx.tx.generation {
                return Step::Continue;
            }
            ctx.tx.start_queue();
            if ctx.tx.queued() + bytes.len() > MAX_PENDING {
                refuse_backlog(out, bytes.len());
                return Step::Continue;
            }
            ctx.tx.paced.push_back(Paced {
                bytes,
                at: 0,
                char_delay,
                line_delay,
                eol,
            });
            Step::Continue
        }
        Command::Apply(params) => {
            if let Err(error) = ctx.port.apply(&params) {
                out.status(IoEvent::ApplyFailed(error));
            }
            Step::Continue
        }
        Command::Break { hold } => {
            if let Err(error) = ctx.port.set_break(true) {
                out.status(IoEvent::CommandFailed(error));
            } else {
                ctx.tx.break_until = Some(Instant::now() + hold);
            }
            Step::Continue
        }
    }
}

/// Account for one `write`. `Some(count)` is the bytes the port took (zero
/// while it holds the line: CTS low, XOFF). `None`: the write failed, or the
/// port took nothing for `write_timeout`; everything waiting was dropped and
/// reported.
fn settle_write(ctx: &mut IoCtx<'_>, out: &mut Outlet, result: io::Result<usize>) -> Option<usize> {
    match result {
        Ok(count) if count > 0 => {
            out.written.fetch_add(count as u64, Ordering::Relaxed);
            ctx.tx.stalled_since = None;
            Some(count)
        }
        // CTS or XOFF holds the line. Keep the rest and retry, for a while.
        Ok(_) => stalled(ctx, out),
        Err(error)
            if error.kind() == io::ErrorKind::TimedOut
                || error.kind() == io::ErrorKind::Interrupted =>
        {
            stalled(ctx, out)
        }
        Err(error) => {
            out.status(IoEvent::CommandFailed(PortError::Io {
                message: format!(
                    "Write failed; dropped the remaining {} bytes (OS: {error})",
                    ctx.tx.queued()
                ),
            }));
            ctx.tx.drop_pending();
            None
        }
    }
}

fn stalled(ctx: &mut IoCtx<'_>, out: &mut Outlet) -> Option<usize> {
    let limit = ctx.port.write_timeout();
    let since = *ctx.tx.stalled_since.get_or_insert_with(Instant::now);
    if since.elapsed() < limit {
        return Some(0);
    }
    out.status(IoEvent::CommandFailed(PortError::Io {
        message: format!(
            "Write timed out after {:.1} s; dropped the remaining {} bytes (the port is not taking data)",
            limit.as_secs_f32(),
            ctx.tx.queued()
        ),
    }));
    ctx.tx.drop_pending();
    None
}

fn pump_tx(ctx: &mut IoCtx<'_>, out: &mut Outlet) {
    if ctx
        .tx
        .break_until
        .is_some_and(|until| Instant::now() >= until)
    {
        if let Err(error) = ctx.port.set_break(false) {
            out.status(IoEvent::CommandFailed(error));
        }
        ctx.tx.break_until = None;
    }

    if ctx.tx.pending_at < ctx.tx.pending.len() {
        if ctx.tx.write_due(Instant::now()) {
            pump_pending(ctx, out);
        }
    } else {
        pump_paced(ctx, out);
    }
}

fn pump_pending(ctx: &mut IoCtx<'_>, out: &mut Outlet) {
    let started = Instant::now();
    while ctx.tx.pending_at < ctx.tx.pending.len() {
        let end = (ctx.tx.pending_at + WRITE_CHUNK).min(ctx.tx.pending.len());
        let offered = end - ctx.tx.pending_at;
        let result = ctx.port.write(&ctx.tx.pending[ctx.tx.pending_at..end]);
        match settle_write(ctx, out, result) {
            Some(count) if count > 0 => {
                ctx.tx.pending_at += count;
                if ctx.tx.pending_at >= ctx.tx.pending.len() {
                    ctx.tx.pending.clear();
                    ctx.tx.pending_at = 0;
                }
                if count < offered {
                    return;
                }
            }
            _ => return,
        }
        if started.elapsed() >= PUMP_BUDGET {
            return;
        }
    }
}

fn pump_paced(ctx: &mut IoCtx<'_>, out: &mut Outlet) {
    let started = Instant::now();
    loop {
        let now = Instant::now();
        let Some(front) = ctx.tx.paced.front() else {
            return;
        };
        if !ctx.tx.write_due(now) {
            return;
        }
        let end = front.at + front.step_len();
        let result = ctx.port.write(&front.bytes[front.at..end]);
        let offered = end - front.at;
        let Some(count) = settle_write(ctx, out, result).filter(|count| *count > 0) else {
            return;
        };
        let Some(front) = ctx.tx.paced.front_mut() else {
            return;
        };
        front.at += count;
        let delay = front.delay_after(front.bytes[front.at - 1]);
        if front.at >= front.bytes.len() {
            ctx.tx.paced.pop_front();
        }
        // The delay belongs to the line, not to the command: whatever is
        // written next, paced or not, waits for it.
        ctx.tx.next_write_at = (!delay.is_zero()).then(|| Instant::now() + delay);
        if count < offered || !delay.is_zero() || started.elapsed() >= PUMP_BUDGET {
            return;
        }
    }
}

/// Watches the input modem lines from the port thread, between reads.
pub(super) struct ModemPoll {
    /// Earliest time of the next look. The first one is due at once.
    next_at: Instant,
    last: Option<ModemLines>,
    /// The port cannot report its lines (or failed to): stop asking.
    off: bool,
}

impl ModemPoll {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            next_at: now,
            last: None,
            off: false,
        }
    }

    /// Read the lines when due. `Some` is a state that differs from the
    /// last one reported. The read itself is a few ioctls and never waits.
    pub(super) fn poll(&mut self, now: Instant, port: &mut dyn PortIo) -> Option<ModemLines> {
        if self.off || now < self.next_at {
            return None;
        }
        self.next_at = now + MODEM_POLL;
        match port.modem_lines() {
            Ok(lines) if self.last != Some(lines) => {
                self.last = Some(lines);
                Some(lines)
            }
            Ok(_) => None,
            Err(_) => {
                self.off = true;
                None
            }
        }
    }
}

fn worker_loop(
    mut port: Box<dyn PortIo>,
    mut out: Outlet,
    commands: Receiver<Command>,
    generation: u64,
) {
    let mut buffer = [0u8; MAX_CHUNK];
    let mut tx = Tx::new(generation);
    let mut modem = ModemPoll::new(Instant::now());
    loop {
        let mut read_was_idle = false;
        let wanted = tx.wanted_timeout(Instant::now());
        if wanted != tx.short_timeout {
            port.set_read_timeout(wanted);
            tx.short_timeout = wanted;
        }
        let read = port.read(&mut buffer);
        let mut ctx = IoCtx {
            port: &mut port,
            tx: &mut tx,
        };
        match read {
            // `serialport` on Windows turns a zero-length ReadFile into
            // TimedOut, so Ok(0) never means idle there. On Unix it is EOF:
            // the device hung up (review R17).
            Ok(0) => {
                out.status(IoEvent::PortLost(PortError::Io {
                    message: "Port connection lost (EOF)".into(),
                }));
                break;
            }
            Ok(count) => {
                let bytes = buffer[..count.min(MAX_CHUNK)].to_vec();
                if out.send_data(&commands, &mut ctx, bytes) == Step::Stop {
                    return;
                }
            }
            Err(error)
                if error.kind() == io::ErrorKind::TimedOut
                    || error.kind() == io::ErrorKind::Interrupted =>
            {
                read_was_idle = true;
            }
            Err(error) => {
                out.status(IoEvent::PortLost(read_lost(&error)));
                // Release the handle now (review N3). Only Shutdown is
                // awaited below.
                break;
            }
        }

        let mut saw_command = false;
        for _ in 0..8 {
            match commands.try_recv() {
                Ok(command) => {
                    saw_command = true;
                    let mut ctx = IoCtx {
                        port: &mut port,
                        tx: &mut tx,
                    };
                    if handle_command(&mut ctx, &mut out, command) == Step::Stop {
                        return;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }

        let mut ctx = IoCtx {
            port: &mut port,
            tx: &mut tx,
        };
        pump_tx(&mut ctx, &mut out);
        if let Some(lines) = modem.poll(Instant::now(), port.as_mut()) {
            out.status(IoEvent::ModemLines(lines));
        }

        if read_was_idle && !saw_command && !tx.has_ready_work(Instant::now()) {
            // A real port already blocked inside `read` for `read_timeout`.
            // This yield only matters for a mock that returns TimedOut
            // without blocking, so the test thread cannot spin a core.
            thread::park_timeout(Duration::from_millis(2));
        }
    }

    // Lost: the port is closed here, before waiting, so the device can be
    // opened again while the UI still holds the old session.
    drop(port);
    loop {
        match commands.recv() {
            Ok(Command::Shutdown) | Err(_) => return,
            Ok(_) => {}
        }
    }
}
