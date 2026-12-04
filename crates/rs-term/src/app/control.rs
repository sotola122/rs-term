//! The control endpoint other processes use to drive this one.

use rs_term_core::{Input, Link, Message};

use crate::control::{Action, Endpoint, Host, Reply};

use super::format::{frame_text, log_word};
use super::settings::combine_startup;
use super::{App, BREAK_HOLD};

impl App {
    /// Opens the endpoint called `name` (`--control` or `control.name`) and
    /// turns the receive tap on for it. A failure goes to the status line.
    pub(super) fn open_control(&mut self, name: String) {
        let endpoint = match Endpoint::named(&name) {
            Ok(endpoint) => endpoint,
            Err(rule) => return self.control_failed(rule),
        };
        match Host::start(endpoint) {
            Ok(host) => {
                self.session.set_rx_tap(true);
                self.control = Some(host);
            }
            Err(error) => self.control_failed(format!("Control endpoint {name}: {error}")),
        }
    }

    /// Keeps the other startup messages on screen next to the failure.
    fn control_failed(&mut self, text: String) {
        let messages = self.startup.take().into_iter();
        let all = messages.chain([Message::error(text)]).collect();
        self.startup = combine_startup(all);
        if let Some(message) = &self.startup {
            self.session.set_message(message.clone());
        }
    }

    /// Serves the control endpoint once per loop with the text received
    /// since the last loop. True when the screen should be redrawn.
    pub(super) fn control_tick(&mut self, received: &str) -> bool {
        let Some(host) = &self.control else {
            return false;
        };
        host.publish(received);
        let jobs = host.take_jobs();
        let acted = !jobs.is_empty();
        for job in jobs {
            job.run(|action| self.control_reply(action));
        }
        acted
    }

    fn control_reply(&mut self, action: &Action) -> Reply {
        let sends = !matches!(action, Action::Status);
        if sends && self.transfer_active() {
            return Reply::err("transfer in progress");
        }
        let sent = match action {
            Action::Send(text) => self.send_text(text).map(|_| ()),
            Action::SendLn(text) => self.send_text(&with_transmit_newline(text)).map(|_| ()),
            Action::SendHex(bytes) => self.session.apply_input(Input::Bytes(bytes.clone())),
            Action::Break => self.session.apply_input(Input::Break { hold: BREAK_HOLD }),
            Action::Status => return Reply::Ok(self.control_status()),
        };
        match sent {
            Ok(()) => Reply::ok(),
            Err(error) => Reply::err(error.to_string()),
        }
    }

    /// The `status` reply: one `key: value` per line.
    fn control_status(&self) -> String {
        let params = self.session.params();
        let port = if params.path.is_empty() {
            "none"
        } else {
            &params.path
        };
        let log = log_word(self.session.log_state());
        format!(
            "port: {port}\nlink: {}\nserial: {}\nencoding: {}\nrx: {}\ntx: {}\nlog: {}\n",
            link_word(self.session.link()),
            frame_text(params),
            self.session.encoding().label(),
            self.session.rx_bytes(),
            self.session.tx_bytes(),
            log.trim_start_matches("LOG "),
        )
    }
}

fn link_word(link: &Link) -> &'static str {
    match link {
        Link::Disconnected => "disconnected",
        Link::Opening { .. } => "opening",
        Link::Waiting { .. } => "waiting",
        Link::Open { .. } => "open",
        Link::Lost { .. } => "lost",
    }
}

/// `text` followed by one more line end. A paste turns `\r`, `\n` and `\r\n`
/// into one transmit newline each, so a text that ends in a line end keeps
/// it: the added `\n` after a `\r` must not merge into a `\r\n`.
fn with_transmit_newline(text: &str) -> String {
    let mut line = text.replace("\r\n", "\n").replace('\r', "\n");
    line.push('\n');
    line
}

#[cfg(test)]
mod tests {
    use rs_term_core::Settings;

    use super::*;
    use crate::cli::Cli;

    fn app() -> App {
        let mut app = App::with_settings(Cli::default(), Settings::default(), None);
        app.close_modal();
        app
    }

    fn error_of(reply: Reply) -> String {
        match reply {
            Reply::Err(text) => text,
            Reply::Ok(_) => panic!("expected an error"),
        }
    }

    #[test]
    fn nothing_is_sent_for_a_control_request_while_a_transfer_runs() {
        let mut app = app();
        let actions = [
            Action::Send("a".into()),
            Action::SendLn("a".into()),
            Action::SendHex(vec![0x41]),
            Action::Break,
        ];
        // Without a port the failure is a different one, so the reply tells
        // that the transfer, not the port, stopped the request.
        for action in &actions {
            assert_ne!(error_of(app.control_reply(action)), "transfer in progress");
        }
        app.begin_stub_transfer();
        for action in &actions {
            assert_eq!(error_of(app.control_reply(action)), "transfer in progress");
        }
        assert_eq!(app.session.tx_bytes(), 0);
        // Status is not a send.
        assert!(matches!(app.control_reply(&Action::Status), Reply::Ok(_)));
        app.end_stub_transfer();
        assert_ne!(
            error_of(app.control_reply(&actions[0])),
            "transfer in progress"
        );
    }

    #[test]
    fn sendln_adds_one_newline_after_a_text_that_ends_in_a_line_end() {
        // Each `\n` is one transmit newline in a paste; a `\r` left in front
        // of the added `\n` would merge with it into one.
        assert_eq!(with_transmit_newline("AT"), "AT\n");
        assert_eq!(with_transmit_newline(""), "\n");
        assert_eq!(with_transmit_newline("AT\r"), "AT\n\n");
        assert_eq!(with_transmit_newline("AT\n"), "AT\n\n");
        assert_eq!(with_transmit_newline("AT\r\n"), "AT\n\n");
        assert_eq!(with_transmit_newline("a\rb\r\nc"), "a\nb\nc\n");
    }
}
