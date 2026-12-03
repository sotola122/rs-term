//! XMODEM / YMODEM / ZMODEM file transfer.

use rs_term_core::Message;

use super::App;

impl App {
    /// Prefix `x`.
    pub(super) fn transfer_command(&mut self) {
        self.session
            .set_message(Message::warn("Not available yet: file transfer"));
    }

    /// Runs the active transfer, if any, once per loop. True when the screen
    /// should be redrawn.
    pub(super) fn transfer_tick(&mut self) -> bool {
        false
    }
}
