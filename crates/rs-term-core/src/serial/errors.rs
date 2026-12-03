use std::io;

use crate::error::PortError;

pub(crate) fn named(field: &str, error: serialport::Error) -> PortError {
    PortError::Io {
        message: format!("Port rejected {field} (OS: {})", error.description),
    }
}

/// `serialport` errors in English. The OS text stays in parentheses so the
/// cause can still be searched.
///
/// POSIX `EBUSY` and a failed `TIOCEXCL` / `flock` are both `NoDevice`, with
/// the OS sentence still saying "busy" or "lock" (`serialport` 4.10
/// `posix/error.rs`). That must not be translated as a missing port.
pub(crate) fn serial_error_text(kind: &serialport::ErrorKind, description: &str) -> String {
    open_error_text(kind, description, false)
}

/// As `serial_error_text`. `access_denied` says the open failed with
/// `ERROR_ACCESS_DENIED`, which `serialport` folds into `NoDevice` together
/// with "not found" and keeps only as localized text. On Windows that is how
/// a port held by another process looks, so it is reported as in use.
pub(crate) fn open_error_text(
    kind: &serialport::ErrorKind,
    description: &str,
    access_denied: bool,
) -> String {
    if access_denied || is_in_use(kind, description) {
        return with_os("Port is busy (opened by another process)", description);
    }
    let what = match kind {
        serialport::ErrorKind::NoDevice => "Port not found (unplugged or wrong name)",
        serialport::ErrorKind::InvalidInput => "Port rejected the settings",
        serialport::ErrorKind::Io(io::ErrorKind::NotFound) => "Port not found",
        serialport::ErrorKind::Io(io::ErrorKind::PermissionDenied) => {
            "Access denied (another app may be using the port)"
        }
        serialport::ErrorKind::Io(io::ErrorKind::TimedOut) => "Port not responding (timeout)",
        serialport::ErrorKind::Io(_) => "I/O error",
        serialport::ErrorKind::Unknown => "Unknown error",
    };
    with_os(what, description)
}

fn with_os(what: &str, description: &str) -> String {
    if description.is_empty() {
        what.to_string()
    } else {
        format!("{what} (OS: {description})")
    }
}

fn is_in_use(kind: &serialport::ErrorKind, description: &str) -> bool {
    let lower = description.to_ascii_lowercase();
    if lower.contains("busy") || lower.contains("ebusy") || lower.contains("lock") {
        return true;
    }
    matches!(kind, serialport::ErrorKind::Io(io::ErrorKind::ResourceBusy))
}

/// An open error. `serialport` drops the OS error code, so for `NoDevice`
/// the path is probed once more to see whether the OS says "access denied".
pub(crate) fn map_open_error(path: &str, error: serialport::Error) -> PortError {
    let denied = matches!(error.kind, serialport::ErrorKind::NoDevice) && probe_access_denied(path);
    PortError::Io {
        message: open_error_text(&error.kind, &error.description, denied),
    }
}

/// True for the errors a port held by another process gives on Windows:
/// `PermissionDenied`, or raw OS error 5 (`ERROR_ACCESS_DENIED`).
#[cfg(windows)]
pub(crate) fn is_access_denied(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::PermissionDenied || error.raw_os_error() == Some(5)
}

#[cfg(windows)]
pub(super) fn probe_access_denied(path: &str) -> bool {
    let device = if path.starts_with(r"\\") {
        path.to_string()
    } else {
        format!(r"\\.\{path}")
    };
    match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(device)
    {
        Ok(_) => false,
        Err(error) => is_access_denied(&error),
    }
}

#[cfg(not(windows))]
fn probe_access_denied(_path: &str) -> bool {
    false
}

pub(crate) fn map_serial_error(error: serialport::Error) -> PortError {
    PortError::Io {
        message: serial_error_text(&error.kind, &error.description),
    }
}
