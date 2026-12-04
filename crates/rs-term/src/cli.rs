//! `rs-term [PORT] [OPTIONS]`: serial parameters, startup behavior and settings overrides.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::LazyLock;

use rs_term_core::{
    canonical_theme_name, parse_receive_newline, parse_switch, parse_transmit_newline, theme_list,
    AmbiguousWidth, BackspaceKey, DataBits, Flow, Parity, ReceiveNewline, SessionEncoding,
    StopBits, TransmitNewline,
};

use crate::keys::{command_help, Prefix};

const HELP_HEAD: &str = "\
rs-term - full-screen serial terminal
Copyright 2026 sotola122

Usage:
  rs-term [PORT] [OPTIONS]
  rs-term ctl NAME REQUEST...     drive a running rs-term (see ctl --help)

Without PORT, pick a port or type a path inside the screen.
One process holds one connection. Splitting is left to herdr, tmux or
Windows Terminal.

Options:
  -b, --baud <N>              baud rate (1 to 4000000, default 115200)
      --data <5|6|7|8>        data bits (default 8)
      --parity <none|odd|even>
      --stop <1|2>
      --flow <none|xonxoff|rtscts>
      --dtr <on|off>          DTR level after opening (default off)
      --rts <on|off>          RTS level after opening (default off; ignored with
                              --flow rtscts, where the driver owns RTS)
      --reconnect <on|off>    reopen the port by itself after the link is lost
                              (default on)
  -e, --encoding <sjis|utf8>
      --local-echo <on|off>   show what is typed locally (default off)
      --newline-rx <auto|cr|crlf|lf>
                              how received line ends are read (default auto)
      --newline-tx <cr|crlf|lf>
                              what Enter and send-string transmit (default cr)
      --backspace <bs|del>    byte the Backspace key sends: 0x08 or 0x7F
                              (default bs)
      --scrollback <N>        lines of scrollback (0 to 100000, default 10000)
      --title <TEXT>          pane title template, with {port} {baud} {frame}
                              {encoding} {state} {device_title}
                              (default \"rs-term {port}\"; empty leaves the title)
      --config <PATH>         load this settings file instead of the default one
      --log <PATH>            write a text log to this file from startup
      --log-binary <PATH>     write a binary log to this file from startup
                              (not together with --log)
      --log-timestamp <on|off>
                              prefix logged lines with their time (default off)
      --log-append <on|off>   add to an existing log file (default off)
      --control <NAME>        open a control endpoint with this name
      --macro <PATH>          run this macro file once the connect has started
      --prefix <ctrl-a>       prefix key (ctrl-LETTER, ctrl-\\, ctrl-]; default ctrl-a)
      --ambiguous-width <1|2|auto>
                              cells for ambiguous-width characters (default auto:
                              2 only on a conhost with a CJK code page)
      --theme <NAME>          color theme (default dark), one of:
                              dark, light, gruvbox-dark, gruvbox-light,
                              tokyo-night, tokyo-night-storm, tokyo-night-light,
                              catppuccin-mocha, catppuccin-latte, dracula, nord,
                              solarized-dark, solarized-light, one-dark,
                              one-light, kanagawa, kanagawa-lotus, rose-pine,
                              rose-pine-dawn, vesper
  -V, --version
  -h, --help
";

const HELP_TAIL: &str = "  Press the prefix again to send its control byte.
  Shift+Insert pastes the clipboard without the prefix; Ctrl+V is sent as 0x16.
";

/// The `--help` text. The command lines come from the command table.
pub static HELP: LazyLock<String> = LazyLock::new(|| {
    format!(
        "{HELP_HEAD}\nKeys after the prefix:\n{}{HELP_TAIL}",
        command_help()
    )
});

/// `rs-term <version>`, for `--version`.
pub fn version_line() -> String {
    format!("rs-term {}", env!("CARGO_PKG_VERSION"))
}

/// The `--help` text of `rs-term ctl`.
pub const CTL_HELP: &str = "\
rs-term ctl - send a request to the control endpoint of a running rs-term

Usage:
  rs-term ctl NAME REQUEST...
  rs-term ctl --list

NAME is the name given with --control. The arguments after it are joined
with spaces into one request line. The payload of the reply goes to stdout.
Exit status: 0 on ok, 1 on err, 2 on a usage or connect error.

Requests (in TEXT, write \\r \\n \\t \\\\ and \\xHH for control characters):
  send TEXT         type TEXT; no newline is added
  sendln TEXT       type TEXT and the transmit newline
  sendhex HEX       send raw bytes, e.g. \"41 54 0d\"
  break             send a break
  status            port, link, baud and frame, encoding, counters, log
  read MS           print the text received during the next MS milliseconds
  expect MS TEXT    wait for TEXT; print the text up to and including it
  subscribe         print received text until interrupted

Options:
      --list        list the live endpoints
  -h, --help
";

/// What `rs-term ctl` was asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ctl {
    Help,
    List,
    Request { name: String, line: String },
}

/// Parses the arguments after `ctl`.
pub fn parse_ctl(args: &[&str]) -> Result<Ctl, String> {
    match args {
        [] => Err("Usage: rs-term ctl NAME REQUEST... | rs-term ctl --list".into()),
        ["-h" | "--help"] => Ok(Ctl::Help),
        ["--list"] => Ok(Ctl::List),
        [flag, ..] if flag.starts_with('-') => Err(format!("Unknown option `{flag}`")),
        [_] => Err("Missing request".into()),
        [name, request @ ..] => {
            let line = request.join(" ");
            if line.contains(['\r', '\n']) {
                return Err("The request is one line; write line ends as \\r and \\n".into());
            }
            Ok(Ctl::Request {
                name: name.to_string(),
                line,
            })
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Cli {
    pub port: Option<String>,
    pub baud: Option<u32>,
    pub data_bits: Option<DataBits>,
    pub parity: Option<Parity>,
    pub stop_bits: Option<StopBits>,
    pub flow: Option<Flow>,
    pub dtr: Option<bool>,
    pub rts: Option<bool>,
    pub encoding: Option<SessionEncoding>,
    pub log: Option<PathBuf>,
    pub prefix: Prefix,
    pub ambiguous_width: Option<AmbiguousWidth>,
    /// The theme's own spelling.
    pub theme: Option<&'static str>,
    pub reconnect: Option<bool>,
    /// The pane title template; `Some("")` turns the title off.
    pub title: Option<String>,
    pub local_echo: Option<bool>,
    pub newline_rx: Option<ReceiveNewline>,
    pub newline_tx: Option<TransmitNewline>,
    pub scrollback: Option<usize>,
    /// The settings file to load instead of the default one.
    pub config: Option<PathBuf>,
    pub log_binary: Option<PathBuf>,
    pub log_timestamp: Option<bool>,
    pub log_append: Option<bool>,
    pub backspace: Option<BackspaceKey>,
    pub control: Option<String>,
    /// The macro file to run once the connect has started.
    pub macro_file: Option<PathBuf>,
    pub help: bool,
    pub version: bool,
}

/// `parse` for the raw process arguments. An argument that is not valid
/// Unicode is a usage error, not a panic.
pub fn parse_os<I>(args: I) -> Result<Cli, String>
where
    I: IntoIterator<Item = OsString>,
{
    let mut texts = Vec::new();
    for arg in args {
        match arg.into_string() {
            Ok(text) => texts.push(text),
            Err(raw) => {
                return Err(format!(
                    "Argument is not valid UTF-8: {}",
                    raw.to_string_lossy()
                ))
            }
        }
    }
    parse(texts)
}

pub fn parse<I, S>(args: I) -> Result<Cli, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let args: Vec<String> = args
        .into_iter()
        .map(|arg| arg.as_ref().to_string())
        .collect();
    let mut cli = Cli::default();
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].clone();
        if arg == "--" {
            index += 1;
            while index < args.len() {
                take_port(&mut cli, &args[index])?;
                index += 1;
            }
            break;
        }
        if arg == "-h" || arg == "--help" {
            cli.help = true;
            index += 1;
            continue;
        }
        if arg == "-V" || arg == "--version" {
            cli.version = true;
            index += 1;
            continue;
        }
        let (flag, inline) = split_flag(&arg);
        if is_option(&flag) {
            let value = match inline {
                Some(value) => {
                    index += 1;
                    value
                }
                None => {
                    index += 1;
                    if index >= args.len() || args[index].starts_with('-') {
                        return Err(format!("{flag} needs a value"));
                    }
                    let value = args[index].clone();
                    index += 1;
                    value
                }
            };
            apply(&mut cli, &flag, &value)?;
            continue;
        }
        if arg.starts_with('-') {
            return Err(format!("Unknown option: {arg}"));
        }
        take_port(&mut cli, &arg)?;
        index += 1;
    }
    if cli.log.is_some() && cli.log_binary.is_some() {
        return Err("--log and --log-binary cannot be used together".into());
    }
    Ok(cli)
}

fn take_port(cli: &mut Cli, port: &str) -> Result<(), String> {
    if cli.port.is_some() {
        return Err("Only one port can be given".into());
    }
    if port.is_empty() {
        return Err("Port name is empty".into());
    }
    cli.port = Some(port.to_string());
    Ok(())
}

fn is_option(flag: &str) -> bool {
    matches!(
        flag,
        "-b" | "--baud"
            | "--data"
            | "--parity"
            | "--stop"
            | "--flow"
            | "--dtr"
            | "--rts"
            | "-e"
            | "--encoding"
            | "--log"
            | "--prefix"
            | "--ambiguous-width"
            | "--theme"
            | "--reconnect"
            | "--title"
            | "--local-echo"
            | "--newline-rx"
            | "--newline-tx"
            | "--scrollback"
            | "--config"
            | "--log-binary"
            | "--log-timestamp"
            | "--log-append"
            | "--backspace"
            | "--control"
            | "--macro"
    )
}

fn split_flag(arg: &str) -> (String, Option<String>) {
    if let Some(rest) = arg.strip_prefix("--") {
        if let Some((name, value)) = rest.split_once('=') {
            return (format!("--{name}"), Some(value.to_string()));
        }
        return (arg.to_string(), None);
    }
    if let Some(rest) = arg.strip_prefix('-') {
        let mut chars = rest.chars();
        if let Some(flag) = chars.next() {
            let value: String = chars.collect();
            if !value.is_empty() {
                return (format!("-{flag}"), Some(value));
            }
        }
    }
    (arg.to_string(), None)
}

fn apply(cli: &mut Cli, flag: &str, value: &str) -> Result<(), String> {
    // An empty title is meaningful: it leaves the pane title alone.
    if value.is_empty() && flag != "--title" {
        return Err(format!("{flag} needs a value, but it is empty"));
    }
    match flag {
        "-b" | "--baud" => cli.baud = Some(parse_baud(value)?),
        "--data" => {
            cli.data_bits = Some(
                DataBits::parse(value)
                    .ok_or_else(|| format!("Data bits `{}` must be 5, 6, 7 or 8", lower(value)))?,
            )
        }
        "--parity" => {
            cli.parity =
                Some(Parity::parse(value).ok_or_else(|| {
                    format!("Parity `{}` must be none, odd or even", lower(value))
                })?)
        }
        "--stop" => {
            cli.stop_bits = Some(
                StopBits::parse(value)
                    .ok_or_else(|| format!("Stop bits `{}` must be 1 or 2", lower(value)))?,
            )
        }
        "--flow" => {
            cli.flow = Some(Flow::parse(value).ok_or_else(|| {
                format!(
                    "Flow control `{}` must be none, xonxoff or rtscts",
                    lower(value)
                )
            })?)
        }
        "--dtr" => cli.dtr = Some(switch(flag, value)?),
        "--rts" => cli.rts = Some(switch(flag, value)?),
        "-e" | "--encoding" => cli.encoding = Some(parse_encoding(value)?),
        "--log" => cli.log = Some(PathBuf::from(value)),
        "--prefix" => cli.prefix = parse_prefix(value)?,
        "--ambiguous-width" => {
            cli.ambiguous_width = Some(AmbiguousWidth::parse(value).ok_or_else(|| {
                format!("Ambiguous width `{}` must be 1, 2 or auto", lower(value))
            })?)
        }
        "--theme" => {
            cli.theme = Some(canonical_theme_name(value).ok_or_else(|| {
                format!("Theme `{}` must be one of: {}", lower(value), theme_list())
            })?)
        }
        "--reconnect" | "--local-echo" | "--log-timestamp" | "--log-append" => {
            let on = switch(flag, value)?;
            match flag {
                "--reconnect" => cli.reconnect = Some(on),
                "--local-echo" => cli.local_echo = Some(on),
                "--log-timestamp" => cli.log_timestamp = Some(on),
                _ => cli.log_append = Some(on),
            }
        }
        "--title" => cli.title = Some(value.to_string()),
        "--newline-rx" => {
            cli.newline_rx = Some(parse_receive_newline(value).ok_or_else(|| {
                format!(
                    "Receive newline `{}` must be auto, cr, crlf or lf",
                    lower(value)
                )
            })?)
        }
        "--newline-tx" => {
            cli.newline_tx = Some(parse_transmit_newline(value).ok_or_else(|| {
                format!("Transmit newline `{}` must be cr, crlf or lf", lower(value))
            })?)
        }
        "--scrollback" => cli.scrollback = Some(parse_scrollback(value)?),
        "--config" => cli.config = Some(PathBuf::from(value)),
        "--log-binary" => cli.log_binary = Some(PathBuf::from(value)),
        "--backspace" => {
            cli.backspace = Some(
                BackspaceKey::parse(value)
                    .ok_or_else(|| format!("Backspace `{}` must be bs or del", lower(value)))?,
            )
        }
        "--control" => cli.control = Some(value.to_string()),
        "--macro" => cli.macro_file = Some(PathBuf::from(value)),
        _ => return Err(format!("Unknown option: {flag}")),
    }
    Ok(())
}

fn switch(flag: &str, value: &str) -> Result<bool, String> {
    parse_switch(value).ok_or_else(|| format!("{flag} `{}` must be on or off", lower(value)))
}

fn lower(text: &str) -> String {
    text.to_ascii_lowercase()
}

/// The encoding dialog uses this too.
pub fn parse_encoding(text: &str) -> Result<SessionEncoding, String> {
    SessionEncoding::parse(text)
        .ok_or_else(|| format!("Encoding `{}` must be sjis or utf8", lower(text)))
}

pub fn parse_baud(text: &str) -> Result<u32, String> {
    let baud: u32 = text
        .parse()
        .map_err(|_| format!("Baud rate `{text}` is not a number"))?;
    if !(1..=4_000_000).contains(&baud) {
        return Err("Baud rate is out of range (1 to 4000000)".into());
    }
    Ok(baud)
}

pub fn parse_scrollback(text: &str) -> Result<usize, String> {
    let lines: usize = text
        .parse()
        .map_err(|_| format!("Scrollback `{text}` is not a number"))?;
    if lines > 100_000 {
        return Err("Scrollback is out of range (0 to 100000)".into());
    }
    Ok(lines)
}

const PREFIX_USAGE: &str = "The prefix must be ctrl-LETTER, ctrl-\\ or ctrl-] (for example ctrl-a). Other keys, such as Ctrl+[ which is Esc, cannot be told apart";

pub fn parse_prefix(text: &str) -> Result<Prefix, String> {
    let lower = text.to_ascii_lowercase();
    let body = lower
        .strip_prefix("ctrl-")
        .or_else(|| lower.strip_prefix("ctrl+"))
        .or_else(|| lower.strip_prefix("c-"))
        .or_else(|| lower.strip_prefix("c+"))
        .or_else(|| lower.strip_prefix('^'));
    let mut chars = body.unwrap_or("").chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) if ch.is_ascii_lowercase() || ch == '\\' || ch == ']' => {
            Ok(Prefix { ctrl: ch })
        }
        _ => Err(PREFIX_USAGE.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_new_switch_options_take_on_or_off() {
        let cli = parse(["COM1"]).unwrap();
        assert_eq!(
            (
                cli.reconnect,
                cli.local_echo,
                cli.log_timestamp,
                cli.log_append
            ),
            (None, None, None, None)
        );
        let cli = parse([
            "--reconnect=off",
            "--local-echo",
            "ON",
            "--log-timestamp",
            "on",
            "--log-append=OFF",
        ])
        .unwrap();
        assert_eq!(cli.reconnect, Some(false));
        assert_eq!(cli.local_echo, Some(true));
        assert_eq!(cli.log_timestamp, Some(true));
        assert_eq!(cli.log_append, Some(false));
        for flag in [
            "--reconnect",
            "--local-echo",
            "--log-timestamp",
            "--log-append",
        ] {
            let error = parse([flag, "maybe"]).unwrap_err();
            assert!(
                error.contains(flag) && error.contains("on or off"),
                "{error}"
            );
        }
    }

    #[test]
    fn parses_the_version_option() {
        assert!(!parse(["COM1"]).unwrap().version);
        assert!(parse(["--version"]).unwrap().version);
        assert!(parse(["-V"]).unwrap().version);
        assert!(!parse(["-V"]).unwrap().help);
        assert_eq!(
            version_line(),
            format!("rs-term {}", env!("CARGO_PKG_VERSION"))
        );
    }

    #[test]
    fn the_title_may_be_empty_to_disable_it() {
        assert_eq!(parse(["COM1"]).unwrap().title, None);
        let cli = parse(["--title", "{port} @ {baud}"]).unwrap();
        assert_eq!(cli.title.as_deref(), Some("{port} @ {baud}"));
        let cli = parse(["--title="]).unwrap();
        assert_eq!(cli.title.as_deref(), Some(""));
        let cli = parse(["--title", "", "COM1"]).unwrap();
        assert_eq!(cli.title.as_deref(), Some(""));
        assert_eq!(cli.port.as_deref(), Some("COM1"));
        assert!(parse(["--title"]).is_err());
    }

    #[test]
    fn parses_the_newline_options() {
        let cli = parse(["COM1"]).unwrap();
        assert_eq!((cli.newline_rx, cli.newline_tx), (None, None));
        for (text, expect) in [
            ("auto", ReceiveNewline::Auto),
            ("CR", ReceiveNewline::Cr),
            ("crlf", ReceiveNewline::CrLf),
            ("lf", ReceiveNewline::Lf),
        ] {
            let cli = parse(["--newline-rx", text]).unwrap();
            assert_eq!(cli.newline_rx, Some(expect), "{text}");
        }
        for (text, expect) in [
            ("cr", TransmitNewline::Cr),
            ("CRLF", TransmitNewline::CrLf),
            ("lf", TransmitNewline::Lf),
        ] {
            let cli = parse(["--newline-tx", text]).unwrap();
            assert_eq!(cli.newline_tx, Some(expect), "{text}");
        }
        let error = parse(["--newline-rx", "nl"]).unwrap_err();
        assert!(error.contains("auto, cr, crlf or lf"), "{error}");
        // `auto` is a receive setting only.
        let error = parse(["--newline-tx", "auto"]).unwrap_err();
        assert!(error.contains("cr, crlf or lf"), "{error}");
    }

    #[test]
    fn parses_the_scrollback_option() {
        assert_eq!(parse(["COM1"]).unwrap().scrollback, None);
        assert_eq!(parse(["--scrollback", "0"]).unwrap().scrollback, Some(0));
        assert_eq!(
            parse(["--scrollback=100000"]).unwrap().scrollback,
            Some(100_000)
        );
        for bad in ["100001", "-1", "x", "1.5"] {
            let error = parse([format!("--scrollback={bad}")]).unwrap_err();
            assert!(error.contains("Scrollback"), "{bad}: {error}");
        }
    }

    #[test]
    fn parses_the_path_options() {
        let cli = parse(["COM1"]).unwrap();
        assert_eq!(
            (cli.config, cli.log_binary, cli.macro_file),
            (None, None, None)
        );
        let cli = parse([
            "--config",
            "my.toml",
            "--log-binary=run.bin",
            "--macro",
            "boot.macro",
        ])
        .unwrap();
        assert_eq!(cli.config, Some(PathBuf::from("my.toml")));
        assert_eq!(cli.log_binary, Some(PathBuf::from("run.bin")));
        assert_eq!(cli.macro_file, Some(PathBuf::from("boot.macro")));
        for flag in ["--config", "--log-binary", "--macro", "--control"] {
            assert!(parse([flag]).is_err(), "{flag}");
            assert!(parse([format!("{flag}=")]).is_err(), "{flag}=");
        }
    }

    #[test]
    fn the_binary_log_and_the_text_log_exclude_each_other() {
        let error = parse(["--log", "a.log", "--log-binary", "a.bin"]).unwrap_err();
        assert!(
            error.contains("--log") && error.contains("--log-binary"),
            "{error}"
        );
        let error = parse(["--log-binary=a.bin", "--log=a.log"]).unwrap_err();
        assert!(error.contains("cannot be used together"), "{error}");
        assert!(parse(["--log", "a.log", "--log-timestamp", "on"]).is_ok());
    }

    #[test]
    fn parses_the_backspace_and_control_options() {
        assert_eq!(parse(["COM1"]).unwrap().backspace, None);
        assert_eq!(
            parse(["--backspace", "del"]).unwrap().backspace,
            Some(BackspaceKey::Del)
        );
        assert_eq!(
            parse(["--backspace=BS"]).unwrap().backspace,
            Some(BackspaceKey::Bs)
        );
        let error = parse(["--backspace", "ctrl-h"]).unwrap_err();
        assert!(error.contains("bs or del"), "{error}");
        assert_eq!(parse(["COM1"]).unwrap().control, None);
        assert_eq!(
            parse(["--control", "bench1"]).unwrap().control.as_deref(),
            Some("bench1")
        );
    }

    #[test]
    fn help_lists_every_option_and_every_command_key() {
        for option in [
            "--version",
            "--reconnect",
            "--title",
            "--local-echo",
            "--newline-rx",
            "--newline-tx",
            "--scrollback",
            "--config",
            "--log-binary",
            "--log-timestamp",
            "--log-append",
            "--backspace",
            "--control",
            "--macro",
        ] {
            assert!(HELP.contains(option), "{option}");
        }
        let keys = HELP
            .split_once("Keys after the prefix:")
            .map(|(_, keys)| keys)
            .expect("the keys section");
        for spec in crate::keys::COMMANDS {
            let line = format!("  {:<5}{}", spec.key_text(), spec.help);
            assert!(keys.contains(&line), "{line}");
        }
    }

    #[test]
    fn parses_the_serial_command_line() {
        let cli = parse([
            "COM3", "-b", "9600", "--data", "7", "--parity", "even", "--stop", "2", "--flow",
            "rtscts", "-e", "sjis", "--log", "run.log",
        ])
        .unwrap();
        assert_eq!(cli.port.as_deref(), Some("COM3"));
        assert_eq!(cli.baud, Some(9600));
        assert_eq!(cli.data_bits, Some(DataBits::Seven));
        assert_eq!(cli.parity, Some(Parity::Even));
        assert_eq!(cli.stop_bits, Some(StopBits::Two));
        assert_eq!(cli.flow, Some(Flow::RtsCts));
        assert_eq!(cli.encoding, Some(SessionEncoding::ShiftJis));
        assert_eq!(cli.log.unwrap(), PathBuf::from("run.log"));
        assert_eq!(cli.prefix.ctrl, 'a');
    }

    #[test]
    fn parses_the_dtr_and_rts_options() {
        let cli = parse(["COM1"]).unwrap();
        assert_eq!((cli.dtr, cli.rts), (None, None));
        let cli = parse(["--dtr", "on", "--rts=OFF"]).unwrap();
        assert_eq!((cli.dtr, cli.rts), (Some(true), Some(false)));
        let error = parse(["--dtr", "high"]).unwrap_err();
        assert!(error.contains("on or off"), "{error}");
    }

    #[test]
    fn parses_the_theme_option() {
        assert_eq!(parse(["COM1"]).unwrap().theme, None);
        assert_eq!(parse(["--theme", "light"]).unwrap().theme, Some("light"));
        assert_eq!(parse(["--theme=Classic-Dark"]).unwrap().theme, Some("dark"));
        assert_eq!(
            parse(["--theme", "tokyo-night-day"]).unwrap().theme,
            Some("tokyo-night-light")
        );
        let error = parse(["--theme", "pink"]).unwrap_err();
        assert!(
            error.contains("`pink`") && error.contains("nord"),
            "{error}"
        );
    }

    #[test]
    fn help_lists_every_theme() {
        for name in rs_term_core::theme_names() {
            assert!(HELP.contains(name), "{name}");
        }
    }

    #[test]
    fn parses_the_ambiguous_width_option() {
        assert_eq!(parse(["COM1"]).unwrap().ambiguous_width, None);
        for (text, expect) in [
            ("1", AmbiguousWidth::One),
            ("2", AmbiguousWidth::Two),
            ("auto", AmbiguousWidth::Auto),
            ("AUTO", AmbiguousWidth::Auto),
        ] {
            let cli = parse(["--ambiguous-width", text]).unwrap();
            assert_eq!(cli.ambiguous_width, Some(expect), "{text}");
        }
        let cli = parse(["--ambiguous-width=2", "COM1"]).unwrap();
        assert_eq!(cli.ambiguous_width, Some(AmbiguousWidth::Two));
        let error = parse(["--ambiguous-width", "3"]).unwrap_err();
        assert!(error.contains("must be 1, 2 or auto"), "{error}");
        assert!(parse(["--ambiguous-width"]).is_err());
    }

    #[test]
    fn flags_may_precede_the_port_and_utf8_is_accepted() {
        let cli = parse(["--baud=19200", "-e", "utf8", "/dev/ttyUSB0"]).unwrap();
        assert_eq!(cli.port.as_deref(), Some("/dev/ttyUSB0"));
        assert_eq!(cli.baud, Some(19_200));
        assert_eq!(cli.encoding, Some(SessionEncoding::Utf8));
    }

    #[test]
    fn missing_port_is_the_picker() {
        let cli = parse(["--flow", "xonxoff"]).unwrap();
        assert!(cli.port.is_none());
        assert_eq!(cli.flow, Some(Flow::XonXoff));
    }

    #[test]
    fn unknown_flag_and_a_second_port_fail() {
        assert!(parse(["--nope"]).unwrap_err().contains("Unknown option"));
        assert!(parse(["COM1", "COM2"]).is_err());
        assert!(parse(["--prefix", "shift-a"]).is_err());
    }

    #[test]
    fn prefix_can_be_ctrl_b() {
        let cli = parse(["--prefix", "C-b"]).unwrap();
        assert_eq!(cli.prefix.ctrl, 'b');
        assert!(parse(["-h"]).unwrap().help);
    }

    #[test]
    fn prefix_accepts_letters_backslash_and_bracket_only() {
        for (spec, ctrl) in [
            ("ctrl-a", 'a'),
            ("ctrl+a", 'a'),
            ("C-z", 'z'),
            ("C-Z", 'z'),
            ("ctrl+\\", '\\'),
            ("ctrl-]", ']'),
        ] {
            assert_eq!(parse_prefix(spec).unwrap().ctrl, ctrl, "{spec}");
            assert!(parse(["--prefix", spec]).is_ok(), "{spec}");
        }
        for spec in [
            "ctrl-3", "ctrl-[", "ctrl-?", "ctrl-@", "ctrl-^", "ctrl-_", "ctrl-1", "ctrl- ",
            "ctrl--", "ctrl-", "ctrl-ab", "a",
        ] {
            let error = parse(["--prefix", spec]).unwrap_err();
            assert!(error.contains("prefix"), "{spec}: {error}");
        }
    }

    #[cfg(unix)]
    fn not_unicode() -> OsString {
        use std::os::unix::ffi::OsStringExt;
        OsString::from_vec(vec![b'/', b'd', 0xFF, 0xFE])
    }

    #[cfg(windows)]
    fn not_unicode() -> OsString {
        use std::os::windows::ffi::OsStringExt;
        OsString::from_wide(&[0x2F, 0xD800])
    }

    #[test]
    fn a_non_unicode_argument_is_a_usage_error() {
        let error = parse_os([OsString::from("-b"), not_unicode()]).unwrap_err();
        assert!(error.contains("UTF-8"), "{error}");
        let error = parse_os([not_unicode()]).unwrap_err();
        assert!(error.contains("UTF-8"), "{error}");
    }

    #[test]
    fn help_and_usage_errors_are_ascii_english() {
        assert!(HELP.is_ascii() && PREFIX_USAGE.is_ascii());
        for args in [
            vec!["--nope"],
            vec!["--data", "9"],
            vec!["--parity", "x"],
            vec!["--stop", "3"],
            vec!["--flow", "x"],
            vec!["-e", "x"],
            vec!["-b", "abc"],
            vec!["-b", "0"],
            vec!["-b"],
            vec!["COM1", "COM2"],
            vec!["--prefix", "x"],
            vec!["--ambiguous-width", "3"],
        ] {
            let error = parse(args.clone()).unwrap_err();
            assert!(error.is_ascii(), "{args:?}: {error}");
        }
    }

    #[test]
    fn plain_os_arguments_parse_like_strings() {
        let cli = parse_os(["--baud=9600", "COM3"].map(OsString::from)).unwrap();
        assert_eq!(cli.baud, Some(9600));
        assert_eq!(cli.port.as_deref(), Some("COM3"));
    }

    #[test]
    fn parses_the_ctl_subcommand() {
        assert_eq!(parse_ctl(&["--list"]), Ok(Ctl::List));
        assert_eq!(parse_ctl(&["--help"]), Ok(Ctl::Help));
        assert_eq!(
            parse_ctl(&["bench1", "sendln", "AT", "I"]),
            Ok(Ctl::Request {
                name: "bench1".into(),
                line: "sendln AT I".into()
            })
        );
        assert!(parse_ctl(&[]).is_err());
        assert!(parse_ctl(&["bench1"]).is_err());
        assert!(parse_ctl(&["--bogus"]).is_err());
        assert!(parse_ctl(&["--list", "x"]).is_err());
        assert!(parse_ctl(&["bench1", "send", "a\nb"]).is_err());
        assert!(CTL_HELP.is_ascii());
        assert!(CTL_HELP.lines().all(|line| line.len() <= 80));
    }
}
