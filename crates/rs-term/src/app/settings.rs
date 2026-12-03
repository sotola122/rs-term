//! Loading the settings file and deriving the startup serial parameters and message.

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

pub(super) fn load_settings() -> (Settings, Option<String>) {
    let Some(path) = settings_path_from_env() else {
        return (Settings::default(), None);
    };
    if !path.exists() {
        return (Settings::default(), None);
    }
    match load_settings_file(&path) {
        Ok(settings) => (settings, None),
        Err(error) => (
            Settings::default(),
            Some(format!("Cannot load settings.toml: {error}")),
        ),
    }
}

pub(super) fn params_from(settings: &Settings, cli: &Cli, path: String) -> SerialParams {
    SerialParams {
        path,
        baud_rate: cli.baud.unwrap_or(settings.serial.baud_rate),
        data_bits: cli.data_bits.unwrap_or(settings.serial.data_bits),
        parity: cli.parity.unwrap_or(settings.serial.parity),
        stop_bits: cli.stop_bits.unwrap_or(settings.serial.stop_bits),
        flow: cli.flow.unwrap_or(settings.serial.flow),
        dtr: cli.dtr.unwrap_or(settings.serial.dtr),
        rts: cli.rts.unwrap_or(settings.serial.rts),
        read_timeout: Duration::from_millis(settings.serial.read_timeout_ms),
    }
}
