use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use futures_channel::mpsc as async_mpsc;

use crate::error::PortError;
use crate::IoEvent;

use super::{PortIo, SerialParams, MAX_PENDING};

/// 256 chunks of `MAX_CHUNK` is about 1 MiB waiting for the UI.
const DATA_DEPTH: usize = 256;
const COMMAND_DEPTH: usize = 32;
const MAX_CHUNK: usize = 4096;
/// How long a full data channel waits before trying to send again.
/// Short enough that a draining UI unblocks the read without a long stall,
/// long enough that shutdown is observed while the buffer stays full.
const SEND_WAIT: Duration = Duration::from_micros(200);

pub(crate) enum Command {
    /// One whole `Input`. The thread writes it in pieces; a paste is never
    /// split across commands, so it is sent completely or not at all.
    Write {
        generation: u64,
        bytes: Vec<u8>,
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

pub(crate) struct WorkerHandle {
    pub commands: SyncSender<Command>,
    pub join: JoinHandle<()>,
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

struct IoCtx<'a> {
    port: &'a mut Box<dyn PortIo>,
    pending: &'a mut Vec<u8>,
    pending_at: &'a mut usize,
    break_until: &'a mut Option<Instant>,
    generation: &'a mut u64,
}

fn read_lost(error: &io::Error) -> PortError {
    PortError::Io {
        message: format!("Port connection lost (OS: {error})"),
    }
}

fn handle_command(ctx: &mut IoCtx<'_>, out: &mut Outlet, command: Command) -> Step {
    match command {
        Command::Shutdown => Step::Stop,
        Command::Cancel { generation: next } => {
            *ctx.generation = next;
            drop_pending(ctx);
            Step::Continue
        }
        Command::Write {
            generation: write_generation,
            bytes,
        } => {
            if bytes.is_empty() {
                return Step::Continue;
            }
            if write_generation != *ctx.generation {
                return Step::Continue;
            }
            if *ctx.pending_at >= ctx.pending.len() {
                ctx.pending.clear();
                *ctx.pending_at = 0;
            }
            if ctx.pending.len() - *ctx.pending_at + bytes.len() > MAX_PENDING {
                out.status(IoEvent::CommandFailed(PortError::Io {
                    message: format!(
                        "Send backlog would exceed the {} MiB limit; {} bytes not sent",
                        MAX_PENDING / (1024 * 1024),
                        bytes.len()
                    ),
                }));
                return Step::Continue;
            }
            ctx.pending.extend(bytes);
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
                *ctx.break_until = Some(Instant::now() + hold);
            }
            Step::Continue
        }
    }
}

/// Forget the bytes still waiting for the port. They were never counted in
/// the TX total, which only grows when the port accepts bytes.
fn drop_pending(ctx: &mut IoCtx<'_>) {
    ctx.pending.clear();
    *ctx.pending_at = 0;
}

fn pump_tx(ctx: &mut IoCtx<'_>, out: &mut Outlet) {
    if ctx.break_until.is_some_and(|until| Instant::now() >= until) {
        if let Err(error) = ctx.port.set_break(false) {
            out.status(IoEvent::CommandFailed(error));
        }
        *ctx.break_until = None;
    }

    if *ctx.pending_at < ctx.pending.len() {
        match ctx.port.write(&ctx.pending[*ctx.pending_at..]) {
            Ok(0) => {}
            Ok(count) => {
                out.written.fetch_add(count as u64, Ordering::Relaxed);
                *ctx.pending_at += count;
                if *ctx.pending_at >= ctx.pending.len() {
                    ctx.pending.clear();
                    *ctx.pending_at = 0;
                }
            }
            // CTS or XOFF holds the line. Keep the rest and retry.
            Err(error)
                if error.kind() == io::ErrorKind::TimedOut
                    || error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                out.status(IoEvent::CommandFailed(PortError::Io {
                    message: format!(
                        "Write failed; dropped the remaining {} bytes (OS: {error})",
                        ctx.pending.len() - *ctx.pending_at
                    ),
                }));
                drop_pending(ctx);
            }
        }
    }
}

fn worker_loop(
    mut port: Box<dyn PortIo>,
    mut out: Outlet,
    commands: Receiver<Command>,
    mut generation: u64,
) {
    let mut buffer = [0u8; MAX_CHUNK];
    let mut pending: Vec<u8> = Vec::new();
    let mut pending_at = 0usize;
    let mut break_until: Option<Instant> = None;
    loop {
        let mut read_was_idle = false;
        let read = port.read(&mut buffer);
        let mut ctx = IoCtx {
            port: &mut port,
            pending: &mut pending,
            pending_at: &mut pending_at,
            break_until: &mut break_until,
            generation: &mut generation,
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
                        pending: &mut pending,
                        pending_at: &mut pending_at,
                        break_until: &mut break_until,
                        generation: &mut generation,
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
            pending: &mut pending,
            pending_at: &mut pending_at,
            break_until: &mut break_until,
            generation: &mut generation,
        };
        pump_tx(&mut ctx, &mut out);

        if read_was_idle && !saw_command && pending_at >= pending.len() {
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
