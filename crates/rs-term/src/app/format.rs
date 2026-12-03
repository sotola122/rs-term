//! Status line and message texts built from the session state.

use std::path::Path;
use std::time::Duration;

use rs_term_core::{
    DataBits, Flow, Link, LogSession, LogTarget, Parity, SendSettings, SerialParams, SessionError,
    StopBits, WaitReason, MAX_PENDING,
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
        Link::Opening { .. } => LinkState::Opening,
        Link::Waiting { .. } => LinkState::Waiting,
        Link::Open { .. } => LinkState::Open,
        Link::Lost { .. } => LinkState::Lost,
        Link::Disconnected => LinkState::Disconnected,
    }
}

/// What the status line says about a port that is closed on purpose or
/// waits to be reopened, when no message is on screen.
pub(super) fn waiting_text(link: &Link) -> Option<String> {
    match link {
        Link::Waiting {
            params,
            reason: WaitReason::Lost(_),
        } => Some(format!("Waiting for {}", params.path)),
        Link::Waiting {
            reason: WaitReason::Released,
            ..
        } => Some("Released".into()),
        _ => None,
    }
}

pub(super) fn released_text(path: &str) -> String {
    format!("Released {path}; reopening when it is free")
}

pub(super) fn stopped_waiting_text(path: &str) -> String {
    format!("Stopped waiting for {path}")
}

/// The character and line delays of a paced send, or `None` when both are
/// zero and the bytes go out in one piece.
pub(super) fn send_pace(send: &SendSettings) -> Option<(Duration, Duration)> {
    if send.char_delay_ms == 0 && send.line_delay_ms == 0 {
        return None;
    }
    Some((
        Duration::from_millis(send.char_delay_ms),
        Duration::from_millis(send.line_delay_ms),
    ))
}

/// The message of a file send; `path` is shown as its file name.
pub(super) fn sending_text(path: &str, bytes: usize) -> String {
    let name = Path::new(path)
        .file_name()
        .map_or(path.to_string(), |name| name.to_string_lossy().into_owned());
    if bytes == 1 {
        format!("Sending {name} (1 byte)")
    } else {
        format!("Sending {name} ({bytes} bytes)")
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
