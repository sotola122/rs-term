//! Entry points for the fuzz targets in `fuzz/` (feature `fuzzing`).
//!
//! Thin wrappers over crate-private parsers. They drive the parser the way
//! the session does and hand back what it produced; the targets check it.

use crate::codec::{self, Codec};
use crate::transfer::zmodem_fuzz_decode;
use crate::SessionEncoding;

fn encoding(shift_jis: bool) -> SessionEncoding {
    if shift_jis {
        SessionEncoding::ShiftJis
    } else {
        SessionEncoding::Utf8
    }
}

/// Feeds `chunks` to the ZMODEM frame decoder, calling it again with the
/// rest of a chunk after each event the way the receiver does. Returns the
/// events in order, as their `Debug` text.
pub fn zmodem_decode<'a>(chunks: impl IntoIterator<Item = &'a [u8]>) -> Vec<String> {
    zmodem_fuzz_decode(chunks)
}

/// Streams `chunks` through the session's byte decoder, then flushes it.
/// Returns the decoded UTF-8 bytes.
pub fn codec_decode<'a>(shift_jis: bool, chunks: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
    let mut codec = Codec::new(encoding(shift_jis));
    let mut out = Vec::new();
    for chunk in chunks {
        out.extend(codec.push(chunk));
    }
    out.extend(codec.reset());
    out
}

/// Encodes `text` for the wire; an unmappable character fails the input.
pub fn codec_encode(shift_jis: bool, text: &str) -> Result<Vec<u8>, char> {
    codec::encode(encoding(shift_jis), text)
}
