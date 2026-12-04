//! The session's Shift_JIS decoder (and the UTF-8 pass-through) with
//! arbitrary chunking. Chunking must not change the text, and bytes that
//! come from encoding must survive another decode and encode unchanged (the
//! Shift_JIS mapping is not one to one, so the text itself may differ, for
//! example U+00A5 and U+005C both encode to 0x5C).

#![no_main]

use libfuzzer_sys::fuzz_target;
use rs_term_core::fuzzing::{codec_decode, codec_encode};

fuzz_target!(|data: &[u8]| {
    let Some((&mode, bytes)) = data.split_first() else {
        return;
    };
    let shift_jis = mode & 1 == 1;
    let chunk = usize::from(mode >> 1) % 16 + 1;

    let whole = codec_decode(shift_jis, [bytes]);
    let chunked = codec_decode(shift_jis, bytes.chunks(chunk));
    assert_eq!(whole, chunked, "chunk size {chunk} changed the text");

    if shift_jis {
        let text = String::from_utf8(whole).expect("Shift_JIS decodes to UTF-8");
        if let Ok(wire) = codec_encode(true, &text) {
            let back = String::from_utf8(codec_decode(true, [wire.as_slice()]))
                .expect("Shift_JIS decodes to UTF-8");
            assert_eq!(
                codec_encode(true, &back).as_ref(),
                Ok(&wire),
                "encode, decode and encode again changed the bytes"
            );
        }
    }
});
