//! Prefix `E`, `n` and `N`: local echo and the newline conversions.

use rs_term_core::{Message, Newline, ReceiveNewline, TransmitNewline};

use super::App;

impl App {
    /// Prefix `E`: turns local echo on or off.
    pub(super) fn toggle_local_echo(&mut self) {
        let on = !self.session.local_echo();
        self.session.set_local_echo(on);
        self.settings.terminal.local_echo = on;
        self.session.set_message(Message::info(local_echo_text(on)));
    }

    /// Prefix `n`: the next receive newline (auto, cr, crlf, lf).
    pub(super) fn cycle_rx_newline(&mut self) {
        let receive = next_receive(self.session.newline().receive);
        self.set_newline(Newline {
            receive,
            ..self.session.newline()
        });
        self.session.set_message(Message::info(format!(
            "RX newline: {}",
            receive_token(receive)
        )));
    }

    /// Prefix `N`: the next transmit newline (cr, crlf, lf).
    pub(super) fn cycle_tx_newline(&mut self) {
        let transmit = next_transmit(self.session.newline().transmit);
        self.set_newline(Newline {
            transmit,
            ..self.session.newline()
        });
        self.session.set_message(Message::info(format!(
            "TX newline: {}",
            transmit_token(transmit)
        )));
    }

    fn set_newline(&mut self, newline: Newline) {
        self.session.set_newline(newline);
        self.settings.newline = newline;
    }
}

pub(super) fn local_echo_text(on: bool) -> &'static str {
    if on {
        "Local echo on"
    } else {
        "Local echo off"
    }
}

pub(super) fn receive_token(newline: ReceiveNewline) -> &'static str {
    match newline {
        ReceiveNewline::Auto => "auto",
        ReceiveNewline::Cr => "cr",
        ReceiveNewline::CrLf => "crlf",
        ReceiveNewline::Lf => "lf",
    }
}

pub(super) fn transmit_token(newline: TransmitNewline) -> &'static str {
    match newline {
        TransmitNewline::Cr => "cr",
        TransmitNewline::CrLf => "crlf",
        TransmitNewline::Lf => "lf",
    }
}

/// auto, cr, crlf, lf, and back to auto.
pub(super) fn next_receive(newline: ReceiveNewline) -> ReceiveNewline {
    match newline {
        ReceiveNewline::Auto => ReceiveNewline::Cr,
        ReceiveNewline::Cr => ReceiveNewline::CrLf,
        ReceiveNewline::CrLf => ReceiveNewline::Lf,
        ReceiveNewline::Lf => ReceiveNewline::Auto,
    }
}

/// cr, crlf, lf, and back to cr.
pub(super) fn next_transmit(newline: TransmitNewline) -> TransmitNewline {
    match newline {
        TransmitNewline::Cr => TransmitNewline::CrLf,
        TransmitNewline::CrLf => TransmitNewline::Lf,
        TransmitNewline::Lf => TransmitNewline::Cr,
    }
}
