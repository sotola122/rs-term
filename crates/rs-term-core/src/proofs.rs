//! Kani proof harnesses (`cargo kani -p rs-term-core`). Each one checks the
//! real code for every input inside its bounds, not a sample of them.
//!
//! Inputs are bounded (a few bytes, `kani::unwind`) so each harness stays in
//! the range of seconds to a couple of minutes. Pure functions are called
//! directly; nothing here opens a port or touches the screen.
//!
//! Not proved here, and why:
//! - Arrow, Home, End, Insert, Delete, PageUp, PageDown, function and
//!   modified-key sequences (application cursor mode): they are built with
//!   `format!`, and `core::fmt` makes the solver run past 10 minutes even for
//!   one concrete key. Covered by the unit tests.
//! - XMODEM blocks with a CRC: a bitwise CRC-16 over 128 bytes takes over 3
//!   minutes. The CRC (`crc16_*`) and the checksum framing are proved
//!   separately.
//! - Receive newline over 4 bytes, and `cr` mode (a plain copy): 2 bytes is
//!   the most that fits in memory and 2 minutes.
//! - Send backlog accounting (`WorkerHandle`): it sits on a channel, a thread
//!   handle and the port, which Kani cannot model. The pure part,
//!   `paced_step_len`, is proved.
//! - Macro arithmetic is proved on `macros::arith`, the function `eval` calls
//!   for `+ - * /` (a `MacroEngine` holds a `HashMap`, whose random seed Kani
//!   cannot run). `i64` multiplication and division are proved for panics and
//!   the error cases only; their values are exact for 32-bit operands only in
//!   the multiplication harness (a 64-bit divider against a 32-bit one does
//!   not finish).

use crate::codec::{NewlineConverter, ReceiveNewline};
use crate::macros::{arith, Arith};
use crate::serial::worker::{paced_step_len, WRITE_CHUNK};
use crate::session::input::ctrl_byte;
use crate::transfer::block::{self, Parsed, SHORT_BLOCK, SOH, SUB};
use crate::transfer::zmodem::frame::{self, Decoder, Encoder, Unescaped, ZDLE};
use crate::{encode_key, line_to_viewport, viewport_to_line, KeyInput, KeypadKey, Modifiers};
use std::time::Duration;

/// `assert_eq!` without the failure message: it formats both sides with
/// `Debug`, and Kani unrolls that formatting code even when the assertion
/// holds, which makes every harness slow.
macro_rules! assert_eq {
    ($left:expr, $right:expr $(,)?) => {
        assert!($left == $right)
    };
}

/// A symbolic byte string of at most `N` bytes.
fn any_bytes<const N: usize>(buf: &mut [u8; N]) -> &[u8] {
    *buf = kani::any();
    let len: usize = kani::any();
    kani::assume(len <= N);
    &buf[..len]
}

// --- CRC ------------------------------------------------------------------

/// CRC-16/XMODEM, one bit at a time.
fn ref_crc16_step(mut crc: u16, byte: u8) -> u16 {
    crc ^= u16::from(byte) << 8;
    for _ in 0..8 {
        crc = if crc & 0x8000 != 0 {
            (crc << 1) ^ 0x1021
        } else {
            crc << 1
        };
    }
    crc
}

/// CRC-32 (IEEE, reflected) without the init and final inversion, one bit at
/// a time.
fn ref_crc32_step(mut crc: u32, byte: u8) -> u32 {
    crc ^= u32::from(byte);
    for _ in 0..8 {
        crc = if crc & 1 != 0 {
            (crc >> 1) ^ 0xEDB8_8320
        } else {
            crc >> 1
        };
    }
    crc
}

/// The ZMODEM table step equals the bitwise step from every state, so every
/// longer input follows by induction.
#[kani::proof]
#[kani::unwind(10)]
fn zmodem_crc16_update_matches_bitwise() {
    let (crc, byte): (u16, u8) = (kani::any(), kani::any());
    assert_eq!(frame::crc16_update(crc, byte), ref_crc16_step(crc, byte));
}

#[kani::proof]
#[kani::unwind(10)]
fn zmodem_crc32_update_matches_bitwise() {
    let (crc, byte): (u32, u8) = (kani::any(), kani::any());
    assert_eq!(frame::crc32_update(crc, byte), ref_crc32_step(crc, byte));
}

/// Both CRC-16 implementations (XMODEM's bitwise loop and ZMODEM's table)
/// agree with the reference on every input of up to 4 bytes.
#[kani::proof]
#[kani::unwind(10)]
fn crc16_implementations_match_reference() {
    let mut buf = [0; 4];
    let data = any_bytes(&mut buf);
    let want = data.iter().fold(0, |crc, &b| ref_crc16_step(crc, b));
    assert_eq!(block::crc16(data), want);
    assert_eq!(frame::crc16(data), want);
}

/// Feeding a CRC-16 in two pieces, split at any point, equals one shot.
#[kani::proof]
#[kani::unwind(10)]
fn crc16_streaming_equals_one_shot() {
    let mut buf = [0; 4];
    let data = any_bytes(&mut buf);
    let split: usize = kani::any();
    kani::assume(split <= data.len());
    let (head, tail) = data.split_at(split);
    let streamed = tail.iter().fold(
        head.iter().fold(0, |crc, &b| frame::crc16_update(crc, b)),
        |crc, &b| frame::crc16_update(crc, b),
    );
    assert_eq!(streamed, frame::crc16(data));
    assert_eq!(streamed, block::crc16(data));
}

/// CRC-32 as ZMODEM runs it (`!0` start, final inversion): the table
/// implementation equals the reference, and a split feed equals one shot.
#[kani::proof]
#[kani::unwind(10)]
fn crc32_matches_reference_and_streams() {
    let mut buf = [0; 4];
    let data = any_bytes(&mut buf);
    let split: usize = kani::any();
    kani::assume(split <= data.len());
    let (head, tail) = data.split_at(split);
    let want = !data.iter().fold(!0, |crc, &b| ref_crc32_step(crc, b));
    let streamed = !tail.iter().fold(
        head.iter().fold(!0, |crc, &b| frame::crc32_update(crc, b)),
        |crc, &b| frame::crc32_update(crc, b),
    );
    let one_shot = !data.iter().fold(!0, |crc, &b| frame::crc32_update(crc, b));
    assert_eq!(one_shot, want);
    assert_eq!(streamed, want);
}

// --- XMODEM blocks --------------------------------------------------------

/// The 8-bit XMODEM checksum is the byte sum modulo 256.
#[kani::proof]
#[kani::unwind(10)]
fn xmodem_checksum_is_sum_mod_256() {
    let mut buf = [0; 8];
    let data = any_bytes(&mut buf);
    let sum: u32 = data.iter().map(|&b| u32::from(b)).sum();
    assert_eq!(u32::from(block::checksum(data)), sum % 256);
}

/// A 128-byte block: SUB padding (constant, so the solver folds it away) and
/// 4 symbolic bytes at the end. It encodes, then parses back to the same
/// number and content. Checksum blocks only: the CRC variant (a bitwise CRC-16
/// over 128 bytes, twice) takes over 3 minutes, and the CRC itself is proved
/// separately (`crc16_*`).
fn symbolic_block_data() -> [u8; SHORT_BLOCK] {
    let mut data = [SUB; SHORT_BLOCK];
    let tail: [u8; 4] = kani::any();
    data[SHORT_BLOCK - 4..].copy_from_slice(&tail);
    data
}

#[kani::proof]
#[kani::unwind(130)]
fn xmodem_block_round_trips() {
    let number: u8 = kani::any();
    let crc = false;
    let data = symbolic_block_data();
    let wire = block::encode(number, &data, crc);
    assert_eq!(wire.len(), 3 + SHORT_BLOCK + if crc { 2 } else { 1 });
    assert_eq!(wire[0], SOH);
    match block::parse(&wire, crc) {
        Parsed::Good(good) => {
            assert!(good.number == number && good.data.len() == SHORT_BLOCK);
            for i in 0..SHORT_BLOCK {
                assert!(good.data[i] == data[i]);
            }
        }
        _ => panic!("a block that was just encoded does not parse"),
    }
}

/// A whole block with a symbolic number, complement and check is accepted
/// only when the complement and the check really belong to the content.
#[kani::proof]
#[kani::unwind(130)]
fn xmodem_parse_accepts_only_sound_blocks() {
    let crc = false;
    let data = symbolic_block_data();
    let (number, complement): (u8, u8) = (kani::any(), kani::any());
    let check: [u8; 2] = kani::any();
    let mut wire = vec![SOH, number, complement];
    wire.extend_from_slice(&data);
    if crc {
        wire.extend_from_slice(&check);
    } else {
        wire.push(check[0]);
    }
    match block::parse(&wire, crc) {
        Parsed::Good(good) => {
            assert_eq!(complement, !number);
            assert_eq!(good.number, number);
            assert!(good.data.len() == SHORT_BLOCK);
            for i in 0..SHORT_BLOCK {
                assert!(good.data[i] == data[i]);
            }
            if crc {
                assert_eq!(check, block::crc16(&data).to_be_bytes());
            } else {
                assert_eq!(check[0], block::checksum(&data));
            }
        }
        Parsed::Bad => {}
        Parsed::More => panic!("a whole block is never incomplete"),
    }
}

/// `parse` never panics on a header (the first five bytes of any block, or
/// any prefix of them), and a prefix is never a whole block.
#[kani::proof]
#[kani::unwind(10)]
fn xmodem_parse_never_panics_on_a_header() {
    let mut buf = [0; 5];
    let bytes = any_bytes(&mut buf);
    let crc: bool = kani::any();
    match block::parse(bytes, crc) {
        Parsed::Good(_) => panic!("5 bytes are not a whole block"),
        Parsed::More | Parsed::Bad => {}
    }
}

// --- ZMODEM ZDLE escaping -------------------------------------------------

/// Pushes `b` through the encoder (escape options `escctl`, and whatever
/// byte `prefix` left as the last byte on the wire for the `@` CR rule),
/// then decodes the wire bytes. The decoded bytes are the originals, and no
/// byte the line could mangle appears raw.
#[kani::proof]
#[kani::unwind(6)]
fn zdle_escape_round_trips() {
    let escctl: bool = kani::any();
    let prefix: u8 = kani::any();
    let b: u8 = kani::any();
    let mut encoder = Encoder::new(escctl);
    let mut wire = Vec::new();
    encoder.push(&mut wire, prefix);
    let start = wire.len();
    encoder.push(&mut wire, b);
    let after_at = start > 0 && wire[start - 1] & 0x7f == b'@';

    let mut decoder = Decoder::new();
    let mut decoded = Vec::new();
    for &w in &wire {
        match decoder.unescape(w) {
            Unescaped::Skip => {}
            Unescaped::Byte(v) => decoded.push(v),
            Unescaped::End(_) | Unescaped::Bad => panic!("the decoder rejects what was escaped"),
        }
    }
    assert_eq!(decoded, [prefix, b]);

    // Raw bytes: everything that is not a ZDLE and the byte it escapes.
    let mut i = 0;
    while i < wire.len() {
        if wire[i] == ZDLE {
            i += 2;
            continue;
        }
        let raw = wire[i];
        // DLE, XON, XOFF and their high-bit forms.
        assert!(!matches!(raw, 0x10 | 0x11 | 0x13 | 0x90 | 0x91 | 0x93));
        if escctl {
            assert!(raw & 0x60 != 0 && raw != 0x7f && raw != 0xff);
        }
        if i >= start && after_at {
            assert!(raw != 0x0d && raw != 0x8d);
        }
        i += 1;
    }
    // An escape is always `ZDLE` plus one byte.
    assert!(i == wire.len());
}

// --- Keys -----------------------------------------------------------------

fn any_mods() -> Modifiers {
    Modifiers {
        shift: kani::any(),
        alt: kani::any(),
        ctrl: kani::any(),
    }
}

fn any_keypad() -> KeypadKey {
    match kani::any::<u8>() % 7 {
        0 => KeypadKey::Digit(kani::any()),
        1 => KeypadKey::Decimal,
        2 => KeypadKey::Plus,
        3 => KeypadKey::Minus,
        4 => KeypadKey::Multiply,
        5 => KeypadKey::Divide,
        _ => KeypadKey::Enter,
    }
}

/// `Ctrl+<char>` is a C0 byte or DEL, never panics, and the letters map to
/// 1 to 26.
#[kani::proof]
fn ctrl_byte_never_panics() {
    let ch: char = kani::any();
    if let Some(byte) = ctrl_byte(ch) {
        assert!(byte <= 0x1f || byte == 0x7f);
    }
    if ch.is_ascii_alphabetic() {
        assert_eq!(
            ctrl_byte(ch),
            Some(ch.to_ascii_lowercase() as u8 - b'a' + 1)
        );
    }
}

// `encode_key` for the keys with a fixed byte string or a control code, one
// harness per key kind (so the solver sees a concrete key) with the modifiers
// and the application cursor flag symbolic. It never panics. The arrow, Home,
// End, Insert, Delete, PageUp, PageDown and function keys are not proved here:
// their sequences are built with `format!`, which core::fmt makes intractable
// for the solver (a run of `encode_key(&KeyInput::Home, false)` alone did not
// finish in 10 minutes). The unit and property tests cover them.

macro_rules! encode_key_never_panics {
    ($($name:ident: $key:expr),* $(,)?) => {$(
        #[kani::proof]
        #[kani::unwind(4)]
        fn $name() {
            let app_cursor: bool = kani::any();
            let _ = encode_key(&$key, app_cursor);
            let held = KeyInput::Modified {
                mods: any_mods(),
                key: Box::new($key),
            };
            let _ = encode_key(&held, app_cursor);
        }
    )*};
}

encode_key_never_panics! {
    encode_key_enter: KeyInput::Enter,
    encode_key_backspace: KeyInput::Backspace,
    encode_key_tab: KeyInput::Tab,
    encode_key_back_tab: KeyInput::BackTab,
    encode_key_escape: KeyInput::Escape,
    encode_key_char: KeyInput::Char(kani::any()),
    encode_key_alt_char: KeyInput::Alt(kani::any()),
    encode_key_keypad: KeyInput::Keypad(any_keypad()),
}

/// `Ctrl+<char>` through `encode_key` (alone or under modifiers) never
/// panics, and fails exactly when the character has no control code.
#[kani::proof]
#[kani::unwind(4)]
fn encode_key_ctrl_matches_ctrl_byte() {
    let ch: char = kani::any();
    let held = KeyInput::Modified {
        mods: any_mods(),
        key: Box::new(KeyInput::Ctrl(ch)),
    };
    let _ = encode_key(&held, kani::any());
    match (encode_key(&KeyInput::Ctrl(ch), kani::any()), ctrl_byte(ch)) {
        (Ok(bytes), Some(byte)) => {
            assert!(bytes.len() == 1 && bytes[0] == byte);
        }
        (Err(_), None) => {}
        _ => panic!("Ctrl and ctrl_byte disagree"),
    }
}

// --- Viewport rows --------------------------------------------------------

/// Largest values the screen can have: 65535 rows, and a scrollback far
/// beyond anything configurable.
const MAX_ROWS: usize = u16::MAX as usize;
const MAX_OFFSET: usize = 1 << 28;

/// A viewport row maps to a screen line and back to the same (clamped) row,
/// and neither direction overflows.
#[kani::proof]
fn viewport_rows_and_lines_are_inverse() {
    let (row, rows, offset): (usize, usize, usize) = (kani::any(), kani::any(), kani::any());
    kani::assume(row <= MAX_ROWS && rows <= MAX_ROWS && offset <= MAX_OFFSET);
    let line = viewport_to_line(row, rows, offset);
    assert_eq!(
        line_to_viewport(line, rows, offset),
        Some(row.min(rows.max(1) - 1))
    );
}

/// A line is on the viewport exactly when it is one of its `rows` rows, for
/// any line a scrollback of that size can hold.
#[kani::proof]
fn line_to_viewport_matches_the_visible_range() {
    let (line, rows, offset): (i32, usize, usize) = (kani::any(), kani::any(), kani::any());
    kani::assume(rows <= MAX_ROWS && offset <= MAX_OFFSET);
    kani::assume(line.unsigned_abs() as usize <= MAX_OFFSET + MAX_ROWS);
    let shown = i64::from(line) + offset as i64;
    match line_to_viewport(line, rows, offset) {
        Some(row) => {
            assert_eq!(row as i64, shown);
            assert!(row < rows.max(1));
        }
        None => {
            assert!(shown < 0 || shown >= rows.max(1) as i64);
        }
    }
}

// --- Receive newline ------------------------------------------------------

const NEWLINE_BYTES: usize = 2;

/// Newline conversion of any 2 bytes (more make the solver run out of
/// memory): never panics; `lf` and `auto` put a CR before every LF, `crlf` an
/// LF after every CR, and the same input fed in two pieces gives the same
/// bytes as one shot (the converter carries what it needs between calls).
fn check_receive_newline(mode: ReceiveNewline) {
    let input: [u8; NEWLINE_BYTES] = kani::any();
    let whole = NewlineConverter::new(mode).push(&input);

    // Fed in two pieces (the one interior split of 2 bytes), the bytes are the
    // same. Byte by byte: Kani is slow at comparing vectors of unknown length.
    {
        let split = 1;
        let mut converter = NewlineConverter::new(mode);
        let mut parts = converter.push(&input[..split]);
        for byte in converter.push(&input[split..]) {
            parts.push(byte);
        }
        assert!(whole.len() == parts.len());
        for i in 0..whole.len() {
            assert!(whole[i] == parts[i]);
        }
    }

    for i in 0..whole.len() {
        match mode {
            ReceiveNewline::CrLf if whole[i] == b'\r' => {
                assert!(i + 1 < whole.len() && whole[i + 1] == b'\n');
            }
            ReceiveNewline::Lf | ReceiveNewline::Auto if whole[i] == b'\n' => {
                assert!(i > 0 && whole[i - 1] == b'\r');
            }
            _ => {}
        }
    }
}

#[kani::proof]
#[kani::unwind(14)]
fn receive_newline_lf() {
    check_receive_newline(ReceiveNewline::Lf);
}

#[kani::proof]
#[kani::unwind(14)]
fn receive_newline_crlf() {
    check_receive_newline(ReceiveNewline::CrLf);
}

#[kani::proof]
#[kani::unwind(14)]
fn receive_newline_auto() {
    check_receive_newline(ReceiveNewline::Auto);
}

// --- Macro arithmetic -----------------------------------------------------

/// `a + b` and `a - b` return the exact result when it fits in 64 bits and
/// an error when it does not; neither panics.
#[kani::proof]
#[kani::unwind(4)]
fn macro_add_and_sub_never_panic() {
    let (a, b): (i64, i64) = (kani::any(), kani::any());
    for (op, exact) in [
        (Arith::Add, i128::from(a) + i128::from(b)),
        (Arith::Sub, i128::from(a) - i128::from(b)),
    ] {
        match arith(op, a, b) {
            Ok(value) => {
                assert_eq!(i128::from(value), exact);
            }
            Err(_) => {
                assert!(i64::try_from(exact).is_err());
            }
        }
    }
}

/// `a * b` never panics for any 64-bit operands, and succeeds whenever both
/// operands fit in 32 bits.
#[kani::proof]
#[kani::unwind(4)]
fn macro_mul_never_panics() {
    let (a, b): (i64, i64) = (kani::any(), kani::any());
    let result = arith(Arith::Mul, a, b);
    if i32::try_from(a).is_ok() && i32::try_from(b).is_ok() {
        assert_eq!(result.ok(), Some(a * b));
    }
}

/// `a / b` never panics for any 64-bit operands: it fails exactly for a zero
/// divisor and for `i64::MIN / -1`.
#[kani::proof]
#[kani::unwind(4)]
fn macro_div_never_panics() {
    let (a, b): (i64, i64) = (kani::any(), kani::any());
    let result = arith(Arith::Div, a, b);
    assert_eq!(result.is_err(), b == 0 || (a == i64::MIN && b == -1));
}

// --- Paced send steps -----------------------------------------------------

/// The byte count of the next paced step makes progress and never runs past
/// the buffer: at least 1 on a non-empty rest, at most what is left and one
/// write chunk, and a line step ends on the end-of-line byte or the chunk.
/// (`pump_paced` slices `bytes[at..at + step]`, and a zero step would spin.)
#[kani::proof]
#[kani::unwind(10)]
fn paced_step_len_progresses_within_the_buffer() {
    let mut buf = [0; 6];
    let rest = any_bytes(&mut buf);
    kani::assume(!rest.is_empty());
    let delay = |on: bool| {
        if on {
            Duration::from_millis(1)
        } else {
            Duration::ZERO
        }
    };
    let (char_on, line_on): (bool, bool) = (kani::any(), kani::any());
    let eol: u8 = kani::any();
    let step = paced_step_len(rest, delay(char_on), delay(line_on), eol);
    assert!(step >= 1 && step <= rest.len());
    if char_on {
        assert_eq!(step, 1);
    } else if !line_on {
        assert_eq!(step, rest.len());
    } else {
        assert!(rest[step - 1] == eol || step == rest.len());
        assert!(!rest[..step - 1].contains(&eol));
    }
}

/// A buffer longer than one write chunk is handed over a chunk at a time.
#[kani::proof]
#[kani::unwind(3)]
fn paced_step_len_caps_at_the_write_chunk() {
    let buf = [0u8; 2 * WRITE_CHUNK];
    let len: usize = kani::any();
    kani::assume(len >= 1 && len <= buf.len());
    let step = paced_step_len(&buf[..len], Duration::ZERO, Duration::ZERO, b'\n');
    assert_eq!(step, len.min(WRITE_CHUNK));
}
