//! YMODEM: a batch of files, each announced by a header block 0 with its
//! name, size and modification time.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

use super::block::{Flavor, LONG_BLOCK, SHORT_BLOCK};
use super::receiver::Receiver;
use super::sender::Sender;
use super::Transfer;

/// Longest file name taken from the line, in bytes.
const MAX_NAME: usize = 200;
/// How many `.N` suffixes are tried before a name counts as taken.
const MAX_SUFFIX: u32 = 9999;

pub(super) fn sender(files: Vec<PathBuf>, now: Instant) -> Result<Box<dyn Transfer>, String> {
    Ok(Box::new(Sender::new(Flavor::Ymodem, files, now)?))
}

pub(super) fn receiver(dir: PathBuf, now: Instant) -> Result<Box<dyn Transfer>, String> {
    Ok(Box::new(Receiver::ymodem(dir, now)?))
}

/// The data of block 0: `name NUL size mtime(octal) mode`, padded with NULs.
pub(super) fn header(name: &str, size: u64, mtime: u64) -> Vec<u8> {
    let mut data = name.as_bytes().to_vec();
    data.push(0);
    data.extend(format!("{size} {mtime:o} 100644").bytes());
    let block = if data.len() > SHORT_BLOCK {
        LONG_BLOCK
    } else {
        SHORT_BLOCK
    };
    data.resize(block, 0);
    data
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Header {
    /// As the sender wrote it; empty ends the batch.
    pub(super) name: String,
    pub(super) size: Option<u64>,
    pub(super) mtime: Option<u64>,
}

pub(super) fn parse_header(data: &[u8]) -> Header {
    let end = data.iter().position(|&b| b == 0).unwrap_or(data.len());
    let name = String::from_utf8_lossy(&data[..end]).into_owned();
    let rest = data.get(end + 1..).unwrap_or_default();
    let rest = &rest[..rest.iter().position(|&b| b == 0).unwrap_or(rest.len())];
    let rest = String::from_utf8_lossy(rest);
    let mut fields = rest.split_ascii_whitespace();
    let size = fields.next().and_then(|field| field.parse().ok());
    let mtime = fields
        .next()
        .and_then(|field| u64::from_str_radix(field, 8).ok());
    Header { name, size, mtime }
}

/// A name that is safe to create in the receive directory: no path, no
/// control or reserved characters, not empty, not a reserved device name.
pub(super) fn sanitize_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let mut name: String = base
        .chars()
        .map(|ch| {
            let bad = ch.is_control() || ch == '\u{FFFD}' || "<>:\"|?*".contains(ch);
            if bad {
                '_'
            } else {
                ch
            }
        })
        .collect();
    name.truncate(name.trim_end_matches(['.', ' ']).len());
    let name = name.trim_start();
    let mut name = if name.is_empty() {
        "file".to_string()
    } else {
        name.to_string()
    };
    if is_device_name(&name) {
        name.insert(0, '_');
    }
    while name.len() > MAX_NAME {
        name.pop();
    }
    name
}

/// Windows refuses `CON`, `NUL`, `COM1`... with or without an extension.
fn is_device_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix)
                .is_some_and(|n| n.len() == 1 && n != "0" && n.bytes().all(|b| b.is_ascii_digit()))
        })
}

/// Creates `name` in `dir`, or `name.1`, `name.2`... when it is taken; an
/// existing file is never touched.
pub(super) fn create_unique(dir: &Path, name: &str) -> io::Result<(File, PathBuf)> {
    for n in 0..=MAX_SUFFIX {
        let path = if n == 0 {
            dir.join(name)
        } else {
            dir.join(format!("{name}.{n}"))
        };
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((file, path)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "too many files with this name",
    ))
}
