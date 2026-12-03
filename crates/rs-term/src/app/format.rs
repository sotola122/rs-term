//! Status line and message texts built from the session state.

use rs_term_core::{
    DataBits, Flow, Link, LogSession, LogTarget, Parity, SerialParams, SessionError, StopBits,
    MAX_PENDING,
};

use crate::status::LinkState;

pub(super) fn pasted_text(bytes: usize) -> String {
    if bytes == 1 {
        "Pasted 1 byte".into()
    } else {
        format!("Pasted {bytes} bytes")
    }
}

pub(super) fn too_large(bytes: usize) -> String {
    SessionError::TooLarge {
        bytes,
        limit: MAX_PENDING,
    }
    .to_string()
}

pub(super) fn baud_changed_text(baud: u32) -> String {
    format!("Baud rate set to {baud}")
}

pub(super) fn frame_text(params: &SerialParams) -> String {
    let mut text = format!(
        "{} {}{}{}",
        params.baud_rate,
        data_label(params.data_bits),
        parity_label(params.parity),
        stop_label(params.stop_bits)
    );
    match params.flow {
        Flow::None => {}
        Flow::XonXoff => text.push_str(" XON/XOFF"),
        Flow::RtsCts => text.push_str(" RTS/CTS"),
    }
    text
}

fn data_label(bits: DataBits) -> &'static str {
    match bits {
        DataBits::Five => "5",
        DataBits::Six => "6",
        DataBits::Seven => "7",
        DataBits::Eight => "8",
    }
}

fn parity_label(parity: Parity) -> &'static str {
    match parity {
        Parity::None => "N",
        Parity::Odd => "O",
        Parity::Even => "E",
    }
}

fn stop_label(stop: StopBits) -> &'static str {
    match stop {
        StopBits::One => "1",
        StopBits::Two => "2",
    }
}

pub(super) fn link_state(link: &Link) -> LinkState {
    match link {
        Link::Opening { .. } | Link::Waiting { .. } => LinkState::Opening,
        Link::Open { .. } => LinkState::Open,
        Link::Lost { .. } => LinkState::Lost,
        Link::Disconnected => LinkState::Disconnected,
    }
}

pub(super) fn log_word(log: &LogSession) -> String {
    match log {
        LogSession::Stopped => "LOG off".into(),
        LogSession::Running(LogTarget::Text { .. }) => "LOG on".into(),
        LogSession::Running(LogTarget::Binary { .. }) => "LOG bin".into(),
        LogSession::Failed { .. } => "LOG failed".into(),
    }
}
