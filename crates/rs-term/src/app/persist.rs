//! Saving the effective settings to the settings file.

use std::path::PathBuf;

use rs_term_core::{save_settings_values, settings_path_from_env, Message, SavedValues};

use super::App;

impl App {
    /// Prefix `W`: writes the values that can change while running into the
    /// settings file in use.
    pub(super) fn save_settings_command(&mut self) {
        let message = match self.save_settings() {
            Ok(path) => Message::info(format!("Saved settings to {}", path.display())),
            Err(error) => Message::error(error),
        };
        self.session.set_message(message);
    }

    /// The settings file in use, else the default one.
    fn target_settings_path(&self) -> Result<PathBuf, String> {
        self.settings_path
            .clone()
            .or_else(settings_path_from_env)
            .ok_or_else(|| "Cannot save settings: no settings file path is known".to_string())
    }

    fn save_settings(&self) -> Result<PathBuf, String> {
        let path = self.target_settings_path()?;
        if self.settings_load_failed {
            // The defaults stand in for a file that did not load; writing them
            // would replace what the user has there.
            return Err(format!(
                "Not saved: {} failed to load at startup. Fix or remove it first",
                path.display()
            ));
        }
        save_settings_values(&path, &self.saved_values())?;
        Ok(path)
    }

    /// The running values the settings file takes.
    fn saved_values(&self) -> SavedValues {
        let params = self.session.params();
        SavedValues {
            palette: self.palette.name.to_string(),
            baud_rate: params.baud_rate,
            data_bits: params.data_bits,
            parity: params.parity,
            stop_bits: params.stop_bits,
            flow: params.flow,
            dtr: params.dtr,
            rts: params.rts,
            encoding: self.session.encoding(),
            newline: self.session.newline(),
            local_echo: self.session.local_echo(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use rs_term_core::{
        load_settings_file, palette_by_name, DataBits, Flow, Newline, Parity, ReceiveNewline,
        SessionEncoding, Settings, Severity, StopBits, TransmitNewline,
    };

    use super::*;
    use crate::cli::Cli;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rs-term-persist-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn app_with(path: &Path, load_note: Option<String>) -> App {
        let mut app = App::build(
            Cli::default(),
            Settings::default(),
            load_note,
            Some(path.to_path_buf()),
        );
        app.close_modal();
        app
    }

    fn message(app: &App) -> (Severity, String) {
        app.status_view().message.unwrap()
    }

    /// Changes every saved value away from its default.
    fn change_everything(app: &mut App) {
        let mut params = app.session.params().clone();
        params.baud_rate = 9600;
        params.data_bits = DataBits::Seven;
        params.parity = Parity::Odd;
        params.stop_bits = StopBits::Two;
        params.flow = Flow::XonXoff;
        params.dtr = true;
        params.rts = true;
        let _ = app.session.set_serial_params(params);
        app.session.set_encoding(SessionEncoding::ShiftJis);
        app.session.set_newline(Newline {
            receive: ReceiveNewline::Lf,
            transmit: TransmitNewline::CrLf,
        });
        app.session.set_local_echo(true);
        app.palette = palette_by_name("nord").unwrap();
    }

    #[test]
    fn w_writes_the_running_values_into_a_new_file() {
        let dir = temp_dir("new");
        let path = dir.join("config/settings.toml");
        let mut app = app_with(&path, None);
        change_everything(&mut app);
        app.save_settings_command();
        assert_eq!(
            message(&app),
            (
                Severity::Info,
                format!("Saved settings to {}", path.display())
            )
        );
        let saved = load_settings_file(&path).unwrap();
        assert_eq!(saved.serial.baud_rate, 9600);
        assert_eq!(saved.serial.data_bits, DataBits::Seven);
        assert_eq!(saved.serial.parity, Parity::Odd);
        assert_eq!(saved.serial.stop_bits, StopBits::Two);
        assert_eq!(saved.serial.flow, Flow::XonXoff);
        assert!(saved.serial.dtr && saved.serial.rts);
        assert_eq!(saved.encoding, SessionEncoding::ShiftJis);
        assert!(fs::read_to_string(&path)
            .unwrap()
            .contains("session = \"shift_jis\""));
        assert_eq!(saved.newline.receive, ReceiveNewline::Lf);
        assert_eq!(saved.newline.transmit, TransmitNewline::CrLf);
        assert!(saved.terminal.local_echo);
        assert_eq!(saved.terminal.palette, "nord");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn w_keeps_the_comments_and_other_keys_of_the_file() {
        let dir = temp_dir("keep");
        let path = dir.join("settings.toml");
        fs::write(
            &path,
            "# mine\nschema = 1\n\n[log]\ndirectory = \"/var/log/x\" # logs\n\n[serial]\nbaud_rate = 115200\n",
        )
        .unwrap();
        let loaded = load_settings_file(&path).unwrap();
        let mut app = App::build(Cli::default(), loaded, None, Some(path.clone()));
        app.close_modal();
        change_everything(&mut app);
        app.save_settings_command();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# mine\nschema = 1\n"), "{text}");
        assert!(
            text.contains("directory = \"/var/log/x\" # logs\n"),
            "{text}"
        );
        let saved = load_settings_file(&path).unwrap();
        assert_eq!(saved.serial.baud_rate, 9600);
        assert_eq!(saved.log.directory, "/var/log/x");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn w_refuses_to_overwrite_a_file_that_failed_to_load() {
        let dir = temp_dir("broken");
        let path = dir.join("settings.toml");
        let broken = "[serial\nbaud_rate = ";
        fs::write(&path, broken).unwrap();
        let mut app = app_with(
            &path,
            Some("Cannot load settings.toml: Not valid TOML".into()),
        );
        change_everything(&mut app);
        app.save_settings_command();
        let (severity, text) = message(&app);
        assert_eq!(severity, Severity::Error);
        assert!(text.contains("failed to load"), "{text}");
        assert_eq!(fs::read_to_string(&path).unwrap(), broken);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn w_reports_a_file_it_cannot_write_as_an_error() {
        let dir = temp_dir("unwritable");
        // The settings path is a directory.
        let path = dir.join("settings.toml");
        fs::create_dir(&path).unwrap();
        let mut app = app_with(&path, None);
        app.save_settings_command();
        assert_eq!(message(&app).0, Severity::Error);
        let _ = fs::remove_dir_all(&dir);
    }
}
