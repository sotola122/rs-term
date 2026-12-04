//! Is a serial device held by another process?
//!
//! Used while a session waits to take a port back (hand-over and automatic
//! reconnect): the port is reopened once the device is there and nobody
//! else has it open. Where the OS cannot say (Windows), the open decides.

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

/// What can be told about a device being there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Presence {
    Present,
    // Only the path check of the other platforms proves absence.
    #[cfg_attr(windows, allow(dead_code))]
    Missing,
    /// Not told: the OS listing failed or does not name the device. A freshly
    /// plugged adapter can lag behind the listing, so this is no proof of
    /// absence.
    // Only the Windows listing produces it.
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    Unknown,
}

/// Whether a waiting session should open the port now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Readiness {
    /// The device is there and no other process holds it.
    Ready,
    /// It is missing or held by another process: wait.
    NotReady,
    /// Nothing says it is there, nothing says it is not (Windows listing).
    /// The open decides, so it is tried now and then.
    Unsure,
}

/// Whether the device exists. Linux: the path exists. Windows: `list_ports`
/// names it; anything else is `Unknown`, never `Missing`.
fn port_presence(path: &str) -> Presence {
    #[cfg(windows)]
    {
        presence_in_listing(path, || {
            super::list_ports()
                .ok()
                .map(|ports| ports.into_iter().map(|port| port.path).collect())
        })
    }
    #[cfg(not(windows))]
    {
        if std::path::Path::new(path).exists() {
            Presence::Present
        } else {
            Presence::Missing
        }
    }
}

/// `Present` when the port listing from `list` (`None` when it failed) names
/// `path`, else `Unknown`: the listing is advisory.
#[cfg(any(windows, test))]
pub(super) fn presence_in_listing(
    path: &str,
    list: impl FnOnce() -> Option<Vec<String>>,
) -> Presence {
    let wanted = com_name(path);
    let listed = list().is_some_and(|ports| {
        ports
            .iter()
            .any(|port| com_name(port).eq_ignore_ascii_case(wanted))
    });
    if listed {
        Presence::Present
    } else {
        Presence::Unknown
    }
}

/// `COM10` for `\\.\COM10`, the spelling Windows needs above COM9.
#[cfg(any(windows, test))]
fn com_name(path: &str) -> &str {
    path.strip_prefix(r"\\.\").unwrap_or(path)
}

/// Whether the device is there and free of other processes (`Ready`), is
/// not (`NotReady`), or cannot be told (`Unsure`).
pub(crate) fn port_ready(path: &str) -> Readiness {
    readiness(port_presence(path), port_in_use_by_other(path))
}

pub(super) fn readiness(presence: Presence, in_use: InUse) -> Readiness {
    match (presence, in_use) {
        (Presence::Missing, _) | (_, InUse::Busy) => Readiness::NotReady,
        (Presence::Unknown, _) => Readiness::Unsure,
        (Presence::Present, _) => Readiness::Ready,
    }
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
