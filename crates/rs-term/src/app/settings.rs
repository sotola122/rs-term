//! Loading the settings file, applying the command-line overrides, and
//! deriving the startup serial parameters and message.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rs_term_core::{
    load_settings_file, settings_path_from_env, Message, SerialParams, Settings, Severity,
};

use crate::cli::Cli;

/// The startup messages as one: texts joined, colored by the most severe.
pub(super) fn combine_startup(messages: Vec<Message>) -> Option<Message> {
    let rank = |severity: Severity| match severity {
        Severity::Info => 0,
        Severity::Warn => 1,
        Severity::Error => 2,
    };
    let severity = messages
        .iter()
        .map(|message| message.severity)
        .max_by_key(|severity| rank(*severity))?;
    let text: Vec<&str> = messages
        .iter()
        .map(|message| message.text.as_str())
        .collect();
    Some(Message {
        severity,
        text: text.join("  "),
    })
}

/// A successful connect clears the note. The startup message survives it
/// only while it is still the one on screen (no later action replaced it).
pub(super) fn keep_startup(
    current: Option<&Message>,
    startup: Option<&Message>,
) -> Option<Message> {
    match (current, startup) {
        (Some(current), Some(startup)) if current == startup => Some(startup.clone()),
        _ => None,
    }
}

/// What loading the settings file produced.
pub(super) struct LoadedSettings {
    pub settings: Settings,
    /// Why the file could not be used (the defaults stand in), for the status line.
    pub note: Option<String>,
    /// The file the settings came from or would be saved to: `--config`, else
    /// the default path. `None` when no home directory is known.
    pub path: Option<PathBuf>,
}

/// Loads `--config PATH`, or else the default settings file. A missing default
/// file is normal (built-in defaults); a missing `--config` file is an error.
pub(super) fn load_settings(config: Option<&Path>) -> LoadedSettings {
    let explicit = config.is_some();
    let path = config
        .map(Path::to_path_buf)
        .or_else(settings_path_from_env);
    let Some(file) = path.as_deref() else {
        return LoadedSettings {
            settings: Settings::default(),
            note: None,
            path,
        };
    };
    if !explicit && !file.exists() {
        return LoadedSettings {
            settings: Settings::default(),
            note: None,
            path,
        };
    }
    let name = if explicit {
        file.display().to_string()
    } else {
        "settings.toml".into()
    };
    match load_settings_file(file) {
        Ok(settings) => LoadedSettings {
            settings,
            note: None,
            path,
        },
        Err(error) => LoadedSettings {
            settings: Settings::default(),
            note: Some(format!("Cannot load {name}: {error}")),
            path,
        },
    }
}

/// Puts every command-line option that was given over the loaded settings, so
/// the result is the effective configuration for the whole run.
pub(super) fn apply_cli(settings: &mut Settings, cli: &Cli) {
    let serial = &mut settings.serial;
    set(&mut serial.baud_rate, cli.baud);
    set(&mut serial.data_bits, cli.data_bits);
    set(&mut serial.parity, cli.parity);
    set(&mut serial.stop_bits, cli.stop_bits);
    set(&mut serial.flow, cli.flow);
    set(&mut serial.dtr, cli.dtr);
    set(&mut serial.rts, cli.rts);
    set(&mut serial.reconnect, cli.reconnect);
    set(&mut settings.encoding, cli.encoding);
    set(&mut settings.newline.receive, cli.newline_rx);
    set(&mut settings.newline.transmit, cli.newline_tx);
    let terminal = &mut settings.terminal;
    set(&mut terminal.ambiguous_width, cli.ambiguous_width);
    set(&mut terminal.local_echo, cli.local_echo);
    set(&mut terminal.scrollback, cli.scrollback);
    set(&mut terminal.backspace, cli.backspace);
    if let Some(theme) = cli.theme {
        terminal.palette = theme.to_string();
    }
    if let Some(title) = &cli.title {
        terminal.title = title.clone();
    }
    set(&mut settings.log.timestamp, cli.log_timestamp);
    set(&mut settings.log.append, cli.log_append);
    if let Some(name) = &cli.control {
        settings.control.name = name.clone();
    }
}

/// `target` becomes `value` when one was given.
fn set<T>(target: &mut T, value: Option<T>) {
    if let Some(value) = value {
        *target = value;
    }
}

/// The serial parameters for `path` from the effective settings.
pub(super) fn params_from(settings: &Settings, path: String) -> SerialParams {
    SerialParams {
        path,
        baud_rate: settings.serial.baud_rate,
        data_bits: settings.serial.data_bits,
        parity: settings.serial.parity,
        stop_bits: settings.serial.stop_bits,
        flow: settings.serial.flow,
        dtr: settings.serial.dtr,
        rts: settings.serial.rts,
        read_timeout: Duration::from_millis(settings.serial.read_timeout_ms),
    }
}
