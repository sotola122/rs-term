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

    /// Serves the control endpoint once per loop with the text received
    /// since the last loop. True when the screen should be redrawn.
    pub(super) fn control_tick(&mut self, _received: &str) -> bool {
        false
    }
}
