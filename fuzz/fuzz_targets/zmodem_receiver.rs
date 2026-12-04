//! The receiving ZMODEM engine on arbitrary bytes. It must not panic, and
//! whatever it writes stays flat inside the receive directory.

#![no_main]

#[path = "../common/transfer.rs"]
mod transfer;

use libfuzzer_sys::fuzz_target;
use rs_term_core::Protocol;

fuzz_target!(|data: &[u8]| transfer::receive(Protocol::Zmodem, data));
