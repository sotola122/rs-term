//! Conformance with the Lean model of ZDLE escaping (`formal/Formal/Zdle.lean`).
//! `formal/vectors/zdle.json` holds what the Lean definitions compute; the
//! model proves that its decoder inverts its encoder and that the encoder
//! escapes exactly the bytes a line could mangle. These tests pin `Encoder`
//! and `Decoder` to the model byte for byte.

use super::frame::{crc16, Decoder, Encoder, Event, Header, Unescaped, ZCRCE, ZDATA, ZDLE};
use crate::lean_json::{load, Json};

/// An encoder whose last byte sent is `last` (0 for a new one). `last` is
/// private; a byte that goes out as itself sets it.
fn encoder(escctl: bool, last: u8) -> Encoder {
    let mut encoder = Encoder::new(escctl);
    if last != 0 {
        let mut out = Vec::new();
        encoder.push(&mut out, last);
        assert_eq!(out, [last], "{last:#04x} must go out as itself");
    }
    encoder
}

fn escape_vectors() -> Vec<Json> {
    load("zdle.json").get("escape").arr().to_vec()
}

#[test]
fn the_encoder_escapes_like_the_lean_model() {
    let vectors = escape_vectors();
    assert!(vectors.len() > 6 * 256, "every byte under every option set");
    for v in &vectors {
        let (escctl, last) = (v.get("escctl").bool(), v.get("last").byte());
        let input = v.get("input").bytes();
        let mut enc = encoder(escctl, last);
        let mut out = Vec::new();
        for &b in &input {
            enc.push(&mut out, b);
        }
        assert_eq!(
            out,
            v.get("output").bytes(),
            "escctl {escctl}, last {last:#04x}, input {input:02x?}"
        );
    }
}

/// What `Decoder::unescape` did to `byte`, and whether an escape is pending
/// afterwards (seen through how it takes `A` next).
fn unescape(esc: bool, byte: u8) -> (Unescaped, bool) {
    let mut decoder = Decoder::new();
    if esc {
        assert!(matches!(decoder.unescape(ZDLE), Unescaped::Skip));
    }
    let got = decoder.unescape(byte);
    let next_esc = match decoder.unescape(b'A') {
        Unescaped::Byte(0x01) => true,
        Unescaped::Byte(b'A') => false,
        _ => unreachable!("`A` is data, escaped or not"),
    };
    (got, next_esc)
}

#[test]
fn the_decoder_unescapes_like_the_lean_model() {
    let vectors = load("zdle.json").get("unescape").arr().to_vec();
    assert_eq!(vectors.len(), 2 * 256);
    for v in &vectors {
        let (esc, byte) = (v.get("esc").bool(), v.get("byte").byte());
        let (got, next_esc) = unescape(esc, byte);
        let value = v.get("value").opt().map(Json::byte);
        let same = match (v.get("kind").str(), got) {
            ("skip", Unescaped::Skip) | ("bad", Unescaped::Bad) => value.is_none(),
            ("byte", Unescaped::Byte(b)) | ("end", Unescaped::End(b)) => value == Some(b),
            _ => false,
        };
        assert!(same, "esc {esc}, byte {byte:#04x}: expected {v:?}");
        assert_eq!(
            next_esc,
            v.get("next_esc").bool(),
            "esc {esc}, byte {byte:#04x}"
        );
    }
}

/// The wire bytes the model escaped, sent as one ZDATA subpacket, decode to
/// the input: the decoder inverts the model's encoder.
#[test]
fn the_decoder_reads_back_what_the_lean_model_escaped() {
    for v in &escape_vectors() {
        let escctl = v.get("escctl").bool();
        let input = v.get("input").bytes();
        let header = Header::pos(ZDATA, 0);
        let mut enc = Encoder::new(escctl);
        let mut wire = Vec::new();
        enc.bin_header(&mut wire, header, false);
        wire.extend(v.get("output").bytes());
        wire.extend([ZDLE, ZCRCE]);
        let mut covered = input.clone();
        covered.push(ZCRCE);
        for b in crc16(&covered).to_be_bytes() {
            enc.push(&mut wire, b);
        }
        let mut decoder = Decoder::new();
        let mut events = Vec::new();
        let mut rest = &wire[..];
        while !rest.is_empty() {
            let used = decoder.push(rest, &mut events);
            assert!(used > 0, "the decoder stalled on {rest:02x?}");
            rest = &rest[used..];
        }
        assert_eq!(
            events,
            [
                Event::Header(header),
                Event::Data {
                    data: input.clone(),
                    end: ZCRCE
                }
            ],
            "escctl {escctl}, input {input:02x?}"
        );
    }
}
