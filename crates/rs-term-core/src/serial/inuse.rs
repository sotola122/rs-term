//! Is a serial device held by another process?
//!
//! Used while a session waits to take a port back (hand-over and automatic
//! reconnect): the port is reopened only once the device is there and nobody
//! else has it open.

#[cfg(target_os = "linux")]
use std::path::Path;

/// Whether another process has a device open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InUse {
    /// No other process was found holding it.
    Free,
    /// Another process has it open.
    Busy,
    /// It cannot be told on this OS (or `/proc` is unreadable). Opening the
    /// port is the test then: a port held elsewhere refuses to open.
    Unknown,
}

/// Whether a process other than this one has the device at `path` open.
///
/// Linux: the `/proc/<pid>/fd` links of every process are compared with the
/// canonical device path. Our own pid and entries that cannot be read
/// (other users' processes) are skipped. Windows has no such list, so the
/// answer is always `Unknown`; opening a held COM port fails with the
/// "in use" error, which a retry loop treats as busy.
pub fn port_in_use_by_other(path: &str) -> InUse {
    #[cfg(target_os = "linux")]
    {
        match std::fs::canonicalize(path) {
            Ok(target) => scan_proc(Path::new("/proc"), &target, std::process::id()),
            Err(_) => InUse::Unknown,
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        InUse::Unknown
    }
}

/// The device exists. Linux: the path exists. Windows: `list_ports` names it.
pub(crate) fn port_present(path: &str) -> bool {
    #[cfg(windows)]
    {
        let wanted = com_name(path);
        super::list_ports()
            .map(|ports| {
                ports
                    .iter()
                    .any(|port| com_name(&port.path).eq_ignore_ascii_case(wanted))
            })
            .unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        std::path::Path::new(path).exists()
    }
}

/// `COM10` for `\\.\COM10`, the spelling Windows needs above COM9.
#[cfg(windows)]
fn com_name(path: &str) -> &str {
    path.strip_prefix(r"\\.\").unwrap_or(path)
}

/// The device is there and no other process holds it.
pub(crate) fn port_ready(path: &str) -> bool {
    port_present(path) && port_in_use_by_other(path) != InUse::Busy
}

/// Scan `<proc_root>/<pid>/fd` for a link to `target`. `Unknown` when the
/// process list itself cannot be read.
#[cfg(target_os = "linux")]
pub(super) fn scan_proc(proc_root: &Path, target: &Path, own_pid: u32) -> InUse {
    let Ok(processes) = std::fs::read_dir(proc_root) else {
        return InUse::Unknown;
    };
    for process in processes.flatten() {
        let name = process.file_name();
        let Some(pid) = name.to_str().and_then(|text| text.parse::<u32>().ok()) else {
            continue;
        };
        if pid == own_pid {
            continue;
        }
        // A process that exited meanwhile, or one of another user, has no
        // readable fd directory; it is skipped.
        let Ok(descriptors) = std::fs::read_dir(process.path().join("fd")) else {
            continue;
        };
        let holds = descriptors
            .flatten()
            .any(|fd| std::fs::read_link(fd.path()).is_ok_and(|link| link == target));
        if holds {
            return InUse::Busy;
        }
    }
    InUse::Free
}
