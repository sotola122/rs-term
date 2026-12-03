//! Macro files: scripted sends and waits.

use std::path::PathBuf;

use rs_term_core::Message;

use super::App;

impl App {
    /// Prefix `m`: asks for a macro file and runs it.
    pub(super) fn macro_command(&mut self) {
        self.session
            .set_message(Message::warn("Not available yet: macro"));
    }

    /// Runs the macro file given with `--macro`, once the connect has started.
    pub(super) fn run_macro_file(&mut self, path: PathBuf) {
        self.session.set_message(Message::warn(format!(
            "Not available yet: macro {}",
            path.display()
        )));
    }

    /// Feeds the running macro the text received since the last loop. True
    /// when the screen should be redrawn.
    pub(super) fn macro_tick(&mut self, _received: &str) -> bool {
        false
    }
}
