//! File transfers over the serial line: XMODEM (checksum, CRC, 1K),
//! YMODEM (batch) and ZMODEM.
//!
//! Every protocol is a state machine without I/O on the line: the frontend
//! turns on `Session::set_raw_capture`, feeds the received bytes in, writes
//! `take_output` to the port, and calls `poll` for timers. Files are read
//! and written by the protocol itself.

use std::path::PathBuf;
use std::time::Instant;

pub(crate) mod block;
#[cfg(test)]
mod lean_vectors;
#[cfg(test)]
mod proptests;
mod receiver;
mod sender;
#[cfg(test)]
mod tests;
mod xmodem;
mod ymodem;
pub(crate) mod zmodem;

#[cfg(feature = "fuzzing")]
pub(crate) use zmodem::fuzz_decode as zmodem_fuzz_decode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    /// 128-byte blocks; the receiver picks checksum or CRC.
    Xmodem,
    /// 1024-byte blocks with CRC.
    Xmodem1k,
    Ymodem,
    Zmodem,
}

/// What to transfer. XMODEM sends exactly one file and receives into one
/// named file; YMODEM and ZMODEM carry names, so they receive into a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferJob {
    Send {
        files: Vec<PathBuf>,
    },
    /// `target` is a file for XMODEM and a directory for YMODEM / ZMODEM.
    Receive {
        target: PathBuf,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransferProgress {
    /// The file being transferred, as the protocol names it.
    pub file: String,
    /// Bytes of that file done.
    pub bytes: u64,
    /// Its size, when known.
    pub total: Option<u64>,
    /// Files finished so far.
    pub files_done: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferStatus {
    Running,
    /// Finished; the text sums it up for the status line.
    Done(String),
    /// Ended with an error or a cancel from either side.
    Failed(String),
}

/// Starts a transfer. The protocol's first bytes (the receiver's start
/// character) are ready in `take_output`. Fails when the job cannot start:
/// a file to send is missing, the file to receive exists, the directory is
/// not there, or the protocol cannot carry the job (XMODEM sends one file).
pub fn start(
    protocol: Protocol,
    job: TransferJob,
    now: Instant,
) -> Result<Box<dyn Transfer>, String> {
    match (protocol, job) {
        (Protocol::Xmodem | Protocol::Xmodem1k, TransferJob::Send { files }) => {
            xmodem::sender(protocol == Protocol::Xmodem1k, files, now)
        }
        (Protocol::Xmodem | Protocol::Xmodem1k, TransferJob::Receive { target }) => {
            xmodem::receiver(target, now)
        }
        (Protocol::Ymodem, TransferJob::Send { files }) => ymodem::sender(files, now),
        (Protocol::Ymodem, TransferJob::Receive { target }) => ymodem::receiver(target, now),
        (Protocol::Zmodem, TransferJob::Send { files }) => zmodem::sender(files, now),
        (Protocol::Zmodem, TransferJob::Receive { target }) => zmodem::receiver(target, now),
    }
}

/// One running transfer.
pub trait Transfer: Send {
    /// Bytes received from the port. Returns how many of them the transfer
    /// took: once it has ended (its last frame or acknowledgement is in),
    /// the rest belongs to the terminal again and the caller shows it.
    fn feed(&mut self, bytes: &[u8], now: Instant) -> usize;
    /// Run timers (timeouts, retries) and report where the transfer is.
    fn poll(&mut self, now: Instant) -> TransferStatus;
    /// Bytes to write to the port since the last call.
    fn take_output(&mut self) -> Vec<u8>;
    fn progress(&self) -> TransferProgress;
    /// Stop: queue the protocol's cancel sequence; the next `poll` reports
    /// `Failed`.
    fn cancel(&mut self);
}
