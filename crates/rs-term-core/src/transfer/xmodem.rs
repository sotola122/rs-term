//! XMODEM (128-byte blocks, checksum or CRC) and XMODEM-1K (1024-byte
//! blocks with CRC): one file per transfer.

use std::path::PathBuf;
use std::time::Instant;

use super::block::Flavor;
use super::receiver::Receiver;
use super::sender::Sender;
use super::Transfer;

pub(super) fn sender(
    one_k: bool,
    files: Vec<PathBuf>,
    now: Instant,
) -> Result<Box<dyn Transfer>, String> {
    if files.len() != 1 {
        return Err("XMODEM sends one file at a time".into());
    }
    let flavor = if one_k {
        Flavor::Xmodem1k
    } else {
        Flavor::Xmodem
    };
    Ok(Box::new(Sender::new(flavor, files, now)?))
}

/// `path` is the file to create; it must not exist.
pub(super) fn receiver(path: PathBuf, now: Instant) -> Result<Box<dyn Transfer>, String> {
    Ok(Box::new(Receiver::xmodem(path, now)?))
}
