//! The receiving XMODEM / XMODEM-1K / YMODEM engines on arbitrary bytes. They
//! must not panic, and whatever they write stays inside the receive
//! directory.

#![no_main]

#[path = "../common/transfer.rs"]
mod transfer;

use libfuzzer_sys::fuzz_target;
use rs_term_core::Protocol;

fuzz_target!(|data: &[u8]| {
    // The first byte picks the protocol.
    let Some((&pick, bytes)) = data.split_first() else {
        return;
    };
    let protocol = match pick % 3 {
        0 => Protocol::Xmodem,
        1 => Protocol::Xmodem1k,
        _ => Protocol::Ymodem,
    };
    transfer::receive(protocol, bytes);
});
