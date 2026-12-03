//! Searching the scrollback.

use rs_term_core::Message;

use super::App;

impl App {
    /// Prefix `/`.
    pub(super) fn search_command(&mut self) {
        self.session
            .set_message(Message::warn("Not available yet: search"));
    }
}
