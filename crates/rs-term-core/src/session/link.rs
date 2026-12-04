//! The link state of a session and the events of its open port.

use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use futures_channel::mpsc::{Receiver, UnboundedReceiver};

use crate::error::PortError;
use crate::serial::{self, ModemLines, PortIo, Readiness, SerialParams};
/// Probe of a device: present and not held by another process, or neither
/// known.
pub(super) type Probe = Box<dyn Fn(&str) -> Readiness + Send>;

/// How often a waiting session looks at the device. Scanning `/proc` is not
/// free, so this is slower than the UI's polling.
pub(super) const PROBE_EVERY: Duration = Duration::from_millis(500);

/// How often a device that cannot be probed (`Readiness::Unsure`) is tried
/// anyway. A listing that lags behind a freshly plugged adapter, or fails,
/// must not keep the port closed for good.
pub(super) const BLIND_EVERY: Duration = Duration::from_secs(5);

/// Whether and how a session reopens its port after it is lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconnectPolicy {
    pub enabled: bool,
    /// Time between two attempts. The first attempt comes this long after
    /// the loss.
    pub interval: Duration,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            interval: Duration::from_secs(2),
        }
    }
}

/// Why a session waits to reopen its port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitReason {
    /// The port was lost, or the last attempt to reopen it failed with this
    /// error.
    Lost(PortError),
    /// The port was released on purpose (`Session::release`) so another
    /// program can use it.
    Released,
}

/// What a waiting session still needs before it opens the port again.
pub(super) struct Wait {
    /// The port must have been free this long without a break.
    pub settle: Duration,
    /// Not before this time, whatever the device does.
    pub next_try: Instant,
    /// The next time the device is looked at.
    pub next_probe: Instant,
    /// Since when the device has been present and not held by another process.
    pub free_since: Option<Instant>,
    /// When the attempt that is running began (`Link::Opening`); a failure
    /// returns to waiting and the next one is due an interval after this.
    pub attempt: Option<Instant>,
    /// Not before this time is the port opened on a probe that cannot tell
    /// whether the device is there (`Readiness::Unsure`).
    pub next_blind: Instant,
    /// The wait began with `Session::release`, not with a loss: turning
    /// auto-reconnect off ends a wait that came from a loss only.
    pub released: bool,
}

/// Reconnect and hand-over state of a session.
pub(super) struct Recovery {
    pub policy: ReconnectPolicy,
    /// Set while the link is `Waiting`, or `Opening` for a retry.
    pub wait: Option<Wait>,
    pub probe: Probe,
}

impl Default for Recovery {
    fn default() -> Self {
        Self {
            policy: ReconnectPolicy::default(),
            wait: None,
            probe: Box::new(serial::port_ready),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    Disconnected,
    Opening {
        params: SerialParams,
    },
    Open {
        params: SerialParams,
    },
    Lost {
        params: SerialParams,
        error: PortError,
    },
    /// The port is closed and the session reopens it by itself: after a loss
    /// with auto-reconnect on, or after `Session::release`.
    /// `Session::due_reopen` says when to try.
    Waiting {
        params: SerialParams,
        reason: WaitReason,
    },
}

/// Events of one open port. Status events (loss, failures, pins) come first
/// and never wait behind a full data channel.
pub struct EventRx {
    data: Receiver<IoEvent>,
    status: UnboundedReceiver<IoEvent>,
    /// An event `is_closed` took while it looked; `try_recv` returns it first.
    held: Option<IoEvent>,
}

impl EventRx {
    pub(super) fn new(channels: serial::Channels) -> Self {
        Self {
            data: channels.data,
            status: channels.status,
            held: None,
        }
    }

    /// The next event without waiting. `None` means nothing is queued now.
    pub fn try_recv(&mut self) -> Option<IoEvent> {
        if let Some(event) = self.held.take() {
            return Some(event);
        }
        if let Ok(event) = self.status.try_recv() {
            return Some(event);
        }
        self.data.try_recv().ok()
    }

    /// Both channels are closed and empty: the port thread is gone. A thread
    /// that ended on its own (a panic) leaves no `PortLost` behind, so this
    /// is how it is noticed. An event found while looking is kept for the
    /// next `try_recv`, never lost.
    pub fn is_closed(&mut self) -> bool {
        if self.held.is_some() {
            return false;
        }
        match self.status.try_recv() {
            Ok(event) => {
                self.held = Some(event);
                return false;
            }
            Err(error) if !error.is_closed() => return false,
            Err(_) => {}
        }
        match self.data.try_recv() {
            Ok(event) => {
                self.held = Some(event);
                false
            }
            Err(error) => error.is_closed(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IoEvent {
    Data(Vec<u8>),
    PortLost(PortError),
    CommandFailed(PortError),
    /// The port refused a parameter change. The session reverts its
    /// parameters to the values that were in effect before.
    ApplyFailed(PortError),
    /// The input modem lines changed (and once after the port opened).
    ModemLines(ModemLines),
}

/// A port open that has been started on the UI thread. `open` blocks and
/// may run on any thread.
pub struct PendingOpen {
    pub(super) params: SerialParams,
    pub(super) generation: u64,
    pub(super) previous: Vec<JoinHandle<()>>,
    pub(super) opener: Opener,
}

pub(super) type Opener =
    Box<dyn FnOnce(&SerialParams) -> Result<Box<dyn PortIo>, PortError> + Send>;

/// The result of `PendingOpen::open`, to be handed to `finish_connect`.
pub struct OpenedPort {
    pub(super) params: SerialParams,
    pub(super) generation: u64,
    pub(super) result: Result<Box<dyn PortIo>, PortError>,
}

impl PendingOpen {
    pub fn params(&self) -> &SerialParams {
        &self.params
    }

    /// Blocking. Waits up to two seconds for a previous thread of the previous
    /// connection to release the port, then opens.
    pub fn open(self) -> OpenedPort {
        join_bounded(self.previous, SHUTDOWN_WAIT);
        let result = (self.opener)(&self.params);
        OpenedPort {
            params: self.params,
            generation: self.generation,
            result,
        }
    }
}

pub(super) const SHUTDOWN_WAIT: Duration = Duration::from_secs(2);
/// How long `close` waits for port threads. The worker wakes at least every
/// read timeout, so a healthy one ends in a few tens of milliseconds.
pub(super) const CLOSE_WAIT: Duration = Duration::from_secs(1);

/// Join the threads that finish within `wait` in total. A thread still
/// running after that is given up (detached), never waited for. Returns how
/// many were given up.
pub(super) fn join_bounded(handles: Vec<JoinHandle<()>>, wait: Duration) -> usize {
    let deadline = Instant::now() + wait;
    let mut given_up = 0;
    for handle in handles {
        while !handle.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        if handle.is_finished() {
            let _ = handle.join();
        } else {
            given_up += 1;
        }
    }
    given_up
}
