//! The control endpoint other processes use to drive this one.

use rs_term_core::Message;

use super::App;

impl App {
    /// Opens the endpoint called `name` (`--control` or `control.name`).
    pub(super) fn open_control(&mut self, name: String) {
        self.session.set_message(Message::warn(format!(
            "Not available yet: control endpoint {name}"
        )));
    }
}
