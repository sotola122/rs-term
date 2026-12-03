//! Received-data log.
//!
//! Binary is the raw chunk before decode. Text is the handler callback stream
//! after decode and receive-newline conversion. A write error moves the
//! session to `Failed` and does not roll back the screen.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, Local};

use crate::error::LogError;
use crate::screen::TextAtom;

mod naming;
mod rotate;
#[cfg(test)]
mod tests;

pub use naming::{
    expand_log_name, port_token, suggested_binary_log_path, suggested_log_path, validate_log_name,
};
use rotate::rotate_files;

const FLUSH_EVERY: usize = 64 * 1024;
/// A quiet line still reaches the disk this long after the last flush
/// (review N6). The 64 KiB bound is unchanged.
const FLUSH_AFTER: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogSession {
    Stopped,
    Running(LogTarget),
    Failed {
        target: LogTarget,
        message: String,
        last_flushed: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogTarget {
    Binary {
        path: PathBuf,
        append: bool,
        rotate: Rotate,
    },
    Text {
        path: PathBuf,
        append: bool,
        rotate: Rotate,
        plain: bool,
        timestamp: Option<Timestamp>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Timestamp {
    LocalFixed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rotate {
    pub max_bytes: u64,
    pub keep: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogCommand {
    Start(LogTarget),
    Stop,
}

pub(crate) struct LogEngine {
    state: LogSession,
    file: Option<File>,
    /// `path.lock`, held with an OS file lock while the log is open. A crash
    /// releases the OS lock, so a leftover file does not block the path
    /// forever (review N27).
    lock: Option<(PathBuf, File)>,
    buffer: Vec<u8>,
    flushed_at: Instant,
    written: u64,
    last_flushed: u64,
    at_line_start: bool,
    /// The time source of the line timestamps; tests replace it.
    clock: fn() -> DateTime<Local>,
}

impl Default for LogEngine {
    fn default() -> Self {
        Self {
            state: LogSession::Stopped,
            file: None,
            lock: None,
            buffer: Vec::new(),
            flushed_at: Instant::now(),
            written: 0,
            last_flushed: 0,
            at_line_start: true,
            clock: Local::now,
        }
    }
}

impl Drop for LogEngine {
    /// Closing the session or quitting writes the buffer first (review N5).
    fn drop(&mut self) {
        let _ = self.flush();
        self.release_files();
    }
}

impl LogEngine {
    pub(crate) fn state(&self) -> &LogSession {
        &self.state
    }

    /// Flush a buffer that has waited `FLUSH_AFTER` while running.
    pub(crate) fn tick(&mut self) {
        if matches!(self.state, LogSession::Running(_))
            && !self.buffer.is_empty()
            && self.flushed_at.elapsed() >= FLUSH_AFTER
        {
            if let Err(error) = self.flush() {
                self.fail(error);
            }
        }
    }

    pub(crate) fn command(&mut self, command: LogCommand) -> Result<(), LogError> {
        match command {
            LogCommand::Start(target) => self.start(target),
            LogCommand::Stop => {
                let _ = self.flush();
                self.release_files();
                self.state = LogSession::Stopped;
                self.buffer.clear();
                self.written = 0;
                self.at_line_start = true;
                Ok(())
            }
        }
    }

    pub(crate) fn record_binary(&mut self, bytes: &[u8]) {
        if !matches!(self.state, LogSession::Running(LogTarget::Binary { .. })) {
            return;
        }
        self.push(bytes);
    }

    pub(crate) fn record_text(&mut self, atoms: &[TextAtom]) {
        let (plain, timestamp) = match &self.state {
            LogSession::Running(LogTarget::Text {
                plain, timestamp, ..
            }) => (*plain, *timestamp),
            _ => return,
        };
        let mut encoded = Vec::new();
        for atom in atoms {
            match atom {
                TextAtom::Char(ch) => {
                    if plain && is_dropped_plain(*ch) {
                        continue;
                    }
                    self.write_char(&mut encoded, *ch, timestamp);
                }
                // Only LF starts a new line for the timestamp. A lone CR
                // overwrites the same line on screen (review N16).
                TextAtom::Cr => encoded.push(b'\r'),
                TextAtom::Lf => {
                    encoded.push(b'\n');
                    self.at_line_start = true;
                }
                TextAtom::Bs => {
                    if !plain {
                        self.write_char(&mut encoded, '\u{0008}', timestamp);
                    }
                }
                TextAtom::Tab => {
                    if !plain {
                        self.write_char(&mut encoded, '\t', timestamp);
                    }
                }
            }
        }
        self.push(&encoded);
    }

    fn write_char(&mut self, out: &mut Vec<u8>, ch: char, timestamp: Option<Timestamp>) {
        if self.at_line_start {
            if timestamp == Some(Timestamp::LocalFixed) {
                out.extend(local_stamp((self.clock)()).as_bytes());
            }
            self.at_line_start = false;
        }
        let mut buf = [0u8; 4];
        out.extend(ch.encode_utf8(&mut buf).as_bytes());
    }

    fn start(&mut self, target: LogTarget) -> Result<(), LogError> {
        match &self.state {
            LogSession::Running(current) if same_target(current, &target) => {
                return Ok(());
            }
            LogSession::Running(_) | LogSession::Failed { .. } => {
                return Err(LogError::AlreadyRunning);
            }
            LogSession::Stopped => {}
        }
        validate_log_name(&file_name(&target)?)?;
        let path = target_path(&target);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| LogError::Io {
                message: error.to_string(),
            })?;
        }
        let lock_path = lock_path_for(&path);
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|error| LogError::Io {
                message: error.to_string(),
            })?;
        lock.try_lock().map_err(|_| LogError::Busy)?;
        let append = target_append(&target);
        let mut options = OpenOptions::new();
        options.create(true).write(true);
        if append {
            options.append(true);
        } else {
            options.truncate(true);
        }
        let file = options.open(&path).map_err(|error| {
            let _ = lock.unlock();
            let _ = fs::remove_file(&lock_path);
            LogError::Io {
                message: error.to_string(),
            }
        })?;
        self.written = if append {
            file.metadata().map(|meta| meta.len()).unwrap_or(0)
        } else {
            0
        };
        self.last_flushed = self.written;
        self.file = Some(file);
        self.lock = Some((lock_path, lock));
        self.buffer.clear();
        self.flushed_at = Instant::now();
        self.at_line_start = true;
        self.state = LogSession::Running(target);
        Ok(())
    }

    fn push(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if self.needs_rotate(bytes.len() as u64) {
            if let Err(error) = self.flush() {
                self.fail(error);
                return;
            }
            if let Err(error) = self.rotate() {
                self.fail(error);
                return;
            }
        }
        self.buffer.extend_from_slice(bytes);
        if matches!(self.state, LogSession::Running(_)) {
            self.flush_if_full();
        }
    }

    fn needs_rotate(&self, incoming: u64) -> bool {
        let max = match &self.state {
            LogSession::Running(target) => target_rotate(target).max_bytes,
            _ => return false,
        };
        let pending = self.written.saturating_add(self.buffer.len() as u64);
        pending > 0 && pending.saturating_add(incoming) > max
    }

    fn flush_if_full(&mut self) {
        if self.buffer.len() >= FLUSH_EVERY {
            if let Err(error) = self.flush() {
                self.fail(error);
            }
        }
    }

    fn flush(&mut self) -> Result<(), String> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let Some(file) = self.file.as_mut() else {
            return Ok(());
        };
        file.write_all(&self.buffer)
            .map_err(|error| error.to_string())?;
        let flushed = self.buffer.len() as u64;
        self.buffer.clear();
        self.flushed_at = Instant::now();
        self.written = self.written.saturating_add(flushed);
        self.last_flushed = self.written;
        file.flush().map_err(|error| error.to_string())?;
        Ok(())
    }

    fn rotate(&mut self) -> Result<(), String> {
        let (path, keep) = match &self.state {
            LogSession::Running(target) => (target_path(target), target_rotate(target).keep),
            _ => return Ok(()),
        };
        self.file.take();
        rotate_files(&path, keep)?;
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&path)
            .map_err(|error| error.to_string())?;
        self.file = Some(file);
        self.written = 0;
        self.last_flushed = 0;
        Ok(())
    }

    fn fail(&mut self, message: String) {
        let target = match &self.state {
            LogSession::Running(target) => target.clone(),
            LogSession::Failed { target, .. } => target.clone(),
            LogSession::Stopped => return,
        };
        self.file.take();
        self.state = LogSession::Failed {
            target,
            message,
            last_flushed: self.last_flushed,
        };
    }

    fn release_files(&mut self) {
        self.file.take();
        if let Some((path, lock)) = self.lock.take() {
            let _ = lock.unlock();
            drop(lock);
            let _ = fs::remove_file(&path);
        }
    }
}

fn same_target(current: &LogTarget, next: &LogTarget) -> bool {
    matches!(
        (current, next),
        (LogTarget::Binary { path: a, .. }, LogTarget::Binary { path: b, .. })
        | (LogTarget::Text { path: a, .. }, LogTarget::Text { path: b, .. })
        if a == b
    )
}

fn target_path(target: &LogTarget) -> PathBuf {
    match target {
        LogTarget::Binary { path, .. } | LogTarget::Text { path, .. } => path.clone(),
    }
}

fn target_append(target: &LogTarget) -> bool {
    match target {
        LogTarget::Binary { append, .. } | LogTarget::Text { append, .. } => *append,
    }
}

fn target_rotate(target: &LogTarget) -> Rotate {
    match target {
        LogTarget::Binary { rotate, .. } | LogTarget::Text { rotate, .. } => *rotate,
    }
}

fn file_name(target: &LogTarget) -> Result<String, LogError> {
    target_path(target)
        .file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.to_string())
        .ok_or_else(|| LogError::InvalidName(target_path(target).display().to_string()))
}

fn local_stamp(when: DateTime<Local>) -> String {
    when.format("%Y-%m-%d %H:%M:%S ").to_string()
}

fn lock_path_for(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".lock");
    PathBuf::from(name)
}

fn is_dropped_plain(ch: char) -> bool {
    ch.is_ascii() && (ch.is_ascii_control() || ch == '\u{7f}')
}
