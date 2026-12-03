//! Saving the effective settings to the settings file.

use rs_term_core::Message;

use super::App;

impl App {
    /// Prefix `W`: writes the effective settings to `settings_path`.
    pub(super) fn save_settings_command(&mut self) {
        let target = self.settings_path.as_ref().map_or_else(
            || "no settings path".to_string(),
            |path| path.display().to_string(),
        );
        self.session.set_message(Message::warn(format!(
            "Not available yet: save settings ({target})"
        )));
    }
}
