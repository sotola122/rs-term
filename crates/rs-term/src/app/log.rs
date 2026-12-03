//! Starting and stopping the logs.

use std::path::PathBuf;

use rs_term_core::{
    log_dir_from_env, suggested_log_path, LogCommand, LogEncoding, LogSession, LogTarget, Message,
    Rotate, Timestamp,
};

use super::{App, Modal};

impl App {
    /// Prefix `l`: asks for the path of a text log, suggesting a name.
    pub(super) fn ask_log(&mut self) {
        if matches!(self.session.log_state(), LogSession::Running(_)) {
            self.session
                .set_message(Message::error("Already logging; stop logging first"));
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
        let path_text = path.display().to_string();
        let log = &self.settings.log;
        let result = self.session.log(LogCommand::Start(LogTarget::Text {
            path,
            append: log.append,
            rotate: Rotate {
                max_bytes: log.rotate_bytes,
                keep: log.rotate_keep,
            },
            encoding: LogEncoding::Utf8,
            plain: true,
            bom: false,
            timestamp: log.timestamp.then_some(Timestamp::LocalFixed),
        }));
        match result {
            Ok(()) => Message::info(format!("Log started: {path_text}")),
            Err(error) => Message::error(error.to_string()),
        }
    }

    /// Prefix `B`: asks for the path of a binary log.
    pub(super) fn start_binary_log_command(&mut self) {
        self.session
            .set_message(Message::warn("Not available yet: binary log"));
    }

    /// Starts the binary log (`--log-binary`) and reports the outcome; the
    /// caller shows it.
    pub(super) fn start_binary_log(&mut self, path: PathBuf) -> Message {
        Message::warn(format!("Not available yet: binary log {}", path.display()))
    }
}
