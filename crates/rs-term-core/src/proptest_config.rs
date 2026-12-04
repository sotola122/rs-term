//! Settings and helpers shared by the property tests (`proptests.rs` files).
//!
//! Every property runs 64 cases by default so `cargo test` stays fast; set
//! `PROPTEST_CASES` to run more (and see `rng_seed` for the seed). Failure
//! persistence is off instead of committing `proptest-regressions/` files: CI
//! checkouts are fresh, a failing case is printed shrunk in the log, and a
//! bug worth keeping becomes a plain unit test next to the fix.

use proptest::strategy::Strategy;
use proptest::test_runner::{Config, RngSeed};

/// The seed of the random number generator. A fixed one by default, so a
/// test run is the same every time and a collision that no check can catch
/// (a damaged XMODEM block whose CRC-16 comes out right, about 1 in 65536)
/// cannot fail a build by luck. `PROPTEST_RNG_SEED` takes an integer, or
/// `random` for a new seed on every run (the scheduled deep run).
fn rng_seed() -> RngSeed {
    match std::env::var("PROPTEST_RNG_SEED").ok().as_deref() {
        Some("random") => RngSeed::Random,
        Some(text) => text
            .parse()
            .map(RngSeed::Fixed)
            .unwrap_or_else(|_| panic!("PROPTEST_RNG_SEED must be an integer or `random`: {text}")),
        None => RngSeed::Fixed(DEFAULT_RNG_SEED),
    }
}

const DEFAULT_RNG_SEED: u64 = 0x5EED_5EED;

pub(crate) fn config() -> Config {
    let number = |name: &str, default: u32| {
        std::env::var(name)
            .ok()
            .and_then(|text| text.parse().ok())
            .unwrap_or(default)
    };
    Config {
        cases: number("PROPTEST_CASES", 64),
        failure_persistence: None,
        rng_seed: rng_seed(),
        max_shrink_iters: number("PROPTEST_MAX_SHRINK_ITERS", 2048),
        ..Config::default()
    }
}

/// `data` cut at the positions `cuts` (each taken modulo `data.len() + 1`,
/// in any order), so a strategy can produce arbitrary chunkings of a stream.
/// The chunks, concatenated, are always `data`; some may be empty.
pub(crate) fn split<'a, T>(data: &'a [T], cuts: &[usize]) -> Vec<&'a [T]> {
    let mut points: Vec<usize> = cuts.iter().map(|cut| cut % (data.len() + 1)).collect();
    points.sort_unstable();
    let mut chunks = Vec::with_capacity(points.len() + 1);
    let mut start = 0;
    for point in points {
        chunks.push(&data[start..point]);
        start = point;
    }
    chunks.push(&data[start..]);
    chunks
}

/// A scratch directory removed on drop; unique per process, test and call.
pub(crate) struct TempDir(std::path::PathBuf);

impl TempDir {
    pub(crate) fn new() -> Self {
        use std::sync::atomic::{AtomicU32, Ordering};
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("rs-term-prop-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&path).expect("temp dir");
        Self(path)
    }

    pub(crate) fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Bytes a device could send a terminal: text in several scripts (also as
/// Shift_JIS lead and trail bytes), C0 controls, CSI / OSC / DCS and plain
/// escape sequences with awkward parameters, and plain noise.
pub(crate) fn terminal_stream() -> impl Strategy<Value = Vec<u8>> {
    use proptest::prelude::*;

    fn text() -> impl Strategy<Value = Vec<u8>> {
        prop::sample::select(vec![
            "hello",
            "needle",
            "あいう日本語",
            "ｱｲｳ",
            "αβγ○△",
            "e\u{301}",
            "😀",
            "a\u{200d}b",
            "\t",
            "  ",
        ])
        .prop_map(|text| text.as_bytes().to_vec())
    }

    fn csi() -> impl Strategy<Value = Vec<u8>> {
        let param = prop_oneof![
            4 => (0u32..300).prop_map(|n| n.to_string()),
            1 => Just(String::new()),
            1 => Just("999999999".to_string()),
            1 => Just("4294967296".to_string()),
            1 => Just("18446744073709551616".to_string()),
            1 => Just("1049".to_string()),
            1 => Just("1000".to_string()),
            1 => Just("1006".to_string()),
            1 => Just("25".to_string()),
        ];
        (
            prop::sample::select(vec!["", "?", ">", "<", "=", "!"]),
            prop::collection::vec(param, 0..5),
            prop::sample::select(vec![";", ":"]),
            prop::sample::select(vec!["", " ", "$", "!", "\""]),
            0x40u8..=0x7E,
        )
            .prop_map(|(lead, params, sep, middle, last)| {
                let mut out = format!("\x1b[{lead}{}{middle}", params.join(sep)).into_bytes();
                out.push(last);
                out
            })
    }

    fn osc() -> impl Strategy<Value = Vec<u8>> {
        (
            prop::sample::select(vec![
                "0", "1", "2", "4", "7", "8", "10", "11", "12", "52", "104", "110", "111", "112",
                "133", "999", "",
            ]),
            prop::sample::select(vec![
                "title",
                "?",
                "1;?",
                "c;?",
                "c;SGVsbG8=",
                "c;!!",
                "rgb:ff/00/00",
                "#ff0000",
                "1;rgb:00/00/00;2;?",
                ";",
                "",
            ]),
            prop::sample::select(vec!["\x07", "\x1b\\", "\u{9c}"]),
        )
            .prop_map(|(number, body, end)| format!("\x1b]{number};{body}{end}").into_bytes())
    }

    fn escape() -> impl Strategy<Value = Vec<u8>> {
        prop_oneof![
            (0x30u8..=0x7E).prop_map(|byte| vec![0x1B, byte]),
            (
                prop::sample::select(vec![b'(', b')', b'*', b'+', b'#', b'%', b' ']),
                any::<u8>()
            )
                .prop_map(|(a, b)| vec![0x1B, a, b]),
            "[ -~]{0,8}".prop_map(|body| format!("\x1bP{body}\x1b\\").into_bytes()),
            Just(vec![0x1B]),
        ]
    }

    let piece = prop_oneof![
        4 => text(),
        3 => csi(),
        1 => osc(),
        2 => escape(),
        2 => prop::collection::vec(0u8..0x20, 1..4),
        2 => prop::collection::vec(any::<u8>(), 1..6),
        1 => prop::collection::vec(prop::sample::select(vec![b'\r', b'\n', 0x82, 0xA0, 0x81, 0xE0]), 1..6),
    ];
    prop::collection::vec(piece, 0..24).prop_map(|pieces| pieces.concat())
}
