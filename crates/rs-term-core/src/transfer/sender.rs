//! The sending side of XMODEM, XMODEM-1K and YMODEM.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Instant, UNIX_EPOCH};

use super::block::{
    cancel_sequence, encode, CanCounter, Flavor, ACK, BLOCK_TIMEOUT, CRC_REQUEST, EOT,
    HANDSHAKE_TIMEOUT, LONG_BLOCK, MAX_RETRIES, NAK, SHORT_BLOCK, SUB,
};
use super::ymodem;
use super::{Transfer, TransferProgress, TransferStatus};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Waiting for the receiver's `C` or NAK.
    Start,
    /// YMODEM: the file header is sent.
    Header,
    /// YMODEM: the header is acknowledged; waiting for the receiver to ask
    /// for the data.
    DataStart,
    Data,
    Eot,
    /// YMODEM: the file is done; waiting for the receiver to ask for the
    /// next header.
    NextHeader,
    /// YMODEM: the empty header that ends the batch is sent.
    End,
}

struct Current {
    reader: File,
    name: String,
    size: u64,
    mtime: u64,
    /// Bytes read from the file, and bytes the receiver has acknowledged.
    read: u64,
    acked: u64,
}

pub(super) struct Sender {
    flavor: Flavor,
    queue: VecDeque<PathBuf>,
    current: Option<Current>,
    /// The receiver asked for CRC (else checksum).
    crc: bool,
    state: State,
    number: u8,
    /// The last block (or EOT) as sent, for a retransmission.
    packet: Vec<u8>,
    /// File bytes in that block.
    payload: u64,
    retries: u32,
    deadline: Instant,
    /// The block (or EOT) the receiver was handed is not acknowledged yet.
    /// One ACK answers one block and closes this until the next block has
    /// gone out, so a late duplicate ACK (after a retransmission) cannot
    /// acknowledge a block the receiver never answered.
    ack_open: bool,
    /// A block is in `out` and not yet taken; `take_output` opens `ack_open`.
    block_queued: bool,
    cans: CanCounter,
    out: Vec<u8>,
    status: TransferStatus,
    files_done: u32,
    bytes_done: u64,
    /// The last file finished: its name and size.
    last: (String, u64),
}

impl Sender {
    pub(super) fn new(flavor: Flavor, files: Vec<PathBuf>, now: Instant) -> Result<Self, String> {
        if files.is_empty() {
            return Err("No file to send".into());
        }
        for path in &files {
            check_file(path)?;
        }
        Ok(Self {
            flavor,
            queue: files.into(),
            current: None,
            crc: false,
            state: State::Start,
            number: 0,
            packet: Vec::new(),
            payload: 0,
            retries: 0,
            deadline: now + HANDSHAKE_TIMEOUT,
            ack_open: false,
            block_queued: false,
            cans: CanCounter::default(),
            out: Vec::new(),
            status: TransferStatus::Running,
            files_done: 0,
            bytes_done: 0,
            last: (String::new(), 0),
        })
    }

    fn finished(&self) -> bool {
        self.status != TransferStatus::Running
    }

    fn fail(&mut self, reason: impl Into<String>, notify: bool) {
        if notify {
            self.out.extend(cancel_sequence());
        }
        self.current = None;
        self.status = TransferStatus::Failed(reason.into());
    }

    fn finish(&mut self) {
        let text = match self.files_done {
            1 => format!("Sent {} ({} bytes)", self.last.0, self.bytes_done),
            n => format!("Sent {n} files ({} bytes)", self.bytes_done),
        };
        self.status = TransferStatus::Done(text);
    }

    fn on_byte(&mut self, byte: u8, now: Instant) {
        if self.cans.push(byte) {
            self.fail("Cancelled by the receiver", false);
            return;
        }
        if byte == ACK {
            if !self.ack_open {
                return;
            }
            self.ack_open = false;
            // Whatever is still waiting in `out` is a retransmission of the
            // block this ACK answers (the port had no room to take it). Sent
            // later, the receiver's ACK of that copy would pass the gate
            // for the next block.
            self.out.clear();
        }
        match (byte, self.state) {
            (CRC_REQUEST, State::Start) => {
                self.crc = true;
                self.begin_file(now);
            }
            (NAK, State::Start) => {
                self.crc = false;
                self.begin_file(now);
            }
            (CRC_REQUEST, State::DataStart) => self.send_data(now),
            (CRC_REQUEST, State::NextHeader) => self.begin_file(now),
            (ACK, State::Header) => {
                self.retries = 0;
                self.number = 1;
                self.state = State::DataStart;
                self.deadline = now + HANDSHAKE_TIMEOUT;
            }
            (ACK, State::Data) => self.data_acked(now),
            (ACK, State::Eot) => self.file_done(now),
            (ACK, State::End) => self.finish(),
            (NAK, State::Header | State::Data | State::Eot | State::End) => {
                self.resend(now, "Too many NAKs from the receiver");
            }
            _ => {}
        }
    }

    /// Starts the next file: its header for YMODEM, its first block for
    /// XMODEM. A YMODEM batch with no file left ends with an empty header.
    fn begin_file(&mut self, now: Instant) {
        let Some(path) = self.queue.pop_front() else {
            self.number = 0;
            self.send_block(vec![0; SHORT_BLOCK], State::End, now);
            return;
        };
        match open(&path) {
            Ok(current) => self.current = Some(current),
            Err(error) => return self.fail(error, true),
        }
        if self.flavor == Flavor::Ymodem {
            self.number = 0;
            let header = match &self.current {
                Some(c) => ymodem::header(&c.name, c.size, c.mtime),
                None => return,
            };
            self.send_block(header, State::Header, now);
        } else {
            self.number = 1;
            self.send_data(now);
        }
    }

    fn send_block(&mut self, data: Vec<u8>, state: State, now: Instant) {
        self.packet = encode(self.number, &data, self.crc);
        self.out.extend_from_slice(&self.packet);
        self.block_queued = true;
        self.state = state;
        self.deadline = now + BLOCK_TIMEOUT;
    }

    /// Sends the next block of the file, or EOT when it is all sent.
    fn send_data(&mut self, now: Instant) {
        let Some(current) = self.current.as_mut() else {
            return;
        };
        let remaining = current.size - current.read;
        if remaining == 0 {
            return self.send_eot(now);
        }
        let size = match self.flavor {
            Flavor::Xmodem => SHORT_BLOCK,
            Flavor::Xmodem1k if self.crc => LONG_BLOCK,
            Flavor::Xmodem1k => SHORT_BLOCK,
            Flavor::Ymodem if remaining > SHORT_BLOCK as u64 => LONG_BLOCK,
            Flavor::Ymodem => SHORT_BLOCK,
        };
        let want = remaining.min(size as u64) as usize;
        let mut data = vec![SUB; size];
        if let Err(error) = current.reader.read_exact(&mut data[..want]) {
            let reason = format!("Cannot read {}: {error}", current.name);
            return self.fail(reason, true);
        }
        current.read += want as u64;
        self.payload = want as u64;
        self.send_block(data, State::Data, now);
    }

    fn send_eot(&mut self, now: Instant) {
        self.packet = vec![EOT];
        self.out.push(EOT);
        self.block_queued = true;
        self.state = State::Eot;
        self.deadline = now + BLOCK_TIMEOUT;
    }

    fn data_acked(&mut self, now: Instant) {
        if let Some(current) = self.current.as_mut() {
            current.acked += self.payload;
        }
        self.number = self.number.wrapping_add(1);
        self.retries = 0;
        self.send_data(now);
    }

    fn file_done(&mut self, now: Instant) {
        if let Some(current) = self.current.take() {
            self.files_done += 1;
            self.bytes_done += current.size;
            self.last = (current.name, current.size);
        }
        self.retries = 0;
        if self.flavor == Flavor::Ymodem {
            self.state = State::NextHeader;
            self.deadline = now + BLOCK_TIMEOUT;
        } else {
            self.finish();
        }
    }

    /// Sends the last block again (the receiver NAKed it or stayed silent).
    fn resend(&mut self, now: Instant, reason: &str) {
        self.retries += 1;
        if self.retries > MAX_RETRIES {
            return self.fail(reason, true);
        }
        self.out.extend_from_slice(&self.packet);
        self.deadline = now + BLOCK_TIMEOUT;
    }

    fn on_timer(&mut self, now: Instant) {
        if now < self.deadline {
            return;
        }
        match self.state {
            State::Start | State::DataStart => {
                self.fail("Timed out waiting for the receiver", true)
            }
            // The files are across; a receiver that skips the closing
            // header does not make the batch fail. Files still queued were
            // never asked for.
            State::NextHeader if self.queue.is_empty() => self.finish(),
            State::NextHeader => self.fail("Timed out waiting for the receiver", true),
            State::Header | State::Data | State::Eot | State::End => {
                self.resend(now, "The receiver stopped answering");
            }
        }
    }
}

impl Transfer for Sender {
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
        if std::mem::take(&mut self.block_queued) {
            self.ack_open = true;
        }
        std::mem::take(&mut self.out)
    }

    fn progress(&self) -> TransferProgress {
        match &self.current {
            Some(c) => TransferProgress {
                file: c.name.clone(),
                bytes: c.acked,
                total: Some(c.size),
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

fn check_file(path: &Path) -> Result<(), String> {
    let meta = fs::metadata(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    if meta.is_file() {
        Ok(())
    } else {
        Err(format!("{} is not a regular file", path.display()))
    }
}

fn open(path: &Path) -> Result<Current, String> {
    let read_error = |e: std::io::Error| format!("Cannot read {}: {e}", path.display());
    let reader = File::open(path).map_err(read_error)?;
    let meta = reader.metadata().map_err(read_error)?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_secs());
    let name = path
        .file_name()
        .map_or_else(|| "file".into(), |n| n.to_string_lossy().into_owned());
    Ok(Current {
        reader,
        name,
        size: meta.len(),
        mtime,
        read: 0,
        acked: 0,
    })
}
