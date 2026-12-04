//! ZMODEM wire format: CRCs, ZDLE escaping, headers and data subpackets.

pub(super) const ZPAD: u8 = b'*';
pub(crate) const ZDLE: u8 = 0x18;
pub(super) const ZBIN: u8 = b'A';
pub(super) const ZHEX: u8 = b'B';
pub(super) const ZBIN32: u8 = b'C';

/// Subpacket ends: frame ends (header follows).
pub(super) const ZCRCE: u8 = b'h';
/// Frame continues, no answer expected.
pub(super) const ZCRCG: u8 = b'i';
/// Frame continues, ZACK expected.
pub(super) const ZCRCQ: u8 = b'j';
/// Frame ends, ZACK expected.
pub(super) const ZCRCW: u8 = b'k';
/// ZDLE-escaped forms of 0x7f and 0xff.
const ZRUB0: u8 = b'l';
const ZRUB1: u8 = b'm';

pub(super) const CAN: u8 = 0x18;
pub(super) const BS: u8 = 0x08;
const DLE: u8 = 0x10;
const XON: u8 = 0x11;
const XOFF: u8 = 0x13;

// Frame types.
pub(super) const ZRQINIT: u8 = 0;
pub(super) const ZRINIT: u8 = 1;
pub(super) const ZSINIT: u8 = 2;
pub(super) const ZACK: u8 = 3;
pub(super) const ZFILE: u8 = 4;
pub(super) const ZSKIP: u8 = 5;
pub(super) const ZNAK: u8 = 6;
pub(super) const ZABORT: u8 = 7;
pub(super) const ZFIN: u8 = 8;
pub(super) const ZRPOS: u8 = 9;
pub(super) const ZDATA: u8 = 10;
pub(super) const ZEOF: u8 = 11;
pub(super) const ZFERR: u8 = 12;
pub(super) const ZCRC: u8 = 13;
pub(super) const ZCHALLENGE: u8 = 14;
pub(super) const ZCOMPL: u8 = 15;
pub(super) const ZCAN: u8 = 16;
pub(super) const ZFREECNT: u8 = 17;
pub(super) const ZCOMMAND: u8 = 18;

// ZRINIT capability flags (ZF0).
pub(super) const CANFDX: u8 = 0x01;
pub(super) const CANOVIO: u8 = 0x02;
pub(super) const CANFC32: u8 = 0x20;
pub(super) const ESCCTL: u8 = 0x40;

/// Longest data subpacket the decoder accepts, unescaped.
const MAX_SUBPACKET: usize = 32 * 1024;

const fn crc16_table() -> [u16; 256] {
    let mut table = [0u16; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = (i as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

const fn crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

static CRC16_TABLE: [u16; 256] = crc16_table();
static CRC32_TABLE: [u32; 256] = crc32_table();

/// CRC-16/XMODEM (polynomial 0x1021, initial 0).
pub(crate) fn crc16(data: &[u8]) -> u16 {
    data.iter().fold(0, |crc, &b| crc16_update(crc, b))
}

pub(crate) fn crc16_update(crc: u16, byte: u8) -> u16 {
    (crc << 8) ^ CRC16_TABLE[usize::from((crc >> 8) as u8 ^ byte)]
}

/// CRC-32 (IEEE, reflected).
#[cfg(test)]
pub(super) fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0, |crc, &b| crc32_update(crc, b))
}

pub(crate) fn crc32_update(crc: u32, byte: u8) -> u32 {
    (crc >> 8) ^ CRC32_TABLE[usize::from(crc as u8 ^ byte)]
}

/// A running CRC of either width, in the form it has on the wire.
struct Crc {
    wide: bool,
    value: u32,
}

impl Crc {
    fn new(wide: bool) -> Self {
        Self {
            wide,
            value: if wide { !0 } else { 0 },
        }
    }

    fn update(&mut self, byte: u8) {
        self.value = if self.wide {
            crc32_update(self.value, byte)
        } else {
            u32::from(crc16_update(self.value as u16, byte))
        };
    }

    /// The CRC as sent: CRC-16 high byte first, CRC-32 low byte first.
    fn wire(&self) -> ([u8; 4], usize) {
        if self.wide {
            ((!self.value).to_le_bytes(), 4)
        } else {
            let b = (self.value as u16).to_be_bytes();
            ([b[0], b[1], 0, 0], 2)
        }
    }

    fn matches(&self, wire: &[u8]) -> bool {
        let (mine, len) = self.wire();
        wire.len() == len && wire == &mine[..len]
    }
}

/// A frame header: type and the four position / flag bytes in wire order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Header {
    pub kind: u8,
    pub data: [u8; 4],
}

impl Header {
    pub fn pos(kind: u8, pos: u32) -> Self {
        Self {
            kind,
            data: pos.to_le_bytes(),
        }
    }

    pub fn flags(kind: u8, f0: u8) -> Self {
        Self {
            kind,
            data: [0, 0, 0, f0],
        }
    }

    /// ZRINIT: capability flags and the receiver's buffer size (0: none).
    pub fn zrinit(flags: u8, buf: u16) -> Self {
        let b = buf.to_le_bytes();
        Self {
            kind: ZRINIT,
            data: [b[0], b[1], 0, flags],
        }
    }

    pub fn position(&self) -> u32 {
        u32::from_le_bytes(self.data)
    }

    pub fn f0(&self) -> u8 {
        self.data[3]
    }

    pub fn buf_size(&self) -> u16 {
        u16::from_le_bytes([self.data[0], self.data[1]])
    }

    /// Whether data subpackets follow this header.
    fn carries_data(&self) -> bool {
        matches!(self.kind, ZFILE | ZSINIT | ZDATA | ZCOMMAND)
    }

    fn bytes(&self) -> [u8; 5] {
        let d = self.data;
        [self.kind, d[0], d[1], d[2], d[3]]
    }
}

/// Builds frames; remembers the last byte sent for the `@` CR rule.
pub(crate) struct Encoder {
    /// Escape every control character (the peer asked for ESCCTL).
    pub escctl: bool,
    last: u8,
}

impl Encoder {
    pub fn new(escctl: bool) -> Self {
        Self { escctl, last: 0 }
    }

    /// One byte, ZDLE-escaped when the line could mangle it: ZDLE, DLE, XON,
    /// XOFF and their high-bit forms, CR after `@` (telnet escape), and all
    /// control characters under ESCCTL.
    pub fn push(&mut self, out: &mut Vec<u8>, b: u8) {
        let sent = match b {
            ZDLE | DLE | XON | XOFF | 0x90 | 0x91 | 0x93 => Self::escape(out, b ^ 0x40),
            0x0d | 0x8d if self.last & 0x7f == b'@' => Self::escape(out, b ^ 0x40),
            0x7f if self.escctl => Self::escape(out, ZRUB0),
            0xff if self.escctl => Self::escape(out, ZRUB1),
            _ if self.escctl && b & 0x60 == 0 => Self::escape(out, b ^ 0x40),
            _ => {
                out.push(b);
                b
            }
        };
        self.last = sent;
    }

    fn escape(out: &mut Vec<u8>, escaped: u8) -> u8 {
        out.push(ZDLE);
        out.push(escaped);
        escaped
    }

    /// Hex header: `**ZDLE B`, 14 lowercase hex digits, CR LF, XON (not after
    /// ZACK and ZFIN).
    pub fn hex_header(&mut self, out: &mut Vec<u8>, h: Header) {
        out.extend_from_slice(&[ZPAD, ZPAD, ZDLE, ZHEX]);
        let crc = crc16(&h.bytes());
        for b in h.bytes().into_iter().chain(crc.to_be_bytes()) {
            out.extend_from_slice(&[hex_digit(b >> 4), hex_digit(b & 15)]);
        }
        out.extend_from_slice(&[0x0d, 0x8a]);
        if !matches!(h.kind, ZACK | ZFIN) {
            out.push(XON);
        }
        self.last = 0;
    }

    /// Binary header with a CRC-16 (`ZBIN`) or CRC-32 (`ZBIN32`).
    pub fn bin_header(&mut self, out: &mut Vec<u8>, h: Header, wide: bool) {
        out.extend_from_slice(&[ZPAD, ZDLE, if wide { ZBIN32 } else { ZBIN }]);
        let mut crc = Crc::new(wide);
        for b in h.bytes() {
            crc.update(b);
            self.push(out, b);
        }
        self.push_crc(out, &crc);
    }

    /// Data subpacket: escaped bytes, `ZDLE end`, escaped CRC over data and
    /// `end`. ZCRCW is followed by XON.
    pub fn subpacket(&mut self, out: &mut Vec<u8>, data: &[u8], end: u8, wide: bool) {
        let mut crc = Crc::new(wide);
        for &b in data {
            crc.update(b);
            self.push(out, b);
        }
        crc.update(end);
        out.extend_from_slice(&[ZDLE, end]);
        self.last = end;
        self.push_crc(out, &crc);
        if end == ZCRCW {
            out.push(XON);
        }
    }

    fn push_crc(&mut self, out: &mut Vec<u8>, crc: &Crc) {
        let (bytes, len) = crc.wire();
        for &b in &bytes[..len] {
            self.push(out, b);
        }
    }
}

fn hex_digit(n: u8) -> u8 {
    b"0123456789abcdef"[usize::from(n)]
}

fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// What the decoder found in the byte stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Event {
    Header(Header),
    /// A header with a bad CRC or malformed digits.
    BadHeader,
    /// One data subpacket with a good CRC; `end` is its ZCRC* type.
    Data {
        data: Vec<u8>,
        end: u8,
    },
    /// A data subpacket with a bad CRC, a bad escape or too long; the decoder
    /// went back to hunting for a header.
    BadData,
    /// Five consecutive CANs: the peer aborts.
    Cancel,
}

#[derive(Clone, Copy)]
enum State {
    /// Hunting for ZPAD.
    Idle,
    Pad,
    Zdle,
    Hex,
    /// After the hex digits: skip CR / LF, then deliver the header.
    HexTail(Header),
    Bin {
        wide: bool,
    },
    Data {
        wide: bool,
    },
    /// After the subpacket end: collecting its CRC.
    Crc {
        wide: bool,
        end: u8,
    },
}

pub(crate) enum Unescaped {
    Skip,
    Byte(u8),
    End(u8),
    Bad,
}

/// Incremental parser. After a header that carries data (ZFILE, ZSINIT,
/// ZDATA, ZCOMMAND) it parses subpackets until one ends the frame.
pub(crate) struct Decoder {
    state: State,
    /// A ZDLE was seen in a decoded state.
    esc: bool,
    /// Hex digits or decoded header bytes, or the subpacket data.
    acc: Vec<u8>,
    /// CRC of the data subpacket in progress.
    crc: Crc,
    /// CRC bytes of the subpacket received so far.
    crc_bytes: Vec<u8>,
    cans: u8,
}

impl Decoder {
    pub fn new() -> Self {
        Self {
            state: State::Idle,
            esc: false,
            acc: Vec::new(),
            crc: Crc::new(false),
            crc_bytes: Vec::new(),
            cans: 0,
        }
    }

    /// Parses `bytes`, appending what completed to `out`. Stops after the
    /// byte that completed something and returns how many bytes were used, so
    /// the caller can tell where a frame ended; call again with the rest. A
    /// byte that only ended a header (not its LF) is left in the rest.
    pub fn push(&mut self, bytes: &[u8], out: &mut Vec<Event>) -> usize {
        let start = out.len();
        for (i, &b) in bytes.iter().enumerate() {
            if b == CAN {
                self.cans += 1;
                if self.cans >= 5 {
                    self.cans = 0;
                    self.reset_to_idle();
                    out.push(Event::Cancel);
                    return i + 1;
                }
            } else {
                self.cans = 0;
            }
            while !self.step(b, out) {
                if out.len() > start {
                    // The byte follows the finished frame; it is looked at again.
                    if b == CAN {
                        self.cans -= 1;
                    }
                    return i;
                }
            }
            if out.len() > start {
                return i + 1;
            }
        }
        bytes.len()
    }

    fn reset_to_idle(&mut self) {
        self.state = State::Idle;
        self.esc = false;
        self.acc.clear();
        self.crc_bytes.clear();
    }

    pub(crate) fn unescape(&mut self, b: u8) -> Unescaped {
        if self.esc {
            self.esc = false;
            return match b {
                ZCRCE..=ZCRCW => Unescaped::End(b),
                ZRUB0 => Unescaped::Byte(0x7f),
                ZRUB1 => Unescaped::Byte(0xff),
                _ if b & 0x60 == 0x40 => Unescaped::Byte(b ^ 0x40),
                _ => Unescaped::Bad,
            };
        }
        match b {
            ZDLE => {
                self.esc = true;
                Unescaped::Skip
            }
            XON | XOFF | 0x91 | 0x93 => Unescaped::Skip,
            _ => Unescaped::Byte(b),
        }
    }

    /// Consumes `b`; false when it must be looked at again in the new state.
    fn step(&mut self, b: u8, out: &mut Vec<Event>) -> bool {
        match self.state {
            State::Idle => {
                if b == ZPAD {
                    self.state = State::Pad;
                }
            }
            State::Pad => match b {
                ZPAD => {}
                ZDLE => self.state = State::Zdle,
                _ => {
                    self.state = State::Idle;
                    return false;
                }
            },
            State::Zdle => {
                self.acc.clear();
                self.state = match b {
                    ZBIN => State::Bin { wide: false },
                    ZBIN32 => State::Bin { wide: true },
                    ZHEX => State::Hex,
                    _ => {
                        self.state = State::Idle;
                        return false;
                    }
                };
            }
            State::Hex => self.hex_digit(b, out),
            State::HexTail(h) => match b {
                0x0d | 0x8d => {}
                _ => {
                    self.deliver(h, false, out);
                    return b == 0x0a || b == 0x8a;
                }
            },
            State::Bin { wide } => self.bin_byte(b, wide, out),
            State::Data { wide } => self.data_byte(b, wide, out),
            State::Crc { wide, end } => self.crc_byte(b, wide, end, out),
        }
        true
    }

    fn hex_digit(&mut self, b: u8, out: &mut Vec<Event>) {
        let Some(v) = hex_value(b) else {
            self.reset_to_idle();
            out.push(Event::BadHeader);
            return;
        };
        self.acc.push(v);
        if self.acc.len() < 14 {
            return;
        }
        let raw: Vec<u8> = self.acc.chunks(2).map(|p| p[0] << 4 | p[1]).collect();
        self.acc.clear();
        if crc16(&raw[..5]).to_be_bytes() == [raw[5], raw[6]] {
            let header = Header {
                kind: raw[0],
                data: [raw[1], raw[2], raw[3], raw[4]],
            };
            self.state = State::HexTail(header);
        } else {
            self.reset_to_idle();
            out.push(Event::BadHeader);
        }
    }

    fn bin_byte(&mut self, b: u8, wide: bool, out: &mut Vec<Event>) {
        match self.unescape(b) {
            Unescaped::Skip => {}
            Unescaped::Byte(v) => {
                self.acc.push(v);
                let want = 5 + if wide { 4 } else { 2 };
                if self.acc.len() == want {
                    self.finish_bin(wide, out);
                }
            }
            Unescaped::End(_) | Unescaped::Bad => {
                self.reset_to_idle();
                out.push(Event::BadHeader);
            }
        }
    }

    fn finish_bin(&mut self, wide: bool, out: &mut Vec<Event>) {
        let mut crc = Crc::new(wide);
        self.acc[..5].iter().for_each(|&b| crc.update(b));
        let header = Header {
            kind: self.acc[0],
            data: [self.acc[1], self.acc[2], self.acc[3], self.acc[4]],
        };
        let good = crc.matches(&self.acc[5..]);
        self.reset_to_idle();
        if good {
            self.deliver(header, wide, out);
        } else {
            out.push(Event::BadHeader);
        }
    }

    /// Hands a good header out and, if subpackets follow, starts parsing them.
    fn deliver(&mut self, h: Header, wide: bool, out: &mut Vec<Event>) {
        self.reset_to_idle();
        out.push(Event::Header(h));
        if h.carries_data() {
            self.start_data(wide);
        }
    }

    fn start_data(&mut self, wide: bool) {
        self.state = State::Data { wide };
        self.crc = Crc::new(wide);
        self.acc.clear();
    }

    fn data_byte(&mut self, b: u8, wide: bool, out: &mut Vec<Event>) {
        match self.unescape(b) {
            Unescaped::Skip => {}
            Unescaped::Byte(v) => {
                if self.acc.len() >= MAX_SUBPACKET {
                    self.reset_to_idle();
                    out.push(Event::BadData);
                    return;
                }
                self.crc.update(v);
                self.acc.push(v);
            }
            Unescaped::End(end) => {
                self.crc.update(end);
                self.crc_bytes.clear();
                self.state = State::Crc { wide, end };
            }
            Unescaped::Bad => {
                self.reset_to_idle();
                out.push(Event::BadData);
            }
        }
    }

    fn crc_byte(&mut self, b: u8, wide: bool, end: u8, out: &mut Vec<Event>) {
        match self.unescape(b) {
            Unescaped::Skip => {}
            Unescaped::Byte(v) => {
                self.crc_bytes.push(v);
                if self.crc_bytes.len() == if wide { 4 } else { 2 } {
                    self.finish_data(wide, end, out);
                }
            }
            Unescaped::End(_) | Unescaped::Bad => {
                self.reset_to_idle();
                out.push(Event::BadData);
            }
        }
    }

    fn finish_data(&mut self, wide: bool, end: u8, out: &mut Vec<Event>) {
        if !self.crc.matches(&self.crc_bytes) {
            self.reset_to_idle();
            out.push(Event::BadData);
            return;
        }
        let data = std::mem::take(&mut self.acc);
        if matches!(end, ZCRCG | ZCRCQ) {
            self.start_data(wide);
        } else {
            self.reset_to_idle();
        }
        out.push(Event::Data { data, end });
    }
}
