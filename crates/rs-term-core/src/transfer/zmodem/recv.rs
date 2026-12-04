//! The receiving side: ZRINIT, ZFILE, ZRPOS, data, ZEOF, ZFIN, `OO`.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

use super::frame::{
    Decoder, Encoder, Event, Header, CANFC32, CANFDX, CANOVIO, ZABORT, ZACK, ZCAN, ZCHALLENGE,
    ZCOMMAND, ZCOMPL, ZCRCE, ZCRCQ, ZCRCW, ZDATA, ZEOF, ZFILE, ZFIN, ZFREECNT, ZNAK, ZRPOS,
    ZRQINIT, ZSINIT,
};
use super::{abort_sequence, files_text, MAX_RETRIES, TIMEOUT};
use crate::transfer::{Transfer, TransferProgress, TransferStatus};

/// How long to wait for the sender's `OO` after our ZFIN.
const OO_WAIT: Duration = Duration::from_secs(1);
/// Longest local file name kept, in bytes.
const MAX_NAME: usize = 200;
/// Positions are 32-bit on the wire: nothing past this is received.
const MAX_POS: u64 = u32::MAX as u64;

/// What the next data subpacket belongs to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Expect {
    Nothing,
    /// ZFILE's name and attributes.
    FileInfo,
    /// ZSINIT's attention string.
    Sinit,
    Command,
    /// File data at the expected offset.
    Data,
    /// Data that is already known to be wrong; wait for the next header.
    Junk,
}

struct Incoming {
    file: File,
    path: PathBuf,
    /// The name as the sender announced it.
    wire_name: String,
    size: Option<u64>,
    mtime: Option<u64>,
    offset: u64,
}

pub(super) struct Receiver {
    dir: PathBuf,
    dec: Decoder,
    enc: Encoder,
    /// ZRINIT flags and buffer size we announce.
    flags: u8,
    buf: u16,
    out: Vec<u8>,
    /// The last frame sent, repeated on ZNAK and timeouts. A ZNAK of ours is
    /// never kept: the sender answers it with its last frame, and repeating
    /// the ZNAK to that frame would loop for ever.
    ctl: Vec<u8>,
    expect: Expect,
    cur: Option<Incoming>,
    progress: TransferProgress,
    /// After our ZFIN: when it was sent, and how many `O` came in a row.
    finishing: Option<Instant>,
    oo: u8,
    now: Instant,
    since: Instant,
    retries: u32,
    status: Option<TransferStatus>,
}

impl Receiver {
    pub fn new(dir: PathBuf, now: Instant) -> Result<Self, String> {
        Self::with_caps(dir, now, CANFDX | CANOVIO | CANFC32, 0)
    }

    /// A receiver that announces other capabilities (ESCCTL, no CRC-32, a
    /// buffer size).
    pub fn with_caps(dir: PathBuf, now: Instant, flags: u8, buf: u16) -> Result<Self, String> {
        if !dir.is_dir() {
            return Err(format!("{} is not a directory", dir.display()));
        }
        let mut receiver = Self {
            dir,
            dec: Decoder::new(),
            enc: Encoder::new(false),
            flags,
            buf,
            out: Vec::new(),
            ctl: Vec::new(),
            expect: Expect::Nothing,
            cur: None,
            progress: TransferProgress::default(),
            finishing: None,
            oo: 0,
            now,
            since: now,
            retries: 0,
            status: None,
        };
        receiver.send_zrinit();
        Ok(receiver)
    }

    fn send_hex(&mut self, h: Header) {
        let mut frame = Vec::new();
        self.enc.hex_header(&mut frame, h);
        self.out.extend_from_slice(&frame);
        if h.kind != ZNAK {
            self.ctl = frame;
        }
        self.since = self.now;
    }

    fn send_zrinit(&mut self) {
        self.send_hex(Header::zrinit(self.flags, self.buf));
    }

    /// Asks the sender to continue at the end of what we have.
    fn send_rpos(&mut self) {
        let offset = self.cur.as_ref().map_or(0, |c| c.offset);
        self.send_hex(Header::pos(ZRPOS, offset as u32));
        self.expect = Expect::Junk;
    }

    fn resend_ctl(&mut self) {
        let frame = self.ctl.clone();
        self.out.extend_from_slice(&frame);
    }

    fn fail(&mut self, msg: &str, abort: bool) {
        if self.status.is_some() {
            return;
        }
        self.out.clear();
        if abort {
            self.out.extend_from_slice(&abort_sequence());
        }
        self.discard();
        self.status = Some(TransferStatus::Failed(format!("ZMODEM: {msg}")));
    }

    /// Drops the file being received and deletes what was written of it.
    fn discard(&mut self) {
        if let Some(c) = self.cur.take() {
            drop(c.file);
            let _ = std::fs::remove_file(&c.path);
        }
    }

    fn on_event(&mut self, event: Event) {
        match event {
            Event::Header(h) => self.on_header(h),
            Event::Data { data, end } => self.on_data(&data, end),
            Event::BadData => self.on_bad_data(),
            Event::BadHeader => self.on_bad_header(),
            Event::Cancel => self.fail("canceled by the sender", false),
        }
    }

    fn on_header(&mut self, h: Header) {
        self.retries = 0;
        self.since = self.now;
        let pos = h.position();
        match h.kind {
            ZRQINIT => self.send_zrinit(),
            ZSINIT => self.expect = Expect::Sinit,
            ZFILE => self.expect = Expect::FileInfo,
            ZCOMMAND => self.expect = Expect::Command,
            ZDATA => self.on_zdata(pos),
            ZEOF => self.on_zeof(pos),
            ZFIN => self.on_zfin(),
            ZCHALLENGE => self.send_hex(Header {
                kind: ZACK,
                data: h.data,
            }),
            ZFREECNT => self.send_hex(Header::pos(ZACK, 0)),
            ZNAK => self.resend_ctl(),
            ZCAN | ZABORT => self.fail("aborted by the sender", false),
            _ => {}
        }
    }

    fn on_zdata(&mut self, pos: u32) {
        match &self.cur {
            Some(c) if pos == c.offset as u32 => self.expect = Expect::Data,
            Some(_) => self.send_rpos(),
            None => {
                self.expect = Expect::Junk;
                self.resend_ctl();
            }
        }
    }

    fn on_zeof(&mut self, pos: u32) {
        let Some(c) = &self.cur else {
            return self.resend_ctl();
        };
        if pos != c.offset as u32 {
            // A ZEOF that overtook an error we already asked to repair.
            return;
        }
        self.finish_file();
    }

    fn finish_file(&mut self) {
        let Some(c) = &self.cur else { return };
        if let Some(size) = c.size.filter(|&s| s != 0) {
            if size != c.offset {
                let msg = format!(
                    "{}: received {} of {} bytes",
                    self.progress.file, c.offset, size
                );
                return self.fail(&msg, true);
            }
        }
        let Some(c) = self.cur.take() else { return };
        let stamp = c
            .mtime
            .filter(|&m| m != 0)
            .and_then(|secs| UNIX_EPOCH.checked_add(Duration::from_secs(secs)));
        if let Some(stamp) = stamp {
            // The time stamp is a courtesy; a failure leaves the file intact.
            let _ = c.file.set_modified(stamp);
        }
        self.progress.files_done += 1;
        self.expect = Expect::Nothing;
        self.send_zrinit();
    }

    fn on_zfin(&mut self) {
        if self.finishing.is_some() {
            return self.resend_ctl();
        }
        if self.cur.is_some() {
            let msg = format!("the sender stopped inside {}", self.progress.file);
            self.fail(&msg, false);
            return self.send_hex(Header::pos(ZFIN, 0));
        }
        self.send_hex(Header::pos(ZFIN, 0));
        self.finishing = Some(self.now);
        self.expect = Expect::Nothing;
    }

    fn on_data(&mut self, data: &[u8], end: u8) {
        match self.expect {
            Expect::FileInfo => self.open_file(data),
            Expect::Sinit => {
                self.expect = Expect::Nothing;
                self.send_hex(Header::pos(ZACK, 1));
            }
            Expect::Command => {
                // Remote commands are never run; report failure.
                self.expect = Expect::Nothing;
                self.send_hex(Header::pos(ZCOMPL, 1));
            }
            Expect::Data => self.write_data(data, end),
            Expect::Nothing | Expect::Junk => {}
        }
    }

    fn on_bad_data(&mut self) {
        match self.expect {
            Expect::Data => self.send_rpos(),
            Expect::FileInfo | Expect::Sinit | Expect::Command => {
                self.expect = Expect::Nothing;
                self.send_hex(Header::pos(ZNAK, 0));
            }
            Expect::Nothing | Expect::Junk => {}
        }
    }

    fn on_bad_header(&mut self) {
        if self.expect == Expect::Junk || self.finishing.is_some() {
            return;
        }
        if self.cur.is_some() {
            self.send_rpos();
        } else {
            self.send_hex(Header::pos(ZNAK, 0));
        }
    }

    /// The ZFILE subpacket: start the file and ask for its data from 0.
    fn open_file(&mut self, info: &[u8]) {
        self.expect = Expect::Nothing;
        let (wire_name, size, mtime) = parse_file_info(info);
        let repeated = self
            .cur
            .as_ref()
            .is_some_and(|c| c.offset == 0 && c.wire_name == wire_name);
        if !repeated {
            self.discard();
            if size.is_some_and(|s| s > MAX_POS) {
                let msg = format!("{wire_name}: over 4 GiB, too large for ZMODEM");
                return self.fail(&msg, true);
            }
            let (file, local) = match create_unique(&self.dir, &wire_name) {
                Ok(created) => created,
                Err(e) => return self.fail(&format!("{wire_name}: {e}"), true),
            };
            self.progress.file = local;
            self.progress.bytes = 0;
            self.progress.total = size;
            self.cur = Some(Incoming {
                file,
                path: self.dir.join(&self.progress.file),
                wire_name,
                size,
                mtime,
                offset: 0,
            });
        }
        self.send_rpos();
    }

    fn write_data(&mut self, data: &[u8], end: u8) {
        let Some(c) = self.cur.as_mut() else { return };
        let next = c.offset + data.len() as u64;
        // An announced size is below `MAX_POS`: `open_file` refuses larger ones.
        let announced = c.size.filter(|&s| s != 0);
        if next > announced.unwrap_or(MAX_POS) {
            let why = if announced.is_some() {
                "more data than announced"
            } else {
                "over 4 GiB, too large for ZMODEM"
            };
            let msg = format!("{}: {why}", self.progress.file);
            return self.fail(&msg, true);
        }
        if let Err(e) = c.file.write_all(data) {
            let msg = format!("{}: {e}", self.progress.file);
            return self.fail(&msg, true);
        }
        c.offset = next;
        self.progress.bytes = next;
        // Data that arrives is progress: only an idle line times out.
        self.since = self.now;
        self.retries = 0;
        if matches!(end, ZCRCQ | ZCRCW) {
            self.send_hex(Header::pos(ZACK, next as u32));
        }
        if matches!(end, ZCRCE | ZCRCW) {
            self.expect = Expect::Nothing;
        }
    }

    fn on_timeout(&mut self) {
        self.since = self.now;
        self.retries += 1;
        if self.retries > MAX_RETRIES {
            return self.fail("timed out", true);
        }
        if self.cur.is_some() {
            self.send_rpos();
        } else {
            self.resend_ctl();
        }
    }

    /// Looks for the sender's `OO` after our ZFIN; returns how many bytes it
    /// ends after.
    fn scan_oo(&mut self, bytes: &[u8]) -> Option<usize> {
        for (i, &b) in bytes.iter().enumerate() {
            self.oo = if b == b'O' { self.oo + 1 } else { 0 };
            if self.oo >= 2 {
                return Some(i + 1);
            }
        }
        None
    }

    fn finish(&mut self) {
        self.status = Some(TransferStatus::Done(format!(
            "ZMODEM: received {}",
            files_text(self.progress.files_done)
        )));
    }
}

impl Transfer for Receiver {
    fn feed(&mut self, bytes: &[u8], now: Instant) -> usize {
        self.now = now;
        if self.status.is_some() {
            return 0;
        }
        if self.finishing.is_some() {
            if let Some(used) = self.scan_oo(bytes) {
                self.finish();
                return used;
            }
        }
        let mut events = Vec::new();
        let mut at = 0;
        while at < bytes.len() {
            at += self.dec.push(&bytes[at..], &mut events);
            let was_finishing = self.finishing.is_some();
            for event in events.drain(..) {
                self.on_event(event);
                if self.status.is_some() {
                    return at;
                }
            }
            if !was_finishing && self.finishing.is_some() {
                // Our ZFIN just went out; the sender's `OO` may follow.
                if let Some(used) = self.scan_oo(&bytes[at..]) {
                    self.finish();
                    return at + used;
                }
            }
        }
        at
    }

    fn poll(&mut self, now: Instant) -> TransferStatus {
        self.now = now;
        if self.status.is_none() {
            if let Some(sent) = self.finishing {
                if now.saturating_duration_since(sent) >= OO_WAIT {
                    self.finish();
                }
            } else if now.saturating_duration_since(self.since) >= TIMEOUT {
                self.on_timeout();
            }
        }
        self.status.clone().unwrap_or(TransferStatus::Running)
    }

    fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.out)
    }

    fn progress(&self) -> TransferProgress {
        self.progress.clone()
    }

    fn cancel(&mut self) {
        self.fail("canceled", true);
    }
}

/// Splits ZFILE's payload `name NUL size mtime(octal) mode ...`.
fn parse_file_info(info: &[u8]) -> (String, Option<u64>, Option<u64>) {
    let mut parts = info.splitn(2, |&b| b == 0);
    let name = String::from_utf8_lossy(parts.next().unwrap_or_default()).into_owned();
    let attrs = parts.next().unwrap_or_default();
    let attrs = attrs.split(|&b| b == 0).next().unwrap_or_default();
    let attrs = String::from_utf8_lossy(attrs);
    let mut fields = attrs.split_whitespace();
    let size = fields.next().and_then(|s| s.parse().ok());
    let mtime = fields.next().and_then(|s| u64::from_str_radix(s, 8).ok());
    (name, size, mtime)
}

/// A local file name from the sender's: no directories, no characters a file
/// system refuses, no device names.
pub(super) fn sanitize_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let mut name: String = base
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    while name.len() > MAX_NAME {
        name.pop();
    }
    let name = name.trim().trim_end_matches('.').trim_end();
    if name.is_empty() {
        return "file".to_string();
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.ends_with(|c: char| c.is_ascii_digit()));
    if reserved {
        format!("_{name}")
    } else {
        name.to_string()
    }
}

/// Creates the file under `dir`, as `name`, `name.1`, `name.2`... never
/// replacing an existing one. Returns it with the name used.
fn create_unique(dir: &Path, wire_name: &str) -> io::Result<(File, String)> {
    let base = sanitize_name(wire_name);
    for n in 0..10_000u32 {
        let name = if n == 0 {
            base.clone()
        } else {
            format!("{base}.{n}")
        };
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dir.join(&name))
        {
            Ok(file) => return Ok((file, name)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "too many files with this name",
    ))
}
