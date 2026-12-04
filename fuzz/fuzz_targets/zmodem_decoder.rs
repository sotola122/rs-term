//! The ZMODEM frame decoder on arbitrary bytes. Splitting the stream into
//! chunks must not change what it finds.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rs_term_core::fuzzing::zmodem_decode;

fuzz_target!(|data: &[u8]| {
    // The first byte picks the chunk size.
    let Some((&size, bytes)) = data.split_first() else {
        return;
    };
    let whole = zmodem_decode([bytes]);
    let chunk = usize::from(size % 64) + 1;
    let chunked = zmodem_decode(bytes.chunks(chunk));
    assert_eq!(whole, chunked, "chunk size {chunk} changed the events");
});
