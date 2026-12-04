//! The host terminal rs-term runs in: a pty master whose output is rendered
//! with `vt100`, and keys are written to it.

use std::num::NonZeroU16;
use std::time::{Duration, Instant};

use super::pty::Master;

pub const COLUMNS: u16 = 120;
pub const ROWS: u16 = 30;

/// What crossterm asks a terminal at start-up (keyboard enhancement flags, then
/// primary device attributes). Without an answer it waits two seconds.
const DEVICE_ATTRIBUTES_QUERY: &[u8] = b"\x1b[c";
const DEVICE_ATTRIBUTES_REPLY: &[u8] = b"\x1b[?62;c";

pub struct Screen {
    master: Master,
    parser: vt100::Parser,
    /// The last bytes of the output, to find a query cut in two reads.
    tail: Vec<u8>,
}

impl Screen {
    pub fn new(master: Master) -> Self {
        master.set_window_size(COLUMNS, ROWS);
        let parser = vt100::Parser::new(
            NonZeroU16::new(ROWS).unwrap(),
            NonZeroU16::new(COLUMNS).unwrap(),
            0,
        );
        Self {
            master,
            parser,
            tail: Vec::new(),
        }
    }

    pub fn master(&self) -> &Master {
        &self.master
    }

    /// Takes in what rs-term has written so far (waiting up to `wait` for the
    /// first bytes) and answers its terminal queries. True when output arrived.
    pub fn pump(&mut self, wait: Duration) -> bool {
        let mut bytes = Vec::new();
        if !self.master.read_into(&mut bytes, wait) {
            return false;
        }
        self.parser.process(&bytes);
        self.tail.extend_from_slice(&bytes);
        let queries = self
            .tail
            .windows(DEVICE_ATTRIBUTES_QUERY.len())
            .filter(|window| *window == DEVICE_ATTRIBUTES_QUERY)
            .count();
        for _ in 0..queries {
            self.master.write_all(DEVICE_ATTRIBUTES_REPLY);
        }
        let keep = DEVICE_ATTRIBUTES_QUERY.len() - 1;
        let from = self.tail.len().saturating_sub(keep);
        self.tail.drain(..from);
        true
    }

    /// Types `bytes` as the user would.
    pub fn send(&self, bytes: &[u8]) {
        self.master.write_all(bytes);
    }

    /// The prefix key (Ctrl+A) and then `key`.
    pub fn prefix(&self, key: char) {
        let mut bytes = vec![0x01];
        let mut utf8 = [0u8; 4];
        bytes.extend_from_slice(key.encode_utf8(&mut utf8).as_bytes());
        self.send(&bytes);
    }

    pub fn rows(&self) -> Vec<String> {
        self.parser.screen().rows(0, COLUMNS).collect()
    }

    /// The whole screen, one row per line, trailing blanks cut.
    pub fn text(&self) -> String {
        self.rows()
            .iter()
            .map(|row| row.trim_end())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The bottom row.
    pub fn status(&self) -> String {
        self.rows().pop().unwrap_or_default().trim_end().to_string()
    }

    pub fn contains(&self, text: &str) -> bool {
        self.rows().iter().any(|row| row.contains(text))
    }

    pub fn alternate_screen(&self) -> bool {
        self.parser.screen().alternate_screen()
    }

    pub fn background(&self, row: u16, column: u16) -> Option<vt100::Color> {
        self.parser
            .screen()
            .cell(row, column)
            .map(|cell| cell.bgcolor())
    }

    /// Pumps until `done` holds; fails with the screen after `timeout`.
    pub fn wait_until(&mut self, what: &str, timeout: Duration, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + timeout;
        loop {
            if done(self) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}\n--- screen ---\n{}\n--- end ---",
                self.text()
            );
            self.pump(Duration::from_millis(20));
        }
    }

    /// Pumps for `duration` and fails as soon as `holds` stops being true.
    pub fn stays(&mut self, what: &str, duration: Duration, holds: impl Fn(&Self) -> bool) {
        let end = Instant::now() + duration;
        while Instant::now() < end {
            assert!(
                holds(self),
                "{what} did not hold\n--- screen ---\n{}\n--- end ---",
                self.text()
            );
            self.pump(Duration::from_millis(20));
        }
    }
}
