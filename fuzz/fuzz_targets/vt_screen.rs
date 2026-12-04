//! A session screen fed arbitrary bytes interleaved with resizes, scrolling,
//! search and selection.
//!
//! Input: `columns rows flags` (sizes count from 1 modulo 120 and 50), then
//! operations. An operation is a selector
//! byte and its arguments: one byte per number (two for lines and columns),
//! and `len bytes` for data. Running out of input ends the run.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rs_term_core::{ScreenSnapshot, Session, SessionConfig, SessionEncoding};

/// The narrowest screen the core builds: a wide character needs two cells, so
/// narrower sizes are raised to this (`MIN_COLUMNS` in `screen.rs`).
const MIN_COLUMNS: usize = 2;

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn byte(&mut self) -> Option<u8> {
        let (&first, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(first)
    }

    fn short(&mut self) -> Option<i16> {
        Some(i16::from_le_bytes([self.byte()?, self.byte()?]))
    }

    /// `len` then that many bytes (fewer at the end of the input).
    fn data(&mut self) -> Option<&'a [u8]> {
        let len = usize::from(self.byte()?).min(self.0.len());
        let (data, rest) = self.0.split_at(len);
        self.0 = rest;
        Some(data)
    }

    fn text(&mut self) -> Option<String> {
        Some(String::from_utf8_lossy(self.data()?).into_owned())
    }
}

fn encoding(shift_jis: bool) -> SessionEncoding {
    if shift_jis {
        SessionEncoding::ShiftJis
    } else {
        SessionEncoding::Utf8
    }
}

fuzz_target!(|data: &[u8]| {
    let mut input = Reader(data);
    let (Some(columns), Some(rows), Some(flags)) = (input.byte(), input.byte(), input.byte())
    else {
        return;
    };
    let mut config = SessionConfig::default();
    // Terminal-sized, so that runs stay fast: 1 to 120 columns, 1 to 50 rows.
    let (columns, rows) = (
        (usize::from(columns) % 120 + 1).max(MIN_COLUMNS),
        usize::from(rows) % 50 + 1,
    );
    config.screen.columns = columns;
    config.screen.rows = rows;
    config.screen.scrollback = 200;
    config.encoding = encoding(flags & 1 == 1);
    let mut session = Session::new(config);
    let (mut columns, mut rows) = (columns, rows);
    let mut snapshot = ScreenSnapshot::default();

    while let Some(op) = input.byte() {
        let done = (|| -> Option<()> {
            match op % 19 {
                0..=5 => session.apply_rx(input.data()?),
                6 => session.apply_rx_remainder(input.data()?),
                7 => {
                    let (c, r) = (usize::from(input.byte()?), usize::from(input.byte()?));
                    (columns, rows) = ((c % 120 + 1).max(MIN_COLUMNS), r % 50 + 1);
                    session.resize(columns, rows);
                }
                8 => session.scroll_lines(i32::from(input.short()?)),
                9 => session.scroll_page(input.byte()? & 1 == 1),
                10 => session.scroll_top(),
                11 => session.scroll_bottom(),
                12 => {
                    let query = input.text()?;
                    // The `re:` prefix makes it a regular expression.
                    let _ = session.search_start(&query);
                }
                13 => {
                    let _ = session.search_step(input.byte()? & 1 == 1);
                }
                14 => match input.byte()? % 3 {
                    0 => session.search_clear(),
                    1 => session.search_refresh(),
                    _ => {
                        let _ = (session.search_status(), session.search_stale());
                    }
                },
                15 => {
                    let (line, column) = (i32::from(input.short()?), input.short()? as u16);
                    session.select_start(line, usize::from(column));
                    let _ = session.selected_text();
                }
                16 => {
                    let (line, column) = (i32::from(input.short()?), input.short()? as u16);
                    session.select_update(line, usize::from(column));
                    let _ = session.selected_text();
                }
                17 => {
                    session.select_clear();
                    session.set_encoding(encoding(input.byte()? & 1 == 1));
                }
                _ => {
                    session.set_rx_tap(true);
                    let _ = session.take_rx_text();
                    session.snapshot_into(&mut snapshot);
                    assert_eq!((snapshot.columns, snapshot.rows), (columns, rows));
                    assert_eq!(snapshot.cells.len(), columns * rows);
                    let viewport = session.viewport();
                    assert_eq!((viewport.columns, viewport.rows), (columns, rows));
                }
            }
            Some(())
        })();
        let _ = (session.modes(), session.take_device_events());
        if done.is_none() {
            break;
        }
    }
    session.snapshot_into(&mut snapshot);
});
