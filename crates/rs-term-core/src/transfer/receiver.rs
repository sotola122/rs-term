//! The receiving side of XMODEM and YMODEM.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant, UNIX_EPOCH};

use super::block::{
    block_len, cancel_sequence, parse, Block, CanCounter, Flavor, Parsed, ACK, CAN, CRC_REQUEST,
    CRC_TRIES, EOT, HANDSHAKE_TIMEOUT, IDLE_TIMEOUT, MAX_RETRIES, NAK, QUIET, SOH, START_INTERVAL,
    STX, SUB,
};
use super::ymodem;
use super::{Transfer, TransferProgress, TransferStatus};

/// The file being received. The last block waits in `pending` until the
/// next one arrives or the file ends, because only then it is known whether
/// the block ends the file (and so whether its SUB padding is cut off).
struct Incoming {
    file: File,
    path: PathBuf,
    name: String,
    /// The size the sender announced (YMODEM).
    size: Option<u64>,
    mtime: Option<u64>,
    written: u64,
    pending: Vec<u8>,
}

impl Incoming {
    fn new(file: File, path: PathBuf, size: Option<u64>, mtime: Option<u64>) -> Self {
        let name = path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        Self {
            file,
            path,
            name,
            size,
            mtime,
            written: 0,
            pending: Vec::new(),
        }
    }

    /// Writes the pending block, cut to the announced size. `last` is the
    /// end of the file: without an announced size its trailing SUB padding
    /// goes.
    fn flush(&mut self, last: bool) -> io::Result<()> {
        let mut data = &self.pending[..];
        if last && self.size.is_none() {
            let keep = data.iter().rposition(|&b| b != SUB).map_or(0, |at| at + 1);
            data = &data[..keep];
        }
        if let Some(size) = self.size {
            let room = size.saturating_sub(self.written);
            data = &data[..room.min(data.len() as u64) as usize];
        }
        self.file.write_all(data)?;
        self.written += data.len() as u64;
        self.pending.clear();
        Ok(())
    }

    /// Bytes received so far, announced size at most.
    fn received(&self) -> u64 {
        let all = self.written + self.pending.len() as u64;
        self.size.map_or(all, |size| all.min(size))
    }
}

/// What the receiver does with bytes that are no frame. Frames are only
/// looked for at a frame start: after a framing error the rest of the
/// damaged block (or whatever else follows) is thrown away until the line
/// has been quiet, for data bytes in it (0x01, 0x02, 0x04, 0x18) must not be
/// taken for SOH, STX, EOT or CAN.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purge {
    /// Bytes are read as frames.
    Off,
    /// Throw bytes away until the line is quiet. The sender may not have
    /// started (it is noise, not a damaged block), so nothing is sent.
    Silent,
    /// The same, then ask for the block again.
    Nak,
}

pub(super) struct Receiver {
    flavor: Flavor,
    /// The directory (YMODEM).
    dir: PathBuf,
    /// The blocks carry a CRC (else a checksum): what the last start
    /// character asked for.
    crc: bool,
    /// YMODEM: the next block is a file header (number 0).
    header_phase: bool,
    /// A block of this phase has arrived: the start character is done.
    got_first: bool,
    expected: u8,
    /// One EOT was answered with NAK; a second one ends the file.
    eot_seen: bool,
    rx: Vec<u8>,
    /// After a framing error: bytes are dropped until the line is quiet.
    purge: Purge,
    last_rx: Instant,
    start_tries: u32,
    next_start: Instant,
    phase_started: Instant,
    deadline: Instant,
    retries: u32,
    cans: CanCounter,
    out: Vec<u8>,
    status: TransferStatus,
    incoming: Option<Incoming>,
    files_done: u32,
    bytes_done: u64,
    last: (String, u64),
}

impl Receiver {
    /// XMODEM: the file is created (never over an existing one) before the
    /// first start character goes out.
    pub(super) fn xmodem(path: PathBuf, now: Instant) -> Result<Self, String> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|error| match error.kind() {
                io::ErrorKind::AlreadyExists => format!("{} already exists", path.display()),
                _ => format!("Cannot create {}: {error}", path.display()),
            })?;
        let mut receiver = Self::new(Flavor::Xmodem, PathBuf::new(), now);
        receiver.incoming = Some(Incoming::new(file, path, None, None));
        receiver.expected = 1;
        receiver.begin_phase(now);
        Ok(receiver)
    }

    /// YMODEM: files land in `dir`, which must exist.
    pub(super) fn ymodem(dir: PathBuf, now: Instant) -> Result<Self, String> {
        if !dir.is_dir() {
            return Err(format!("{} is not a directory", dir.display()));
        }
        let mut receiver = Self::new(Flavor::Ymodem, dir, now);
        receiver.header_phase = true;
        receiver.begin_phase(now);
        Ok(receiver)
    }

    fn new(flavor: Flavor, dir: PathBuf, now: Instant) -> Self {
        Self {
            flavor,
            dir,
            crc: true,
            header_phase: false,
            got_first: false,
            expected: 0,
            eot_seen: false,
            rx: Vec::new(),
            purge: Purge::Off,
            last_rx: now,
            start_tries: 0,
            next_start: now,
            phase_started: now,
            deadline: now + IDLE_TIMEOUT,
            retries: 0,
            cans: CanCounter::default(),
            out: Vec::new(),
            status: TransferStatus::Running,
            incoming: None,
            files_done: 0,
            bytes_done: 0,
            last: (String::new(), 0),
        }
    }

    fn finished(&self) -> bool {
        self.status != TransferStatus::Running
    }

    /// Starts asking the sender for the next header or data.
    fn begin_phase(&mut self, now: Instant) {
        self.got_first = false;
        self.start_tries = 0;
        self.phase_started = now;
        self.send_start(now);
    }

    /// `C` asks for CRC. XMODEM falls back to the checksum (NAK) when the
    /// sender does not answer three of them.
    fn send_start(&mut self, now: Instant) {
        let crc = self.flavor == Flavor::Ymodem || self.start_tries < CRC_TRIES;
        self.crc = crc;
        self.out.push(if crc { CRC_REQUEST } else { NAK });
        self.start_tries += 1;
        self.next_start = now + START_INTERVAL;
    }

    fn fail(&mut self, reason: impl Into<String>, notify: bool) {
        if notify {
            self.out.extend(cancel_sequence());
        }
        if let Some(Incoming { file, path, .. }) = self.incoming.take() {
            drop(file);
            let _ = fs::remove_file(path);
        }
        self.status = TransferStatus::Failed(reason.into());
    }

    fn finish(&mut self) {
        let text = match self.files_done {
            1 => format!("Received {} ({} bytes)", self.last.0, self.bytes_done),
            n => format!("Received {n} files ({} bytes)", self.bytes_done),
        };
        self.status = TransferStatus::Done(text);
    }

    /// Asks for the block again.
    fn nak(&mut self, now: Instant) {
        self.retries += 1;
        if self.retries > MAX_RETRIES {
            return self.fail("Too many errors", true);
        }
        self.out.push(NAK);
        self.deadline = now + IDLE_TIMEOUT;
    }

    fn on_byte(&mut self, byte: u8, now: Instant) {
        self.last_rx = now;
        if self.purge != Purge::Off {
            return;
        }
        if !self.rx.is_empty() {
            self.rx.push(byte);
            return self.on_partial(now);
        }
        if self.cans.push(byte) {
            return self.fail("Cancelled by the sender", false);
        }
        match byte {
            SOH | STX => {
                // A block, not the repeat of an EOT the sender owes us.
                self.eot_seen = false;
                self.rx.push(byte);
            }
            EOT => self.on_eot(now),
            CAN => {}
            _ => self.start_purge(false),
        }
    }

    /// A framing error: throw the line away until it is quiet. The sender is
    /// asked for the block again then, unless this was noise before it
    /// started (`heard_block` false): a NAK would pick its checksum mode.
    fn start_purge(&mut self, heard_block: bool) {
        self.rx.clear();
        self.eot_seen = false;
        self.purge = if heard_block || self.got_first || self.files_done > 0 {
            Purge::Nak
        } else {
            Purge::Silent
        };
    }

    /// The receiver asked for the checksum, but a CRC sender may be there:
    /// it saw an earlier `C` and its first block was lost. Such a block is
    /// one byte longer than a checksum block.
    fn mode_unconfirmed(&self) -> bool {
        !self.crc && !self.got_first
    }

    fn on_partial(&mut self, now: Instant) {
        let mut crc = self.crc;
        if self.mode_unconfirmed() {
            // A block that is whole for a checksum may be the start of one
            // with CRC: it is judged when the next byte arrives or the line
            // falls quiet (see `settle`).
            if self.rx.len() <= block_len(self.rx[0], false) {
                return;
            }
            crc = true;
        }
        match parse(&self.rx, crc) {
            Parsed::More => {}
            Parsed::Bad => self.start_purge(true),
            Parsed::Good(block) => {
                self.rx.clear();
                self.crc = crc;
                self.on_block(block, now);
            }
        }
    }

    /// The line fell quiet in the middle of a block before the first one
    /// was accepted: a whole checksum block is one, anything else was cut.
    fn settle(&mut self, now: Instant) {
        if self.mode_unconfirmed() && self.rx.len() == block_len(self.rx[0], false) {
            match parse(&self.rx, false) {
                Parsed::Good(block) => {
                    self.rx.clear();
                    return self.on_block(block, now);
                }
                Parsed::Bad => return self.start_purge(true),
                Parsed::More => {}
            }
        }
        // A truncated first block: the sender will send it again.
        self.rx.clear();
    }

    fn on_block(&mut self, block: Block, now: Instant) {
        if self.header_phase {
            if block.number == 0 {
                self.on_header(&block.data, now);
            } else {
                self.nak(now);
            }
        } else if block.number == self.expected {
            if let Err(error) = self.store(block.data) {
                return self.fail(error, true);
            }
            self.expected = self.expected.wrapping_add(1);
            self.got_first = true;
            self.eot_seen = false;
            self.retries = 0;
            self.acknowledge(now);
        } else if block.number == self.expected.wrapping_sub(1) {
            // The sender did not see the ACK and sent the block again.
            self.acknowledge(now);
        } else {
            self.fail("Blocks out of sequence", true);
        }
    }

    fn acknowledge(&mut self, now: Instant) {
        self.out.push(ACK);
        self.deadline = now + IDLE_TIMEOUT;
    }

    fn store(&mut self, data: Vec<u8>) -> Result<(), String> {
        let incoming = self.incoming.as_mut().ok_or("No file to write")?;
        incoming
            .flush(false)
            .map_err(|error| format!("Cannot write {}: {error}", incoming.name))?;
        incoming.pending = data;
        Ok(())
    }

    /// A YMODEM header: opens the file, or ends the batch when the name is
    /// empty.
    fn on_header(&mut self, data: &[u8], now: Instant) {
        let header = ymodem::parse_header(data);
        if header.name.is_empty() {
            self.out.push(ACK);
            return self.finish();
        }
        let name = ymodem::sanitize_name(&header.name);
        match ymodem::create_unique(&self.dir, &name) {
            Ok((file, path)) => {
                self.incoming = Some(Incoming::new(file, path, header.size, header.mtime));
                self.out.push(ACK);
                self.header_phase = false;
                self.expected = 1;
                self.retries = 0;
                self.begin_phase(now);
            }
            Err(error) => self.fail(format!("Cannot create {name}: {error}"), true),
        }
    }

    fn on_eot(&mut self, now: Instant) {
        if self.header_phase {
            // The sender repeats the EOT whose ACK was lost.
            if self.files_done > 0 {
                self.out.push(ACK);
            }
        } else if self.eot_seen {
            self.end_file(now);
        } else {
            // Answer the first EOT with NAK: a stray 0x04 in damaged data
            // must not end the file.
            self.eot_seen = true;
            self.out.push(NAK);
            self.deadline = now + IDLE_TIMEOUT;
        }
    }

    fn end_file(&mut self, now: Instant) {
        if let Err(error) = self.close_file() {
            return self.fail(error, true);
        }
        self.out.push(ACK);
        if self.flavor == Flavor::Ymodem {
            self.header_phase = true;
            self.eot_seen = false;
            self.begin_phase(now);
        } else {
            self.finish();
        }
    }

    /// Writes the last block, checks the size and stamps the file.
    fn close_file(&mut self) -> Result<(), String> {
        let mut incoming = self.incoming.take().ok_or("No file to close")?;
        let name = incoming.name.clone();
        let result = incoming
            .flush(true)
            .map_err(|error| format!("Cannot write {name}: {error}"))
            .and_then(|()| match incoming.size {
                Some(size) if size != incoming.written => Err(format!(
                    "{name}: received {} of {size} bytes",
                    incoming.written
                )),
                _ => Ok(()),
            });
        if let Err(error) = result {
            // `fail` removes the file: put it back for that.
            self.incoming = Some(incoming);
            return Err(error);
        }
        // A peer's time the platform cannot hold is skipped, not an error.
        let stamp = incoming
            .mtime
            .filter(|&seconds| seconds != 0)
            .and_then(|seconds| UNIX_EPOCH.checked_add(Duration::from_secs(seconds)));
        if let Some(stamp) = stamp {
            let _ = incoming.file.set_modified(stamp);
        }
        self.files_done += 1;
        self.bytes_done += incoming.written;
        self.last = (name, incoming.written);
        Ok(())
    }

    fn on_timer(&mut self, now: Instant) {
        let quiet = now.saturating_duration_since(self.last_rx) >= QUIET;
        if self.purge != Purge::Off {
            if quiet {
                let ask = self.purge == Purge::Nak;
                self.purge = Purge::Off;
                if ask {
                    self.nak(now);
                }
            }
        } else if !self.got_first {
            if !self.rx.is_empty() {
                if quiet {
                    self.settle(now);
                }
            } else if now >= self.phase_started + HANDSHAKE_TIMEOUT {
                self.fail("Timed out waiting for the sender", true);
            } else if now >= self.next_start {
                self.send_start(now);
            }
        } else if !self.rx.is_empty() && quiet {
            self.rx.clear();
            self.nak(now);
        } else if self.rx.is_empty() && now >= self.deadline {
            self.nak(now);
        }
    }
}

impl Transfer for Receiver {
    fn feed(&mut self, bytes: &[u8], now: Instant) -> usize {
        let mut used = 0;
        for &byte in bytes {
            if self.finished() {
                break;
            }
            self.on_byte(byte, now);
            used += 1;
        }
        used
    }

    fn poll(&mut self, now: Instant) -> TransferStatus {
        if !self.finished() {
            self.on_timer(now);
        }
        self.status.clone()
    }

    fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.out)
    }

    fn progress(&self) -> TransferProgress {
        match &self.incoming {
            Some(i) => TransferProgress {
                file: i.name.clone(),
                bytes: i.received(),
                total: i.size,
                files_done: self.files_done,
            },
            None => TransferProgress {
                file: self.last.0.clone(),
                bytes: self.last.1,
                total: (!self.last.0.is_empty()).then_some(self.last.1),
                files_done: self.files_done,
            },
        }
    }

    fn cancel(&mut self) {
        if !self.finished() {
            self.fail("Cancelled", true);
        }
    }
}
