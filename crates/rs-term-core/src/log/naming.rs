use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};

use crate::error::LogError;

pub fn validate_log_name(name: &str) -> Result<(), LogError> {
    if name.is_empty()
        || name.chars().any(|ch| ch.is_control())
        || name.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
        || name.contains("..")
        || name.ends_with(' ')
        || name.ends_with('.')
    {
        return Err(LogError::InvalidName(name.to_string()));
    }
    let stem = name.split('.').next().unwrap_or(name);
    let upper = stem.to_ascii_uppercase();
    const RESERVED: &[&str] = &["CON", "PRN", "AUX", "NUL"];
    if RESERVED.contains(&upper.as_str()) {
        return Err(LogError::InvalidName(name.to_string()));
    }
    if let Some(rest) = upper
        .strip_prefix("COM")
        .or_else(|| upper.strip_prefix("LPT"))
    {
        if rest.len() == 1 && rest.as_bytes()[0].is_ascii_digit() && rest != "0" {
            return Err(LogError::InvalidName(name.to_string()));
        }
    }
    Ok(())
}

pub fn port_token(path: &str) -> String {
    path.rsplit(['\\', '/']).next().unwrap_or(path).to_string()
}

pub fn suggested_log_path(directory: &Path, template: &str, port: &str) -> PathBuf {
    directory.join(expand_log_name(template, port, Local::now()))
}

/// Like `suggested_log_path`, with the extension changed to `.bin`.
pub fn suggested_binary_log_path(directory: &Path, template: &str, port: &str) -> PathBuf {
    let mut path = suggested_log_path(directory, template, port);
    path.set_extension("bin");
    path
}

/// What `{port}` becomes when no port is selected (an empty path), so the
/// default name is never `_20261112_093000.log`.
pub const NO_PORT_TOKEN: &str = "rs-term";

pub fn expand_log_name(template: &str, port: &str, when: DateTime<Local>) -> String {
    let token = match port_token(port) {
        token if token.is_empty() => NO_PORT_TOKEN.to_string(),
        token => token,
    };
    template
        .replace("{port}", &token)
        .replace("{date}", &when.format("%Y%m%d").to_string())
        .replace("{time}", &when.format("%H%M%S").to_string())
}
