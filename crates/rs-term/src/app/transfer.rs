//! XMODEM / YMODEM / ZMODEM file transfer.

use rs_term_core::Message;

use super::App;

impl App {
    /// Prefix `x`.
    pub(super) fn transfer_command(&mut self) {
        self.session
            .set_message(Message::warn("Not available yet: file transfer"));
    }
}
