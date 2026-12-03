//! The sending side: ZRQINIT, ZFILE, ZDATA stream, ZEOF, ZFIN, `OO`.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::time::{Duration, Instant, UNIX_EPOCH};

use super::frame::{
    crc32_update, Decoder, Encoder, Event, Header, CANFC32, CANFDX, CANOVIO, ESCCTL, ZABORT, ZACK,
    ZCAN, ZCRC, ZCRCE, ZCRCG, ZCRCQ, ZCRCW, ZDATA, ZEOF, ZFERR, ZFILE, ZFIN, ZNAK, ZRINIT, ZRPOS,
    ZRQINIT, ZSKIP,
};
use super::{abort_sequence, files_text, MAX_RETRIES, TIMEOUT};
use crate::transfer::{Transfer, TransferProgress, TransferStatus};

/// Data bytes per subpacket.
const BLOCK: usize = 1024;
/// Output produced per `take_output` while streaming, at least.
const BURST: usize = 8 * 1024;
/// Subpackets between ZCRCQ when the receiver has no buffer limit.
const QUERY_EVERY: u32 = 16;
/// ZRPOS to the same position this often in a row ends the transfer.
const MAX_SAME_RPOS: u32 = 10;
/// While streaming, this long without a header from the receiver makes the
/// sender ask for an acknowledgement.
pub(super) const STREAM_SILENCE: Duration = Duration::from_secs(30);
/// ZFILE conversion option: binary.
const ZCBIN: u8 = 1;

struct Entry {
    path: PathBuf,
    name: String,
    size: u64,
    mtime: u64,
    mode: u32,
}

impl Entry {
    fn load(path: PathBuf) -> Result<Self, String> {
        let meta = std::fs::metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        if !meta.is_file() {
            return Err(format!("{}: not a regular file", path.display()));
        }
        if meta.len() > u64::from(u32::MAX) {
            return Err(format!(
                "{}: over 4 GiB, too large for ZMODEM",
                path.display()
            ));
        }
        let name = path
            .file_name()
            .ok_or_else(|| format!("{}: no file name", path.display()))?
            .to_string_lossy()
            .replace('\0', "_");
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        Ok(Self {
            path,
            name,
            size: meta.len(),
            mtime,
            mode: file_mode(&meta),
        })
    }
}

#[cfg(unix)]
fn file_mode(meta: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode()
}

#[cfg(not(unix))]
fn file_mode(_: &std::fs::Metadata) -> u32 {
    0o100644
}

/// CRC-32 of the first `limit` bytes of the file at `path` (all if shorter).
fn file_crc32(path: &std::path::Path, limit: u64) -> io::Result<u32> {
    let mut file = File::open(path)?.take(limit);
    let mut buf = [0u8; 8 * 1024];
    let mut crc = !0u32;
    loop {
        match file.read(&mut buf)? {
            0 => return Ok(!crc),
            n => crc = buf[..n].iter().fold(crc, |c, &b| crc32_update(c, b)),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// ZRQINIT sent, waiting for ZRINIT.
    Start,
    /// ZFILE sent, waiting for ZRPOS or ZSKIP.
    WaitFile,
    /// Producing ZDATA subpackets.
    Stream,
    /// A ZCRCW went out, waiting for its ZACK.
    WaitAck,
    /// ZEOF sent, waiting for ZRINIT.
    WaitEof,
    /// ZFIN sent, waiting for the receiver's ZFIN.
    WaitFin,
}

/// What the receiver announced in its ZRINIT.
struct Caps {
    crc32: bool,
    /// Full duplex with overlapped I/O: no ZACK per subpacket needed.
    streaming: bool,
    /// Receiver buffer; 0 for none.
    buf: u64,
    block: usize,
}

pub(super) struct Sender {
    files: Vec<Entry>,
    cur: usize,
    file: Option<File>,
    phase: Phase,
    dec: Decoder,
    enc: Encoder,
    caps: Caps,
    out: Vec<u8>,
    /// The last non-data frame, repeated on a timeout or ZNAK.
    ctl: Vec<u8>,
    /// Next file position to send.
    pos: u64,
    /// Highest position the receiver confirmed (or the stream restarted at).
    acked: u64,
    need_zdata: bool,
    since_query: u32,
    last_rpos: Option<u64>,
    same_rpos: u32,
    files_done: u32,
    now: Instant,
    since: Instant,
    retries: u32,
    status: Option<TransferStatus>,
}

impl Sender {
    pub fn new(files: Vec<PathBuf>, now: Instant) -> Result<Self, String> {
        if files.is_empty() {
            return Err("No files to send".to_string());
        }
        let files = files
            .into_iter()
            .map(Entry::load)
            .collect::<Result<Vec<_>, _>>()?;
        let mut sender = Self {
            files,
            cur: 0,
            file: None,
            phase: Phase::Start,
            dec: Decoder::new(),
            enc: Encoder::new(false),
            caps: Caps {
                crc32: false,
                streaming: false,
                buf: 0,
                block: BLOCK,
            },
            out: Vec::new(),
            ctl: Vec::new(),
            pos: 0,
            acked: 0,
            need_zdata: false,
            since_query: 0,
            last_rpos: None,
            same_rpos: 0,
            files_done: 0,
            now,
            since: now,
            retries: 0,
            status: None,
        };
        sender.send_hex(Header::pos(ZRQINIT, 0));
        Ok(sender)
    }

    fn send_hex(&mut self, h: Header) {
        let mut frame = Vec::new();
        self.enc.hex_header(&mut frame, h);
        self.send_ctl(frame);
    }

    fn send_ctl(&mut self, frame: Vec<u8>) {
        self.out.extend_from_slice(&frame);
        self.ctl = frame;
        self.since = self.now;
    }

    fn fail(&mut self, msg: &str, abort: bool) {
        if self.status.is_some() {
            return;
        }
        self.out.clear();
        if abort {
            self.out.extend_from_slice(&abort_sequence());
        }
        self.file = None;
        self.status = Some(TransferStatus::Failed(format!("ZMODEM: {msg}")));
    }

    fn on_event(&mut self, event: Event) {
        match event {
            Event::Header(h) => self.on_header(h),
            Event::Cancel => self.fail("canceled by the receiver", false),
            Event::BadHeader | Event::Data { .. } | Event::BadData => {}
        }
    }

    fn on_header(&mut self, h: Header) {
        self.retries = 0;
        self.since = self.now;
        let pos = h.position();
        match (self.phase, h.kind) {
            (_, ZCAN | ZABORT) => self.fail("aborted by the receiver", false),
            (_, ZFERR) => self.fail("the receiver reported a file error", true),
            (Phase::Start, ZRINIT) => {
                self.take_caps(h);
                self.send_zfile();
            }
            (Phase::WaitFile, ZRPOS) => self.start_stream(u64::from(pos)),
            (Phase::WaitFile, ZCRC) => self.send_file_crc(pos),
            (Phase::WaitFile | Phase::Stream | Phase::WaitAck | Phase::WaitEof, ZSKIP) => {
                self.next_file(false);
            }
            (Phase::Stream | Phase::WaitAck | Phase::WaitEof, ZRPOS) => self.on_rpos(pos),
            (Phase::Stream | Phase::WaitAck, ZACK) => self.on_ack(u64::from(pos)),
            (Phase::Stream | Phase::WaitAck, ZNAK) => self.start_stream(self.acked),
            (Phase::WaitEof, ZRINIT) => self.next_file(true),
            (Phase::WaitFin, ZFIN) => {
                self.out.extend_from_slice(b"OO");
                self.status = Some(TransferStatus::Done(format!(
                    "ZMODEM: sent {}",
                    files_text(self.files_done)
                )));
            }
            (_, ZNAK) => {
                let frame = self.ctl.clone();
                self.out.extend_from_slice(&frame);
            }
            _ => {}
        }
    }

    fn take_caps(&mut self, h: Header) {
        let flags = h.f0();
        let buf = u64::from(h.buf_size());
        self.enc.escctl = flags & ESCCTL != 0;
        self.caps = Caps {
            crc32: flags & CANFC32 != 0,
            streaming: flags & CANFDX != 0 && flags & CANOVIO != 0,
            buf,
            block: if buf == 0 {
                BLOCK
            } else {
                BLOCK.min(buf as usize)
            },
        };
    }

    /// Announces the current file.
    fn send_zfile(&mut self) {
        let entry = &self.files[self.cur];
        let file = match File::open(&entry.path) {
            Ok(file) => file,
            Err(e) => {
                let msg = format!("{}: {e}", entry.name);
                return self.fail(&msg, true);
            }
        };
        let left = &self.files[self.cur..];
        let info = format!(
            "{}\0{} {:o} {:o} 0 {} {}\0",
            entry.name,
            entry.size,
            entry.mtime,
            entry.mode,
            left.len(),
            left.iter().map(|e| e.size).sum::<u64>(),
        );
        self.file = Some(file);
        self.pos = 0;
        self.acked = 0;
        self.last_rpos = None;
        self.same_rpos = 0;
        let mut frame = Vec::new();
        let wide = self.caps.crc32;
        self.enc
            .bin_header(&mut frame, Header::flags(ZFILE, ZCBIN), wide);
        self.enc.subpacket(&mut frame, info.as_bytes(), ZCRCW, wide);
        self.phase = Phase::WaitFile;
        self.send_ctl(frame);
    }

    fn next_file(&mut self, done: bool) {
        if done {
            self.files_done += 1;
        }
        self.file = None;
        self.cur += 1;
        if self.cur < self.files.len() {
            self.send_zfile();
        } else {
            self.phase = Phase::WaitFin;
            self.send_hex(Header::pos(ZFIN, 0));
        }
    }

    /// (Re)starts the data stream at `pos`, past an error or an ACK.
    fn start_stream(&mut self, pos: u64) {
        let pos = pos.min(self.files[self.cur].size);
        if let Some(file) = self.file.as_mut() {
            if let Err(e) = file.seek(SeekFrom::Start(pos)) {
                return self.fail(&format!("{}: {e}", self.files[self.cur].name), true);
            }
        }
        self.pos = pos;
        self.acked = pos;
        self.need_zdata = true;
        self.since_query = 0;
        self.phase = Phase::Stream;
    }

    /// Answers the receiver's ZCRC: the CRC-32 of the first `len` bytes of the
    /// current file, or of the whole file for 0 (the receiver's crash recovery).
    fn send_file_crc(&mut self, len: u32) {
        let limit = if len == 0 { u64::MAX } else { u64::from(len) };
        let entry = &self.files[self.cur];
        match file_crc32(&entry.path, limit) {
            Ok(crc) => self.send_hex(Header::pos(ZCRC, crc)),
            Err(e) => {
                let msg = format!("{}: {e}", entry.name);
                self.fail(&msg, true);
            }
        }
    }

    /// The receiver asks to resume at `pos`.
    fn on_rpos(&mut self, pos: u32) {
        let pos = u64::from(pos);
        if self.last_rpos == Some(pos) {
            self.same_rpos += 1;
            if self.same_rpos >= MAX_SAME_RPOS {
                return self.fail("too many errors", true);
            }
        } else {
            self.last_rpos = Some(pos);
            self.same_rpos = 0;
        }
        self.start_stream(pos);
    }

    fn on_ack(&mut self, pos: u64) {
        if pos > self.acked && pos <= self.pos {
            self.acked = pos;
            self.same_rpos = 0;
        }
        if self.phase == Phase::WaitAck && pos == self.pos {
            self.phase = Phase::Stream;
            self.need_zdata = true;
        }
    }

    fn on_timeout(&mut self) {
        self.since = self.now;
        self.retries += 1;
        if self.retries > MAX_RETRIES {
            return self.fail("timed out", true);
        }
        if self.phase == Phase::WaitAck {
            self.start_stream(self.acked);
        } else {
            let frame = self.ctl.clone();
            self.out.extend_from_slice(&frame);
        }
    }

    /// Streaming and the receiver has not been heard for `STREAM_SILENCE`:
    /// end the frame with an empty ZCRCW, which it must acknowledge. The
    /// repeats of this share the retries of every other wait.
    fn on_silence(&mut self) {
        self.since = self.now;
        self.retries += 1;
        if self.retries > MAX_RETRIES {
            return self.fail("timed out", true);
        }
        let wide = self.caps.crc32;
        if self.need_zdata {
            let h = Header::pos(ZDATA, self.pos as u32);
            self.enc.bin_header(&mut self.out, h, wide);
        }
        self.enc.subpacket(&mut self.out, &[], ZCRCW, wide);
        self.phase = Phase::WaitAck;
        self.need_zdata = true;
    }

    /// Reads up to one block at the current position.
    fn read_block(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let Some(file) = self.file.as_mut() else {
            return Ok(0);
        };
        let mut n = 0;
        while n < buf.len() {
            match file.read(&mut buf[n..])? {
                0 => break,
                m => n += m,
            }
        }
        Ok(n)
    }

    /// The subpacket end for a block of `n` bytes at `self.pos`.
    fn subpacket_end(&mut self, n: usize, last: bool) -> u8 {
        if last {
            return ZCRCE;
        }
        if !self.caps.streaming {
            return ZCRCW;
        }
        if self.caps.buf > 0 {
            let in_flight = self.pos + n as u64 - self.acked;
            return if in_flight >= self.caps.buf {
                ZCRCW
            } else {
                ZCRCG
            };
        }
        self.since_query += 1;
        if self.since_query >= QUERY_EVERY {
            self.since_query = 0;
            ZCRCQ
        } else {
            ZCRCG
        }
    }

    /// Queues ZDATA subpackets until a burst is out or the frame must wait.
    fn produce(&mut self) {
        if self.phase != Phase::Stream {
            return;
        }
        let mut block = vec![0u8; self.caps.block];
        let wide = self.caps.crc32;
        while self.phase == Phase::Stream && self.out.len() < BURST {
            if self.need_zdata {
                let h = Header::pos(ZDATA, self.pos as u32);
                self.enc.bin_header(&mut self.out, h, wide);
                self.need_zdata = false;
            }
            let n = match self.read_block(&mut block) {
                Ok(n) => n,
                Err(e) => {
                    let msg = format!("{}: {e}", self.files[self.cur].name);
                    return self.fail(&msg, true);
                }
            };
            let size = self.files[self.cur].size;
            let last = n < block.len() || self.pos + n as u64 >= size;
            let end = self.subpacket_end(n, last);
            self.enc.subpacket(&mut self.out, &block[..n], end, wide);
            self.pos += n as u64;
            if last {
                self.finish_data();
            } else if end == ZCRCW {
                self.phase = Phase::WaitAck;
                self.since = self.now;
                self.need_zdata = true;
            }
        }
    }

    fn finish_data(&mut self) {
        let mut frame = Vec::new();
        let h = Header::pos(ZEOF, self.pos as u32);
        self.enc.bin_header(&mut frame, h, self.caps.crc32);
        self.phase = Phase::WaitEof;
        self.send_ctl(frame);
    }
}

impl Transfer for Sender {
    fn feed(&mut self, bytes: &[u8], now: Instant) -> usize {
        self.now = now;
        if self.status.is_some() {
            return 0;
        }
        let mut events = Vec::new();
        let mut at = 0;
        while at < bytes.len() {
            at += self.dec.push(&bytes[at..], &mut events);
            for event in events.drain(..) {
                self.on_event(event);
                if self.status.is_some() {
                    return at;
                }
            }
        }
        at
    }

    fn poll(&mut self, now: Instant) -> TransferStatus {
        self.now = now;
        if self.status.is_none() {
            let idle = now.saturating_duration_since(self.since);
            if self.phase == Phase::Stream {
                if idle >= STREAM_SILENCE {
                    self.on_silence();
                }
            } else if idle >= TIMEOUT {
                self.on_timeout();
            }
        }
        self.status.clone().unwrap_or(TransferStatus::Running)
    }

    fn take_output(&mut self) -> Vec<u8> {
        if self.status.is_none() {
            self.produce();
        }
        std::mem::take(&mut self.out)
    }

    fn progress(&self) -> TransferProgress {
        let entry = &self.files[self.cur.min(self.files.len() - 1)];
        TransferProgress {
            file: entry.name.clone(),
            bytes: self.pos,
            total: Some(entry.size),
            files_done: self.files_done,
        }
    }

    fn cancel(&mut self) {
        self.fail("canceled", true);
    }
}
