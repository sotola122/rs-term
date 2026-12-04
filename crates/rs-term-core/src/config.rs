//! `settings.toml` schema 1.
//!
//! Every table and key is optional; an omitted one takes the built-in default.
//! A schema other than 1, an unknown key, a syntax error, or an out-of-range
//! number rejects the whole file. Only `save_settings_values` writes it (the
//! `W` command), and it edits in place.
//! An unknown `terminal.palette` is an error too.
//!
//! Tables: `[serial]` (port parameters, reconnect and release timing),
//! `[newline]`, `[encoding]`, `[terminal]` (grid, theme, title template, bell,
//! mouse reporting, device clipboard, backspace key), `[log]`, `[send]`
//! (per-character and per-line send delays), `[control]` (the control
//! endpoint name) and `[transfer]` (the file transfer directory).
//!
//! The GUI-era keys the TUI never used (`serial.reopen_on_start`,
//! `terminal.font_*`, the `[ui]` and `[layout]` tables) are ignored silently.

mod save;

pub use save::{save_settings_values, SavedValues};

use std::fs;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use serde::de::IgnoredAny;
use serde::Deserialize;

use crate::codec::{Newline, ReceiveNewline, SessionEncoding, TransmitNewline};
use crate::screen::AmbiguousWidth;
use crate::serial::{parse_switch, DataBits, Flow, Parity, StopBits};
use crate::theme::{canonical_theme_name, theme_list, DEFAULT_THEME};

/// Which byte the Backspace key sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackspaceKey {
    /// 0x08.
    Bs,
    /// 0x7F.
    Del,
}

impl BackspaceKey {
    /// `bs` or `del`, case-insensitive.
    pub fn parse(text: &str) -> Option<Self> {
        match text.to_ascii_lowercase().as_str() {
            "bs" => Some(Self::Bs),
            "del" => Some(Self::Del),
            _ => None,
        }
    }

    /// The spelling used in `settings.toml` and on the command line.
    pub fn token(self) -> &'static str {
        match self {
            Self::Bs => "bs",
            Self::Del => "del",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub serial: SerialSettings,
    pub newline: Newline,
    pub encoding: SessionEncoding,
    pub terminal: TerminalSettings,
    pub log: LogSettings,
    pub send: SendSettings,
    pub control: ControlSettings,
    pub transfer: TransferSettings,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SerialSettings {
    pub baud_rate: u32,
    pub data_bits: DataBits,
    pub parity: Parity,
    pub stop_bits: StopBits,
    pub flow: Flow,
    pub dtr: bool,
    pub rts: bool,
    pub read_timeout_ms: u64,
    /// Reopen the port by itself after the link is lost.
    pub reconnect: bool,
    /// Pause between reconnect attempts.
    pub reconnect_interval_ms: u64,
    /// How long a released port stays closed before it is reopened.
    pub release_settle_ms: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TerminalSettings {
    pub columns: usize,
    pub rows: usize,
    pub scrollback: usize,
    pub local_echo: bool,
    /// A theme name, always in its canonical spelling.
    pub palette: String,
    pub ambiguous_width: AmbiguousWidth,
    /// Pane title template with `{port}` `{baud}` `{frame}` `{encoding}`
    /// `{state}` `{device_title}`. Empty leaves the pane title alone.
    pub title: String,
    /// Pass the device's bell on to the host terminal.
    pub bell: bool,
    /// Forward mouse events to programs on the device that ask for them.
    pub mouse_reporting: bool,
    /// Let the device set the host clipboard (OSC 52).
    pub device_clipboard: bool,
    pub backspace: BackspaceKey,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LogSettings {
    pub directory: String,
    pub name_template: String,
    pub rotate_bytes: u64,
    pub rotate_keep: u32,
    /// Prefix every logged line with the time it arrived.
    pub timestamp: bool,
    /// Add to an existing log file instead of replacing it.
    pub append: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SendSettings {
    /// Pause after every character sent by `send`, paste and file sending.
    pub char_delay_ms: u64,
    /// Pause after every line sent the same way.
    pub line_delay_ms: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ControlSettings {
    /// Name of the control endpoint. Empty: none.
    pub name: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TransferSettings {
    /// Where received files go and where send paths start. Empty: the
    /// current directory.
    pub directory: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            serial: SerialSettings {
                baud_rate: 115_200,
                data_bits: DataBits::Eight,
                parity: Parity::None,
                stop_bits: StopBits::One,
                flow: Flow::None,
                dtr: false,
                rts: false,
                read_timeout_ms: 20,
                reconnect: true,
                reconnect_interval_ms: 1000,
                release_settle_ms: 2000,
            },
            newline: Newline {
                receive: ReceiveNewline::Auto,
                transmit: TransmitNewline::Cr,
            },
            encoding: SessionEncoding::ShiftJis,
            terminal: TerminalSettings {
                columns: 80,
                rows: 24,
                scrollback: 10_000,
                local_echo: false,
                palette: DEFAULT_THEME.into(),
                ambiguous_width: AmbiguousWidth::Auto,
                title: "rs-term {port}".into(),
                bell: true,
                mouse_reporting: true,
                device_clipboard: false,
                backspace: BackspaceKey::Bs,
            },
            log: LogSettings {
                directory: String::new(),
                name_template: "{port}_{date}_{time}.log".into(),
                rotate_bytes: 10_485_760,
                rotate_keep: 5,
                timestamp: false,
                append: false,
            },
            send: SendSettings {
                char_delay_ms: 0,
                line_delay_ms: 0,
            },
            control: ControlSettings {
                name: String::new(),
            },
            transfer: TransferSettings {
                directory: String::new(),
            },
        }
    }
}

/// Every table and key is optional: an omitted one takes the built-in
/// default. The GUI-era keys the TUI never read are still accepted (and
/// silently ignored) so an old file keeps loading. They are `_`-prefixed
/// `IgnoredAny` fields, renamed to the old key, so they are never read and
/// never flagged as dead code.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSettings {
    schema: Option<u32>,
    #[serde(default)]
    serial: RawSerial,
    #[serde(default)]
    newline: RawNewline,
    #[serde(default)]
    encoding: RawEncoding,
    #[serde(default)]
    terminal: RawTerminal,
    #[serde(default)]
    log: RawLog,
    #[serde(default)]
    send: RawSend,
    #[serde(default)]
    control: RawControl,
    #[serde(default)]
    transfer: RawTransfer,
    #[serde(rename = "ui")]
    _ui: Option<IgnoredAny>,
    #[serde(rename = "layout")]
    _layout: Option<IgnoredAny>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSerial {
    baud_rate: Option<u32>,
    data_bits: Option<String>,
    parity: Option<String>,
    stop_bits: Option<String>,
    flow: Option<String>,
    dtr: Option<String>,
    rts: Option<String>,
    read_timeout_ms: Option<u64>,
    reconnect: Option<bool>,
    reconnect_interval_ms: Option<u64>,
    release_settle_ms: Option<u64>,
    #[serde(rename = "reopen_on_start")]
    _reopen_on_start: Option<IgnoredAny>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawNewline {
    receive: Option<String>,
    transmit: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEncoding {
    session: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTerminal {
    columns: Option<usize>,
    rows: Option<usize>,
    scrollback: Option<usize>,
    local_echo: Option<bool>,
    palette: Option<String>,
    ambiguous_width: Option<String>,
    title: Option<String>,
    bell: Option<bool>,
    mouse_reporting: Option<bool>,
    device_clipboard: Option<bool>,
    backspace: Option<String>,
    #[serde(rename = "font_family")]
    _font_family: Option<IgnoredAny>,
    #[serde(rename = "font_size_px")]
    _font_size_px: Option<IgnoredAny>,
    #[serde(rename = "font_fallbacks")]
    _font_fallbacks: Option<IgnoredAny>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLog {
    directory: Option<String>,
    name_template: Option<String>,
    rotate_bytes: Option<u64>,
    rotate_keep: Option<u32>,
    text_encoding: Option<String>,
    timestamp: Option<bool>,
    append: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSend {
    char_delay_ms: Option<u64>,
    line_delay_ms: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawControl {
    name: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTransfer {
    directory: Option<String>,
}

/// Windows settings path. Empty or missing `APPDATA` is `None`.
pub fn windows_settings_path(appdata: Option<&str>) -> Option<PathBuf> {
    let appdata = appdata.filter(|value| !value.is_empty())?;
    Some(PathBuf::from(appdata).join("rs-term").join("settings.toml"))
}

/// Windows log directory. Empty or missing `LOCALAPPDATA` is `None`.
pub fn windows_log_dir(local_appdata: Option<&str>) -> Option<PathBuf> {
    let local = local_appdata.filter(|value| !value.is_empty())?;
    Some(PathBuf::from(local).join("rs-term").join("logs"))
}

/// Which OS a path is resolved for. Tests pass this in so they do not depend
/// on the runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsKind {
    Windows,
    Macos,
    Linux,
}

/// Environment values used to place settings and logs. Empty strings are
/// treated as missing by [`DirEnv::from_process`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEnv {
    pub os: OsKind,
    pub home: Option<String>,
    pub appdata: Option<String>,
    pub local_appdata: Option<String>,
    pub xdg_config_home: Option<String>,
    pub xdg_state_home: Option<String>,
}

impl DirEnv {
    pub fn from_process() -> Self {
        Self {
            os: current_os(),
            home: env_nonempty("HOME").or_else(|| env_nonempty("USERPROFILE")),
            appdata: env_nonempty("APPDATA"),
            local_appdata: env_nonempty("LOCALAPPDATA"),
            xdg_config_home: env_nonempty("XDG_CONFIG_HOME"),
            xdg_state_home: env_nonempty("XDG_STATE_HOME"),
        }
    }
}

fn current_os() -> OsKind {
    if cfg!(windows) {
        OsKind::Windows
    } else if cfg!(target_os = "macos") {
        OsKind::Macos
    } else {
        OsKind::Linux
    }
}

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|value| !value.is_empty())
}

fn filled(value: &Option<String>) -> Option<&str> {
    value.as_deref().filter(|text| !text.is_empty())
}

/// `settings.toml` for this environment. `None` when no home directory is known.
pub fn settings_path(env: &DirEnv) -> Option<PathBuf> {
    config_dir(env).map(|dir| dir.join("settings.toml"))
}

pub fn settings_path_from_env() -> Option<PathBuf> {
    settings_path(&DirEnv::from_process())
}

fn config_dir(env: &DirEnv) -> Option<PathBuf> {
    match env.os {
        OsKind::Windows => filled(&env.appdata).map(|path| PathBuf::from(path).join("rs-term")),
        OsKind::Macos => filled(&env.home)
            .map(|home| PathBuf::from(home).join("Library/Application Support/rs-term")),
        OsKind::Linux => {
            if let Some(config) = filled(&env.xdg_config_home) {
                return Some(PathBuf::from(config).join("rs-term"));
            }
            filled(&env.home).map(|home| PathBuf::from(home).join(".config/rs-term"))
        }
    }
}

/// Log directory. A non-empty `configured` value wins. Otherwise the platform
/// directory, then the process temp dir. Linux does not consult `LOCALAPPDATA`.
pub fn resolve_log_dir(configured: &str, env: &DirEnv) -> PathBuf {
    if !configured.is_empty() {
        return PathBuf::from(configured);
    }
    platform_log_dir(env).unwrap_or_else(|| std::env::temp_dir().join("rs-term").join("logs"))
}

pub fn log_dir_from_env(configured: &str) -> PathBuf {
    resolve_log_dir(configured, &DirEnv::from_process())
}

fn platform_log_dir(env: &DirEnv) -> Option<PathBuf> {
    match env.os {
        OsKind::Windows => windows_log_dir(filled(&env.local_appdata)),
        OsKind::Macos => {
            filled(&env.home).map(|home| PathBuf::from(home).join("Library/Logs/rs-term"))
        }
        OsKind::Linux => {
            if let Some(state) = filled(&env.xdg_state_home) {
                return Some(PathBuf::from(state).join("rs-term").join("logs"));
            }
            filled(&env.home).map(|home| PathBuf::from(home).join(".local/state/rs-term/logs"))
        }
    }
}

pub fn load_settings_str(text: &str) -> Result<Settings, String> {
    let raw: RawSettings =
        toml::from_str(text).map_err(|error| format!("Not valid TOML: {error}"))?;
    if let Some(schema) = raw.schema.filter(|schema| *schema != 1) {
        return Err(format!("schema {schema} is not supported (only 1)"));
    }
    interpret(raw)
}

pub fn load_settings_file(path: &Path) -> Result<Settings, String> {
    let text =
        fs::read_to_string(path).map_err(|error| format!("Cannot read the file (OS: {error})"))?;
    load_settings_str(&text)
}

/// An optional enum-valued key: parsed when given, else `default`.
fn pick<T>(
    text: Option<String>,
    default: T,
    key: &str,
    parse: fn(&str) -> Option<T>,
) -> Result<T, String> {
    match text {
        Some(text) => parse(&text).ok_or_else(|| format!("{key} `{text}` is not recognized")),
        None => Ok(default),
    }
}

fn interpret(raw: RawSettings) -> Result<Settings, String> {
    let d = Settings::default();
    let (serial, terminal, log) = (raw.serial, raw.terminal, raw.log);
    let baud_rate = serial.baud_rate.unwrap_or(d.serial.baud_rate);
    if !(1..=4_000_000).contains(&baud_rate) {
        return Err("serial.baud_rate is out of range (1 to 4000000)".into());
    }
    // Commands are taken between reads, so the timeout bounds key latency
    // and the stop time (review N13).
    let read_timeout_ms = serial.read_timeout_ms.unwrap_or(d.serial.read_timeout_ms);
    if read_timeout_ms == 0 || read_timeout_ms > 100 {
        return Err("serial.read_timeout_ms is out of range (1 to 100)".into());
    }
    let reconnect_interval_ms = ranged(
        serial.reconnect_interval_ms,
        d.serial.reconnect_interval_ms,
        "serial.reconnect_interval_ms",
        100..=60_000,
    )?;
    let release_settle_ms = ranged(
        serial.release_settle_ms,
        d.serial.release_settle_ms,
        "serial.release_settle_ms",
        0..=60_000,
    )?;
    let scrollback = terminal.scrollback.unwrap_or(d.terminal.scrollback);
    if scrollback > 100_000 {
        return Err("terminal.scrollback is out of range (0 to 100000)".into());
    }
    let columns = terminal.columns.unwrap_or(d.terminal.columns);
    let rows = terminal.rows.unwrap_or(d.terminal.rows);
    if !(1..=500).contains(&columns) || !(1..=500).contains(&rows) {
        return Err("terminal.columns or rows is out of range (1 to 500)".into());
    }
    let rotate_bytes = log.rotate_bytes.unwrap_or(d.log.rotate_bytes);
    if !(64 * 1024..=1024 * 1024 * 1024).contains(&rotate_bytes) {
        return Err("log.rotate_bytes is out of range (64 KiB to 1 GiB)".into());
    }
    let rotate_keep = log.rotate_keep.unwrap_or(d.log.rotate_keep);
    if !(1..=20).contains(&rotate_keep) {
        return Err("log.rotate_keep is out of range (1 to 20)".into());
    }
    if log
        .text_encoding
        .as_deref()
        .is_some_and(|name| name != "utf-8")
    {
        return Err("log.text_encoding must be utf-8".into());
    }
    let char_delay_ms = ranged(
        raw.send.char_delay_ms,
        d.send.char_delay_ms,
        "send.char_delay_ms",
        0..=10_000,
    )?;
    let line_delay_ms = ranged(
        raw.send.line_delay_ms,
        d.send.line_delay_ms,
        "send.line_delay_ms",
        0..=60_000,
    )?;
    let palette = match terminal.palette {
        None => d.terminal.palette,
        Some(name) => canonical_theme_name(&name)
            .ok_or_else(|| {
                format!(
                    "terminal.palette `{name}` is not recognized (use one of: {})",
                    theme_list()
                )
            })?
            .to_string(),
    };
    let ambiguous_width = pick(
        terminal.ambiguous_width,
        d.terminal.ambiguous_width,
        "terminal.ambiguous_width",
        AmbiguousWidth::parse,
    )?;
    let backspace = pick(
        terminal.backspace,
        d.terminal.backspace,
        "terminal.backspace",
        BackspaceKey::parse,
    )?;
    Ok(Settings {
        serial: SerialSettings {
            baud_rate,
            data_bits: pick(
                serial.data_bits,
                d.serial.data_bits,
                "data_bits",
                DataBits::parse,
            )?,
            parity: pick(serial.parity, d.serial.parity, "parity", Parity::parse)?,
            stop_bits: pick(
                serial.stop_bits,
                d.serial.stop_bits,
                "stop_bits",
                StopBits::parse,
            )?,
            flow: pick(serial.flow, d.serial.flow, "flow", Flow::parse)?,
            dtr: pick(serial.dtr, d.serial.dtr, "serial.dtr", parse_switch)?,
            rts: pick(serial.rts, d.serial.rts, "serial.rts", parse_switch)?,
            read_timeout_ms,
            reconnect: serial.reconnect.unwrap_or(d.serial.reconnect),
            reconnect_interval_ms,
            release_settle_ms,
        },
        newline: Newline {
            receive: pick(
                raw.newline.receive,
                d.newline.receive,
                "receive",
                parse_receive_newline,
            )?,
            transmit: pick(
                raw.newline.transmit,
                d.newline.transmit,
                "transmit",
                parse_transmit_newline,
            )?,
        },
        encoding: pick(
            raw.encoding.session,
            d.encoding,
            "encoding",
            SessionEncoding::parse,
        )?,
        terminal: TerminalSettings {
            columns,
            rows,
            scrollback,
            local_echo: terminal.local_echo.unwrap_or(d.terminal.local_echo),
            palette,
            ambiguous_width,
            title: terminal.title.unwrap_or(d.terminal.title),
            bell: terminal.bell.unwrap_or(d.terminal.bell),
            mouse_reporting: terminal
                .mouse_reporting
                .unwrap_or(d.terminal.mouse_reporting),
            device_clipboard: terminal
                .device_clipboard
                .unwrap_or(d.terminal.device_clipboard),
            backspace,
        },
        log: LogSettings {
            directory: log.directory.unwrap_or(d.log.directory),
            name_template: log.name_template.unwrap_or(d.log.name_template),
            rotate_bytes,
            rotate_keep,
            timestamp: log.timestamp.unwrap_or(d.log.timestamp),
            append: log.append.unwrap_or(d.log.append),
        },
        send: SendSettings {
            char_delay_ms,
            line_delay_ms,
        },
        control: ControlSettings {
            name: raw.control.name.unwrap_or(d.control.name),
        },
        transfer: TransferSettings {
            directory: raw.transfer.directory.unwrap_or(d.transfer.directory),
        },
    })
}

/// An optional number that must lie in `range`; `default` when omitted.
fn ranged(
    value: Option<u64>,
    default: u64,
    key: &str,
    range: RangeInclusive<u64>,
) -> Result<u64, String> {
    let value = value.unwrap_or(default);
    if range.contains(&value) {
        Ok(value)
    } else {
        Err(format!(
            "{key} is out of range ({} to {})",
            range.start(),
            range.end()
        ))
    }
}

/// `auto`, `cr`, `crlf` or `lf`, case-insensitive.
pub fn parse_receive_newline(text: &str) -> Option<ReceiveNewline> {
    match text.to_ascii_lowercase().as_str() {
        "cr" => Some(ReceiveNewline::Cr),
        "crlf" => Some(ReceiveNewline::CrLf),
        "lf" => Some(ReceiveNewline::Lf),
        "auto" => Some(ReceiveNewline::Auto),
        _ => None,
    }
}

/// `cr`, `crlf` or `lf`, case-insensitive.
pub fn parse_transmit_newline(text: &str) -> Option<TransmitNewline> {
    match text.to_ascii_lowercase().as_str() {
        "cr" => Some(TransmitNewline::Cr),
        "crlf" => Some(TransmitNewline::CrLf),
        "lf" => Some(TransmitNewline::Lf),
        _ => None,
    }
}

#[cfg(test)]
mod proptests;

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
schema = 1

[serial]
baud_rate = 115200
data_bits = "eight"
parity = "none"
stop_bits = "one"
flow = "none"
dtr = "off"
rts = "off"
read_timeout_ms = 20

[newline]
receive = "auto"
transmit = "cr"

[encoding]
session = "shift_jis"

[terminal]
columns = 80
rows = 24
scrollback = 10000
local_echo = false
palette = "classic-dark"
ambiguous_width = "auto"

[log]
directory = ""
name_template = "{port}_{date}_{time}.log"
rotate_bytes = 10485760
rotate_keep = 5
text_encoding = "utf-8"
"#;

    #[test]
    fn sample_loads() {
        let loaded = load_settings_str(SAMPLE).unwrap();
        assert_eq!(loaded.encoding, SessionEncoding::ShiftJis);
        assert_eq!(loaded, Settings::default());
    }

    #[test]
    fn the_readme_settings_example_loads() {
        // A checkout may use CRLF line endings.
        let readme = include_str!("../../../README.md").replace("\r\n", "\n");
        let block = readme
            .split_once("```toml\n")
            .and_then(|(_, rest)| rest.split_once("```"))
            .map(|(block, _)| block)
            .expect("README has a toml block");
        let loaded = load_settings_str(block).expect("README example must load");
        assert_eq!(loaded.serial.baud_rate, 115_200);
        assert_eq!(loaded.terminal.scrollback, 10_000);
        assert_eq!(loaded.terminal.ambiguous_width, AmbiguousWidth::Auto);
        // The README says these values are the built-in d.
        assert_eq!(loaded, Settings::default());
    }

    #[test]
    fn dtr_and_rts_are_optional_on_off_keys_under_serial() {
        let d = load_settings_str("").unwrap();
        assert!(!d.serial.dtr && !d.serial.rts);
        let loaded = load_settings_str(
            "[serial]
dtr = \"on\"
rts = \"OFF\"
",
        )
        .unwrap();
        assert!(loaded.serial.dtr && !loaded.serial.rts);
        let error = load_settings_str(
            "[serial]
dtr = \"yes\"
",
        )
        .unwrap_err();
        assert!(error.contains("serial.dtr"), "{error}");
    }

    #[test]
    fn the_legacy_pane_dtr_and_rts_keys_still_load() {
        // The GUI-era file kept them under [[layout.panes]]; the table is ignored.
        let text = "[serial]
baud_rate = 9600

[[layout.panes]]
id = 1
dtr = \"on\"
rts = true
";
        let loaded = load_settings_str(text).unwrap();
        assert_eq!(loaded.serial.baud_rate, 9600);
        assert!(!loaded.serial.dtr && !loaded.serial.rts);
    }

    #[test]
    fn ambiguous_width_is_optional_and_validated() {
        let loaded = load_settings_str("[terminal]\nambiguous_width = \"2\"\n").unwrap();
        assert_eq!(loaded.terminal.ambiguous_width, AmbiguousWidth::Two);
        let loaded = load_settings_str("[terminal]\nambiguous_width = \"1\"\n").unwrap();
        assert_eq!(loaded.terminal.ambiguous_width, AmbiguousWidth::One);
        let loaded = load_settings_str("[terminal]\ncolumns = 80\n").unwrap();
        assert_eq!(loaded.terminal.ambiguous_width, AmbiguousWidth::Auto);
        let error = load_settings_str("[terminal]\nambiguous_width = \"3\"\n").unwrap_err();
        assert!(error.contains("ambiguous_width"), "{error}");
    }

    #[test]
    fn unknown_key_rejects_the_file() {
        let text = SAMPLE.replace("local_echo = false", "local_echo = false\nextra = 1");
        assert!(load_settings_str(&text).is_err());
    }

    #[test]
    fn schema_above_one_rejects_the_file() {
        let text = SAMPLE.replace("schema = 1", "schema = 2");
        assert!(load_settings_str(&text).is_err());
    }

    #[test]
    fn read_timeout_above_100_ms_rejects_the_file() {
        let text = SAMPLE.replace("read_timeout_ms = 20", "read_timeout_ms = 101");
        assert!(load_settings_str(&text).is_err());
        let text = SAMPLE.replace("read_timeout_ms = 20", "read_timeout_ms = 100");
        assert!(load_settings_str(&text).is_ok());
    }

    #[test]
    fn out_of_range_rejects_the_file() {
        let text = SAMPLE.replace("baud_rate = 115200", "baud_rate = 0");
        assert!(load_settings_str(&text).is_err());
        let text = SAMPLE.replace("scrollback = 10000", "scrollback = 100001");
        assert!(load_settings_str(&text).is_err());
    }

    #[test]
    fn palette_takes_any_theme_name_or_alias() {
        let text = |name: &str| {
            SAMPLE.replace(
                "palette = \"classic-dark\"",
                &format!("palette = \"{name}\""),
            )
        };
        let loaded = load_settings_str(&text("classic-dark")).unwrap();
        assert_eq!(loaded.terminal.palette, "dark");
        let loaded = load_settings_str(&text("Tokyo-Night-Day")).unwrap();
        assert_eq!(loaded.terminal.palette, "tokyo-night-light");
        let loaded = load_settings_str(&text("light")).unwrap();
        assert_eq!(loaded.terminal.palette, "light");
    }

    #[test]
    fn unknown_palette_rejects_the_file_and_lists_the_names() {
        let text = SAMPLE.replace("palette = \"classic-dark\"", "palette = \"nope\"");
        let error = load_settings_str(&text).unwrap_err();
        assert!(error.contains("terminal.palette `nope`"), "{error}");
        assert!(error.contains("dark, light, gruvbox-dark"), "{error}");
    }

    #[test]
    fn empty_file_is_all_defaults_without_warnings() {
        let loaded = load_settings_str("").unwrap();
        assert_eq!(loaded, Settings::default());
        let loaded = load_settings_str(
            "schema = 1
",
        )
        .unwrap();
        assert_eq!(loaded, Settings::default());
    }

    #[test]
    fn partial_file_keeps_given_values_and_defaults_the_rest() {
        let text = "[serial]
baud_rate = 9600
parity = \"even\"

[terminal]
scrollback = 500

[encoding]
session = \"utf-8\"
";
        let loaded = load_settings_str(text).unwrap();
        let d = Settings::default();
        assert_eq!(loaded.serial.baud_rate, 9600);
        assert_eq!(loaded.serial.parity, Parity::Even);
        assert_eq!(loaded.serial.data_bits, d.serial.data_bits);
        assert_eq!(loaded.terminal.scrollback, 500);
        assert_eq!(loaded.terminal.columns, d.terminal.columns);
        assert_eq!(loaded.encoding, SessionEncoding::Utf8);
        assert_eq!(loaded.newline, d.newline);
        assert_eq!(loaded.log, d.log);
    }

    #[test]
    fn omitted_keys_do_not_skip_validation_of_given_ones() {
        assert!(load_settings_str(
            "[serial]
baud_rate = 0
"
        )
        .is_err());
        assert!(load_settings_str(
            "[serial]
parity = \"mark\"
"
        )
        .is_err());
        assert!(load_settings_str(
            "schema = 2
"
        )
        .is_err());
    }

    #[test]
    fn legacy_gui_keys_load_silently() {
        let text = format!(
            "{}
[ui]
theme_mode = \"blue\"
anything = 1
",
            SAMPLE
                .replace(
                    "read_timeout_ms = 20",
                    "read_timeout_ms = 20
reopen_on_start = false"
                )
                .replace(
                    "local_echo = false",
                    "local_echo = false
font_family = \"x\"
font_size_px = 99.0
font_fallbacks = [\"a\"]"
                )
        );
        let loaded = load_settings_str(&text).unwrap();
        assert_eq!(loaded, Settings::default());
    }

    #[test]
    fn the_old_layout_tables_are_ignored_silently() {
        let text = format!(
            "{}
[layout.tree]
kind = \"split\"

[[layout.panes]]
id = 1

[[layout.panes]]
id = 2
",
            SAMPLE.replace("baud_rate = 115200", "baud_rate = 9600")
        );
        let loaded = load_settings_str(&text).unwrap();
        assert_eq!(loaded.serial.baud_rate, 9600);
    }

    #[test]
    fn unknown_keys_still_reject_even_beside_legacy_ones() {
        assert!(load_settings_str(
            "[serial]
reopen_on_start = true
bogus = 1
"
        )
        .is_err());
        assert!(load_settings_str(
            "bogus = 1
"
        )
        .is_err());
        assert!(load_settings_str(
            "[bogus]
"
        )
        .is_err());
    }

    /// The value of `key` under `table` in a one-key file.
    fn one_key(table: &str, key: &str, value: &str) -> String {
        format!("[{table}]\n{key} = {value}\n")
    }

    /// Each `(value, ok)` must load or be rejected, naming `table.key`.
    fn check_range(table: &str, key: &str, cases: &[(&str, bool)]) {
        for &(value, ok) in cases {
            let result = load_settings_str(&one_key(table, key, value));
            match (ok, result) {
                (true, Ok(_)) => {}
                (false, Err(error)) => {
                    assert!(error.contains(&format!("{table}.{key}")), "{error}")
                }
                (ok, result) => panic!("{table}.{key} = {value}: expected ok={ok}, got {result:?}"),
            }
        }
    }

    #[test]
    fn reconnect_is_a_real_bool_key_defaulting_to_on() {
        assert!(load_settings_str("").unwrap().serial.reconnect);
        let loaded = load_settings_str(&one_key("serial", "reconnect", "false")).unwrap();
        assert!(!loaded.serial.reconnect);
        let loaded = load_settings_str(&one_key("serial", "reconnect", "true")).unwrap();
        assert!(loaded.serial.reconnect);
        assert!(load_settings_str(&one_key("serial", "reconnect", "\"yes\"")).is_err());
    }

    #[test]
    fn reconnect_interval_and_release_settle_are_range_checked() {
        let d = Settings::default();
        assert_eq!(d.serial.reconnect_interval_ms, 1000);
        assert_eq!(d.serial.release_settle_ms, 2000);
        check_range(
            "serial",
            "reconnect_interval_ms",
            &[
                ("99", false),
                ("100", true),
                ("60000", true),
                ("60001", false),
            ],
        );
        check_range(
            "serial",
            "release_settle_ms",
            &[("0", true), ("60000", true), ("60001", false)],
        );
        let loaded =
            load_settings_str("[serial]\nreconnect_interval_ms = 250\nrelease_settle_ms = 0\n")
                .unwrap();
        assert_eq!(loaded.serial.reconnect_interval_ms, 250);
        assert_eq!(loaded.serial.release_settle_ms, 0);
    }

    #[test]
    fn reopen_on_start_is_still_ignored_silently() {
        let loaded = load_settings_str(&one_key("serial", "reopen_on_start", "true")).unwrap();
        assert_eq!(loaded, Settings::default());
    }

    #[test]
    fn terminal_title_bell_mouse_and_clipboard_keys() {
        let d = Settings::default().terminal;
        assert_eq!(d.title, "rs-term {port}");
        assert!(d.bell && d.mouse_reporting && !d.device_clipboard);
        let loaded = load_settings_str(
            "[terminal]\ntitle = \"{port} {baud} {state}\"\nbell = false\nmouse_reporting = false\ndevice_clipboard = true\n",
        )
        .unwrap();
        assert_eq!(loaded.terminal.title, "{port} {baud} {state}");
        assert!(!loaded.terminal.bell && !loaded.terminal.mouse_reporting);
        assert!(loaded.terminal.device_clipboard);
        let loaded = load_settings_str(&one_key("terminal", "title", "\"\"")).unwrap();
        assert_eq!(loaded.terminal.title, "");
        assert!(load_settings_str(&one_key("terminal", "bell", "\"on\"")).is_err());
        assert!(load_settings_str(&one_key("terminal", "title", "5")).is_err());
    }

    #[test]
    fn backspace_is_bs_or_del() {
        assert_eq!(Settings::default().terminal.backspace, BackspaceKey::Bs);
        for (text, key) in [("bs", BackspaceKey::Bs), ("DEL", BackspaceKey::Del)] {
            let loaded =
                load_settings_str(&one_key("terminal", "backspace", &format!("\"{text}\"")))
                    .unwrap();
            assert_eq!(loaded.terminal.backspace, key);
        }
        let error = load_settings_str(&one_key("terminal", "backspace", "\"ctrl-h\"")).unwrap_err();
        assert!(error.contains("terminal.backspace"), "{error}");
        assert_eq!(BackspaceKey::parse("Bs"), Some(BackspaceKey::Bs));
        assert_eq!(BackspaceKey::Del.token(), "del");
    }

    #[test]
    fn log_timestamp_and_append_default_off() {
        let d = Settings::default().log;
        assert!(!d.timestamp && !d.append);
        let loaded = load_settings_str("[log]\ntimestamp = true\nappend = true\n").unwrap();
        assert!(loaded.log.timestamp && loaded.log.append);
        assert!(load_settings_str(&one_key("log", "append", "1")).is_err());
    }

    #[test]
    fn send_delays_are_range_checked() {
        let d = Settings::default().send;
        assert_eq!((d.char_delay_ms, d.line_delay_ms), (0, 0));
        check_range(
            "send",
            "char_delay_ms",
            &[("0", true), ("10000", true), ("10001", false)],
        );
        check_range(
            "send",
            "line_delay_ms",
            &[("0", true), ("60000", true), ("60001", false)],
        );
        let loaded = load_settings_str("[send]\nchar_delay_ms = 5\nline_delay_ms = 200\n").unwrap();
        assert_eq!(
            (loaded.send.char_delay_ms, loaded.send.line_delay_ms),
            (5, 200)
        );
        assert!(load_settings_str(&one_key("send", "char_delay_ms", "-1")).is_err());
        assert!(load_settings_str(&one_key("send", "extra", "1")).is_err());
    }

    #[test]
    fn control_name_and_transfer_directory_default_to_empty() {
        let d = Settings::default();
        assert!(d.control.name.is_empty() && d.transfer.directory.is_empty());
        let loaded = load_settings_str("[control]\nname = \"bench1\"\n").unwrap();
        assert_eq!(loaded.control.name, "bench1");
        let loaded = load_settings_str("[transfer]\ndirectory = \"/tmp/in\"\n").unwrap();
        assert_eq!(loaded.transfer.directory, "/tmp/in");
        assert!(load_settings_str(&one_key("control", "name", "1")).is_err());
        assert!(load_settings_str(&one_key("transfer", "path", "\"x\"")).is_err());
        assert!(load_settings_str("[control]\nbogus = 1\n").is_err());
    }

    #[test]
    fn empty_appdata_is_not_a_guessed_path() {
        assert!(windows_settings_path(None).is_none());
        assert!(windows_settings_path(Some("")).is_none());
        assert!(windows_log_dir(Some("")).is_none());
        let path = windows_settings_path(Some("C:\\Users\\a\\AppData\\Roaming")).unwrap();
        assert!(
            path.ends_with("rs-term/settings.toml") || path.ends_with("rs-term\\settings.toml")
        );
    }

    fn env_linux() -> DirEnv {
        DirEnv {
            os: OsKind::Linux,
            home: None,
            appdata: None,
            local_appdata: None,
            xdg_config_home: None,
            xdg_state_home: None,
        }
    }

    #[test]
    fn linux_log_dir_uses_xdg_state_and_ignores_localappdata() {
        let mut env = env_linux();
        env.local_appdata = Some(r"C:\Users\a\AppData\Local".into());
        env.xdg_state_home = Some("/var/state".into());
        assert_eq!(
            resolve_log_dir("", &env),
            PathBuf::from("/var/state/rs-term/logs")
        );
    }

    #[test]
    fn linux_log_dir_falls_back_to_home_state() {
        let mut env = env_linux();
        env.home = Some("/home/a".into());
        env.local_appdata = Some(r"C:\Users\a\AppData\Local".into());
        assert_eq!(
            resolve_log_dir("", &env),
            PathBuf::from("/home/a/.local/state/rs-term/logs")
        );
    }

    #[test]
    fn configured_log_directory_wins() {
        let env = env_linux();
        assert_eq!(
            resolve_log_dir("/custom/logs", &env),
            PathBuf::from("/custom/logs")
        );
    }

    #[test]
    fn missing_linux_dirs_fall_back_to_temp_not_localappdata() {
        let path = resolve_log_dir("", &env_linux());
        assert_eq!(path, std::env::temp_dir().join("rs-term").join("logs"));
        assert!(!path.display().to_string().contains("LOCALAPPDATA"));
    }

    #[test]
    fn windows_log_dir_uses_localappdata() {
        let env = DirEnv {
            os: OsKind::Windows,
            home: Some(r"C:\Users\a".into()),
            appdata: Some(r"C:\Users\a\AppData\Roaming".into()),
            local_appdata: Some(r"C:\Users\a\AppData\Local".into()),
            xdg_config_home: None,
            xdg_state_home: None,
        };
        let path = resolve_log_dir("", &env);
        assert!(
            path.ends_with("rs-term/logs") || path.ends_with(r"rs-term\logs"),
            "{path:?}"
        );
        let text = path.display().to_string();
        assert!(text.contains("Local"), "{text}");
    }

    #[test]
    fn linux_settings_path_prefers_xdg_config_home() {
        let mut env = env_linux();
        env.home = Some("/home/a".into());
        env.xdg_config_home = Some("/cfg".into());
        assert_eq!(
            settings_path(&env),
            Some(PathBuf::from("/cfg/rs-term/settings.toml"))
        );
        env.xdg_config_home = None;
        assert_eq!(
            settings_path(&env),
            Some(PathBuf::from("/home/a/.config/rs-term/settings.toml"))
        );
    }
}
