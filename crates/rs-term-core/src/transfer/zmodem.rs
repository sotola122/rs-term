//! ZMODEM transfers.
//!
//! `send` and `recv` are the two state machines; `frame` holds the wire
//! format. Positions are 32-bit on the wire, so files over 4 GiB are refused
//! (sent: never started; received: a file announced larger, or data past
//! 4 GiB, fails the transfer and deletes the partial file).
//! The sender produces file data in bursts from `take_output`, so a caller
//! that writes to the port between calls paces the transfer. Output queued
//! before a transfer ends (a cancel sequence, the closing `OO`) stays available from
//! `take_output` after `poll` reports the end.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::Transfer;

mod frame;
mod recv;
mod send;
#[cfg(test)]
mod tests;

/// How long a side waits for the peer before it repeats itself.
const TIMEOUT: Duration = Duration::from_secs(10);
/// Repeats without any answer before the transfer fails.
const MAX_RETRIES: u32 = 6;

/// Starts sending `files`; the first frame goes out with the first `take_output`.
pub(super) fn sender(files: Vec<PathBuf>, now: Instant) -> Result<Box<dyn Transfer>, String> {
    Ok(Box::new(send::Sender::new(files, now)?))
}

/// Starts receiving into `dir`, which must exist.
pub(super) fn receiver(dir: PathBuf, now: Instant) -> Result<Box<dyn Transfer>, String> {
    Ok(Box::new(recv::Receiver::new(dir, now)?))
}

/// Eight CAN to stop the peer's parser, eight BS to wipe them from its screen.
fn abort_sequence() -> Vec<u8> {
    let mut seq = vec![frame::CAN; 8];
    seq.extend_from_slice(&[frame::BS; 8]);
    seq
}

fn files_text(count: u32) -> String {
    match count {
        1 => "1 file".to_string(),
        n => format!("{n} files"),
    }
}
