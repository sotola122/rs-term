//! The link state of a session and the events of its open port.

use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use futures_channel::mpsc::{Receiver, UnboundedReceiver};

use crate::error::PortError;
use crate::serial::{self, PortIo, SerialParams};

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
}

/// Events of one open port. Status events (loss, failures, pins) come first
/// and never wait behind a full data channel.
pub struct EventRx {
    data: Receiver<IoEvent>,
    status: UnboundedReceiver<IoEvent>,
}

impl EventRx {
    pub(super) fn new(channels: serial::Channels) -> Self {
        Self {
            data: channels.data,
            status: channels.status,
        }
    }

    /// The next event without waiting. `None` means nothing is queued now.
    pub fn try_recv(&mut self) -> Option<IoEvent> {
        if let Ok(event) = self.status.try_recv() {
            return Some(event);
        }
        self.data.try_recv().ok()
    }

    /// Both channels are closed and empty. A queued event is consumed.
    #[cfg(test)]
    pub(super) fn is_closed(&mut self) -> bool {
        matches!(self.status.try_recv(), Err(error) if error.is_closed())
            && matches!(self.data.try_recv(), Err(error) if error.is_closed())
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
