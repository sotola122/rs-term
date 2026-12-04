//! Starting and stopping the logs.

use std::path::PathBuf;

use rs_term_core::{
    log_dir_from_env, suggested_binary_log_path, suggested_log_path, LogCommand, LogSession,
    LogTarget, Message, Rotate, Timestamp,
};

use super::{App, Modal};

impl App {
    /// Prefix `l`: asks for the path of a text log, suggesting a name.
    pub(super) fn ask_log(&mut self) {
        if self.log_running() {
            return;
        }
        let dir = log_dir_from_env(&self.settings.log.directory);
        let path = suggested_log_path(
            &dir,
            &self.settings.log.name_template,
            &self.session.params().path,
        );
        self.open_text(Modal::LogPath, path.display().to_string());
    }

    /// Prefix `L`.
    pub(super) fn stop_log(&mut self) {
        match self.session.log(LogCommand::Stop) {
            Ok(()) => self.session.set_message(Message::info("Log stopped")),
            Err(error) => self.session.set_message(Message::error(error.to_string())),
        }
    }

    /// Starts the text log and reports the outcome; the caller shows it.
    pub(super) fn start_log(&mut self, path: PathBuf) -> Message {
        let log = &self.settings.log;
        let target = LogTarget::Text {
            path,
            append: log.append,
            rotate: self.log_rotate(),
            plain: true,
            timestamp: log.timestamp.then_some(Timestamp::LocalFixed),
        };
        self.start_target(target)
    }

    /// Prefix `B`: asks for the path of a binary log, suggesting a name with
    /// the extension `.bin`.
    pub(super) fn start_binary_log_command(&mut self) {
        if self.log_running() {
            return;
        }
        let dir = log_dir_from_env(&self.settings.log.directory);
        let path = suggested_binary_log_path(
            &dir,
            &self.settings.log.name_template,
            &self.session.params().path,
        );
        self.open_text(Modal::BinaryLogPath, path.display().to_string());
    }

    /// Starts the binary log (`--log-binary`) and reports the outcome; the
    /// caller shows it.
    pub(super) fn start_binary_log(&mut self, path: PathBuf) -> Message {
        let target = LogTarget::Binary {
            path,
            append: self.settings.log.append,
            rotate: self.log_rotate(),
        };
        self.start_target(target)
    }

    /// Reports an error and returns true while a log is already running.
    fn log_running(&mut self) -> bool {
        let running = matches!(self.session.log_state(), LogSession::Running(_));
        if running {
            self.session
                .set_message(Message::error("Already logging; stop logging first"));
        }
        running
    }

    fn log_rotate(&self) -> Rotate {
        Rotate {
            max_bytes: self.settings.log.rotate_bytes,
            keep: self.settings.log.rotate_keep,
        }
    }

    fn start_target(&mut self, target: LogTarget) -> Message {
        let path_text = match &target {
            LogTarget::Binary { path, .. } | LogTarget::Text { path, .. } => {
                path.display().to_string()
            }
        };
        match self.session.log(LogCommand::Start(target)) {
            Ok(()) => Message::info(format!("Log started: {path_text}")),
            Err(error) => Message::error(error.to_string()),
        }
    }
}
