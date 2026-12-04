//! Properties of `settings.toml` handling: what `W` saves loads back, the
//! user's comments survive, and no text makes the loader panic or accept an
//! out-of-range number.

use std::fs;

use proptest::prelude::*;

use super::*;
use crate::proptest_config::{config, TempDir};
use crate::theme::theme_names;

fn data_bits() -> impl Strategy<Value = DataBits> {
    prop::sample::select(vec![
        DataBits::Five,
        DataBits::Six,
        DataBits::Seven,
        DataBits::Eight,
    ])
}

fn saved_values() -> impl Strategy<Value = SavedValues> {
    let themes: Vec<&'static str> = theme_names().collect();
    (
        (
            prop::sample::select(themes),
            1u32..=4_000_000,
            data_bits(),
            prop::sample::select(vec![Parity::None, Parity::Odd, Parity::Even]),
            prop::sample::select(vec![StopBits::One, StopBits::Two]),
            prop::sample::select(vec![Flow::None, Flow::XonXoff, Flow::RtsCts]),
        ),
        (
            any::<bool>(),
            any::<bool>(),
            prop::sample::select(vec![SessionEncoding::Utf8, SessionEncoding::ShiftJis]),
            prop::sample::select(vec![
                ReceiveNewline::Cr,
                ReceiveNewline::CrLf,
                ReceiveNewline::Lf,
                ReceiveNewline::Auto,
            ]),
            prop::sample::select(vec![
                TransmitNewline::Cr,
                TransmitNewline::CrLf,
                TransmitNewline::Lf,
            ]),
            any::<bool>(),
        ),
    )
        .prop_map(
            |(
                (palette, baud_rate, data_bits, parity, stop_bits, flow),
                (dtr, rts, encoding, receive, transmit, local_echo),
            )| {
                SavedValues {
                    palette: palette.to_string(),
                    baud_rate,
                    data_bits,
                    parity,
                    stop_bits,
                    flow,
                    dtr,
                    rts,
                    encoding,
                    newline: Newline { receive, transmit },
                    local_echo,
                }
            },
        )
}

/// `#` comment lines: any text without control characters, as TOML allows.
fn comment_block() -> impl Strategy<Value = Vec<String>> {
    prop::collection::vec("#[ -~\t\u{a0}-\u{d7ff}]{0,30}", 0..6)
}

/// What the file held before the save.
#[derive(Debug, Clone)]
enum Before {
    Missing,
    CommentsOnly,
    /// Comments, then settings of the user's own with a trailing comment.
    Settings,
}

fn before() -> impl Strategy<Value = Before> {
    prop::sample::select(vec![
        Before::Missing,
        Before::CommentsOnly,
        Before::Settings,
    ])
}

fn file_text(before: &Before, comments: &[String]) -> Option<String> {
    let block: String = comments.iter().map(|line| format!("{line}\n")).collect();
    match before {
        Before::Missing => None,
        Before::CommentsOnly => Some(block),
        Before::Settings => Some(format!(
            "{block}schema = 1\n\n[serial]\nbaud_rate = 9600 # keep me\n\n[log]\nrotate_keep = 3\n"
        )),
    }
}

fn check_loaded(loaded: &Settings, values: &SavedValues) -> Result<(), TestCaseError> {
    prop_assert_eq!(&loaded.terminal.palette, &values.palette);
    prop_assert_eq!(loaded.serial.baud_rate, values.baud_rate);
    prop_assert_eq!(loaded.serial.data_bits, values.data_bits);
    prop_assert_eq!(loaded.serial.parity, values.parity);
    prop_assert_eq!(loaded.serial.stop_bits, values.stop_bits);
    prop_assert_eq!(loaded.serial.flow, values.flow);
    prop_assert_eq!(loaded.serial.dtr, values.dtr);
    prop_assert_eq!(loaded.serial.rts, values.rts);
    prop_assert_eq!(loaded.encoding, values.encoding);
    prop_assert_eq!(loaded.newline, values.newline);
    prop_assert_eq!(loaded.terminal.local_echo, values.local_echo);
    Ok(())
}

/// Keys with values that are valid, at a range edge, just outside it or of
/// the wrong type, to reach every check of the loader.
const KEYS: &[(&str, &str, &[&str])] = &[
    (
        "serial",
        "baud_rate",
        &[
            "0",
            "1",
            "115200",
            "4000000",
            "4000001",
            "-1",
            "\"x\"",
            "18446744073709551615",
        ],
    ),
    (
        "serial",
        "data_bits",
        &["\"five\"", "\"8\"", "\"nine\"", "8"],
    ),
    ("serial", "parity", &["\"none\"", "\"Odd\"", "\"mark\""]),
    ("serial", "stop_bits", &["\"one\"", "\"2\"", "\"three\""]),
    ("serial", "flow", &["\"none\"", "\"rtscts\"", "\"dsr\""]),
    ("serial", "dtr", &["\"on\"", "\"off\"", "true", "\"maybe\""]),
    ("serial", "rts", &["\"on\"", "\"off\"", "false"]),
    ("serial", "read_timeout_ms", &["0", "1", "100", "101", "20"]),
    ("serial", "reconnect", &["true", "false", "1"]),
    (
        "serial",
        "reconnect_interval_ms",
        &["99", "100", "60000", "60001"],
    ),
    (
        "serial",
        "release_settle_ms",
        &["0", "60000", "60001", "-5"],
    ),
    ("terminal", "columns", &["0", "1", "500", "501", "80"]),
    ("terminal", "rows", &["0", "1", "500", "501", "24"]),
    (
        "terminal",
        "scrollback",
        &["0", "100000", "100001", "10000"],
    ),
    (
        "terminal",
        "palette",
        &["\"classic-dark\"", "\"nord\"", "\"NORD\"", "\"nope\"", "1"],
    ),
    (
        "terminal",
        "ambiguous_width",
        &["\"auto\"", "\"narrow\"", "\"wide\"", "\"huge\""],
    ),
    ("terminal", "backspace", &["\"bs\"", "\"DEL\"", "\"esc\""]),
    ("terminal", "title", &["\"\"", "\"rs-term {port}\"", "5"]),
    (
        "newline",
        "receive",
        &["\"auto\"", "\"CRLF\"", "\"lf\"", "\"none\""],
    ),
    ("newline", "transmit", &["\"cr\"", "\"crlf\"", "\"auto\""]),
    (
        "encoding",
        "session",
        &["\"utf-8\"", "\"shift_jis\"", "\"sjis\"", "\"euc-jp\""],
    ),
    (
        "log",
        "rotate_bytes",
        &["0", "65535", "65536", "1073741824", "1073741825"],
    ),
    ("log", "rotate_keep", &["0", "1", "20", "21"]),
    ("log", "text_encoding", &["\"utf-8\"", "\"sjis\""]),
    ("send", "char_delay_ms", &["0", "10000", "10001"]),
    ("send", "line_delay_ms", &["0", "60000", "60001"]),
    ("control", "name", &["\"\"", "\"a b\"", "3"]),
    ("transfer", "directory", &["\"\"", "\"/tmp\"", "[]"]),
];

fn settings_text() -> impl Strategy<Value = String> {
    let picks: Vec<_> = KEYS
        .iter()
        .map(|(_, _, values)| prop::option::weighted(0.1, 0..values.len()))
        .collect();
    (picks, prop::option::weighted(0.2, 0u32..4)).prop_map(|(picks, schema)| {
        let mut text = match schema {
            Some(schema) => format!("schema = {schema}\n"),
            None => String::new(),
        };
        let mut section = "";
        for (&(table, key, values), pick) in KEYS.iter().zip(picks) {
            let Some(pick) = pick else { continue };
            if table != section {
                text.push_str(&format!("[{table}]\n"));
                section = table;
            }
            text.push_str(&format!("{key} = {}\n", values[pick]));
        }
        text
    })
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn saved_values_load_back(
        first in saved_values(),
        second in saved_values(),
        before in before(),
        comments in comment_block(),
    ) {
        let dir = TempDir::new();
        let path = dir.path().join("settings.toml");
        let original = file_text(&before, &comments);
        if let Some(text) = &original {
            fs::write(&path, text).unwrap();
        }
        for values in [&first, &second] {
            save_settings_values(&path, values).unwrap();
            let loaded = load_settings_file(&path).unwrap();
            check_loaded(&loaded, values)?;
        }
        let text = fs::read_to_string(&path).unwrap();
        // The comments are still there, in order, and so is the one trailing a value.
        let mut from = 0;
        let kept: &[String] = if original.is_some() { &comments } else { &[] };
        for line in kept {
            let at = text[from..].find(line.as_str());
            prop_assert!(at.is_some(), "comment {line:?} lost from:\n{text}");
            from += at.unwrap() + line.len();
        }
        if matches!(before, Before::Settings) {
            prop_assert!(text.contains("# keep me"), "{text}");
            // Keys the save does not own are untouched.
            prop_assert!(text.contains("rotate_keep = 3"), "{text}");
        }
    }

    #[test]
    fn saving_the_same_values_twice_changes_nothing(
        values in saved_values(),
        before in before(),
        comments in comment_block(),
    ) {
        let dir = TempDir::new();
        let path = dir.path().join("settings.toml");
        if let Some(text) = file_text(&before, &comments) {
            fs::write(&path, text).unwrap();
        }
        save_settings_values(&path, &values).unwrap();
        let once = fs::read_to_string(&path).unwrap();
        save_settings_values(&path, &values).unwrap();
        prop_assert_eq!(fs::read_to_string(&path).unwrap(), once);
    }

    #[test]
    fn the_loader_never_panics_on_any_text(text in any::<String>()) {
        let _ = load_settings_str(&text);
    }

    #[test]
    fn the_loader_never_panics_on_toml_like_text(text in "[a-z_=\\[\\]\". \n0-9#{},-]{0,200}") {
        let _ = load_settings_str(&text);
    }

    /// Whatever the file says, a loaded setting is inside its documented range.
    #[test]
    fn a_loaded_setting_is_in_range(text in settings_text()) {
        let Ok(loaded) = load_settings_str(&text) else {
            return Ok(());
        };
        prop_assert!((1..=4_000_000).contains(&loaded.serial.baud_rate));
        prop_assert!((1..=100).contains(&loaded.serial.read_timeout_ms));
        prop_assert!((100..=60_000).contains(&loaded.serial.reconnect_interval_ms));
        prop_assert!(loaded.serial.release_settle_ms <= 60_000);
        prop_assert!(loaded.terminal.scrollback <= 100_000);
        prop_assert!((1..=500).contains(&loaded.terminal.columns));
        prop_assert!((1..=500).contains(&loaded.terminal.rows));
        prop_assert!((64 * 1024..=1024 * 1024 * 1024).contains(&loaded.log.rotate_bytes));
        prop_assert!((1..=20).contains(&loaded.log.rotate_keep));
        prop_assert!(loaded.send.char_delay_ms <= 10_000);
        prop_assert!(loaded.send.line_delay_ms <= 60_000);
        prop_assert_eq!(
            canonical_theme_name(&loaded.terminal.palette),
            Some(loaded.terminal.palette.as_str())
        );
    }

    /// A file with a schema other than 1 is never accepted.
    #[test]
    fn another_schema_is_rejected(schema in (0u32..1000).prop_filter("not 1", |n| *n != 1)) {
        let text = format!("schema = {schema}\n");
        prop_assert!(load_settings_str(&text).is_err());
    }
}
