//! The XMODEM / YMODEM wire format shared by the sender and the receiver:
//! control bytes, checksums, blocks and the timing rules.

use std::time::Duration;

pub(crate) const SOH: u8 = 0x01;
pub(super) const STX: u8 = 0x02;
pub(super) const EOT: u8 = 0x04;
pub(super) const BS: u8 = 0x08;
pub(super) const ACK: u8 = 0x06;
pub(super) const NAK: u8 = 0x15;
pub(super) const CAN: u8 = 0x18;
pub(crate) const SUB: u8 = 0x1A;
/// What a receiver sends to ask for CRC blocks.
pub(super) const CRC_REQUEST: u8 = b'C';

pub(crate) const SHORT_BLOCK: usize = 128;
pub(super) const LONG_BLOCK: usize = 1024;

/// Wait for a block, an answer or the next byte of a block.
pub(super) const BLOCK_TIMEOUT: Duration = Duration::from_secs(10);
/// A receiver waits a little longer than a sender does before it asks for
/// a block again: when both give up at the same moment the block comes
/// twice, and the sender takes the second ACK for the next block.
pub(super) const IDLE_TIMEOUT: Duration = Duration::from_secs(12);
/// Wait for the other side to start (or to ask for the next file).
pub(super) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(60);
/// A receiver repeats its start character this often.
pub(super) const START_INTERVAL: Duration = Duration::from_secs(3);
/// A block that stops this long before it is complete was truncated.
pub(super) const QUIET: Duration = Duration::from_secs(1);
/// A block is sent or asked for again this many times, then the transfer
/// fails.
pub(super) const MAX_RETRIES: u32 = 10;
/// A receiver asks for CRC this many times before it falls back to the
/// checksum.
pub(super) const CRC_TRIES: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Flavor {
    Xmodem,
    Xmodem1k,
    Ymodem,
}

/// CRC-16/XMODEM (polynomial 0x1021, start 0).
pub(crate) fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &byte in data {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

pub(crate) fn checksum(data: &[u8]) -> u8 {
    data.iter().fold(0u8, |sum, &byte| sum.wrapping_add(byte))
}

/// One block on the wire. `data` is 128 or 1024 bytes.
pub(crate) fn encode(number: u8, data: &[u8], crc: bool) -> Vec<u8> {
    let mut block = Vec::with_capacity(data.len() + 5);
    block.push(if data.len() > SHORT_BLOCK { STX } else { SOH });
    block.push(number);
    block.push(!number);
    block.extend_from_slice(data);
    if crc {
        block.extend_from_slice(&crc16(data).to_be_bytes());
    } else {
        block.push(checksum(data));
    }
    block
}

/// What a sender does to stop the other side: eight CAN, then backspaces to
/// erase what a terminal echoes of them.
pub(super) fn cancel_sequence() -> Vec<u8> {
    let mut bytes = vec![CAN; 8];
    bytes.extend([BS; 8]);
    bytes
}

/// Two CAN in a row from the other side end a transfer.
#[derive(Debug, Default)]
pub(super) struct CanCounter(u8);

impl CanCounter {
    /// True when `byte` is the second CAN in a row.
    pub(super) fn push(&mut self, byte: u8) -> bool {
        if byte == CAN {
            self.0 += 1;
        } else {
            self.0 = 0;
        }
        self.0 >= 2
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Block {
    pub(crate) number: u8,
    pub(crate) data: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Parsed {
    /// The block is not complete yet.
    More,
    /// A whole block arrived and does not check out.
    Bad,
    Good(Block),
}

/// Bytes in the block that starts with `first` (SOH or STX), check bytes
/// included.
pub(super) fn block_len(first: u8, crc: bool) -> usize {
    let size = if first == SOH {
        SHORT_BLOCK
    } else {
        LONG_BLOCK
    };
    3 + size + if crc { 2 } else { 1 }
}

/// Reads the block that `bytes` holds from its first byte (SOH or STX). The
/// caller feeds byte by byte, so a complete block is all of `bytes`.
pub(crate) fn parse(bytes: &[u8], crc: bool) -> Parsed {
    let size = match bytes.first() {
        Some(&SOH) => SHORT_BLOCK,
        Some(&STX) => LONG_BLOCK,
        _ => return Parsed::Bad,
    };
    let tail = if crc { 2 } else { 1 };
    if bytes.len() < 3 + size + tail {
        return Parsed::More;
    }
    let (number, complement) = (bytes[1], bytes[2]);
    let data = &bytes[3..3 + size];
    let check = &bytes[3 + size..];
    let sound = number == !complement
        && if crc {
            check == crc16(data).to_be_bytes()
        } else {
            check == [checksum(data)]
        };
    if sound {
        Parsed::Good(Block {
            number,
            data: data.to_vec(),
        })
    } else {
        Parsed::Bad
    }
}
