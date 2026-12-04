//! Conformance with the Lean model of the link and reconnect state machine
//! (`formal/Formal/Link.lean`). `formal/vectors/link.json` holds the model's
//! transition for every abstract state (link, wait reason, `Recovery::wait`
//! with its `released` flag, auto-reconnect) and every event; the model proves
//! that a user disconnect holds, that a loss without auto-reconnect stays
//! `Lost`, and that a released wait reopens only when due or on a connect.
//! This test puts a session in each state, applies the event through the
//! `Session` method, and compares the state it ends in.

use super::*;
use crate::lean_json::{load, Json};
use std::io;

/// A port that never has anything to read.
struct IdlePort;

impl PortIo for IdlePort {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        std::thread::sleep(Duration::from_millis(2));
        Err(io::Error::new(io::ErrorKind::TimedOut, "idle"))
    }

    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(buf.len())
    }

    fn apply(&mut self, _params: &SerialParams) -> Result<(), PortError> {
        Ok(())
    }

    fn set_break(&mut self, _on: bool) -> Result<(), PortError> {
        Ok(())
    }
}

fn params() -> SerialParams {
    SerialParams {
        path: "COM9".into(),
        ..SerialParams::default()
    }
}

fn error() -> PortError {
    PortError::Io {
        message: "gone".into(),
    }
}

/// A session in the abstract state `state`, with a probe that finds the
/// device free and a wait whose retry and settle time are over.
fn session_in(state: &Json, now: Instant) -> Session {
    let mut session = Session::new(SessionConfig::default());
    session.recovery.probe = Box::new(|_| Readiness::Ready);
    session.recovery.policy = ReconnectPolicy {
        enabled: state.get("reconnect").bool(),
        interval: Duration::ZERO,
    };
    session.params = params();
    session.link = match state.get("link").str() {
        "Disconnected" => Link::Disconnected,
        "Opening" => Link::Opening { params: params() },
        "Open" => Link::Open { params: params() },
        "Lost" => Link::Lost {
            params: params(),
            error: error(),
        },
        "Waiting" => Link::Waiting {
            params: params(),
            reason: match state.get("reason").str() {
                "Lost" => WaitReason::Lost(error()),
                "Released" => WaitReason::Released,
                other => panic!("unknown reason {other}"),
            },
        },
        other => panic!("unknown link {other}"),
    };
    session.recovery.wait = state.get("wait").opt().map(|released| Wait {
        settle: Duration::ZERO,
        next_try: now,
        next_probe: now,
        free_since: None,
        attempt: None,
        next_blind: now,
        released: released.bool(),
    });
    session
}

fn opener() -> Opener {
    Box::new(|_: &SerialParams| -> Result<Box<dyn PortIo>, PortError> { Ok(Box::new(IdlePort)) })
}

/// The `Session` method behind each event of the model.
fn apply(session: &mut Session, event: &str, now: Instant) {
    let current = session.generation.load(Ordering::Relaxed);
    match event {
        "connect" => drop(session.begin_connect_with(params(), opener())),
        "disconnect" => session.disconnect(),
        "port_lost" => session.note_port_lost(error()),
        "open_ok" => drop(session.finish_connect(OpenedPort {
            params: params(),
            generation: current,
            result: Ok(Box::new(IdlePort)),
        })),
        "open_failed" => drop(session.finish_connect(OpenedPort {
            params: params(),
            generation: current,
            result: Err(error()),
        })),
        "release" => drop(session.release(Duration::ZERO)),
        "reopen_due" => drop(session.due_reopen_with(now, opener())),
        "reconnect_off" | "reconnect_on" => session.set_reconnect(ReconnectPolicy {
            enabled: event == "reconnect_on",
            interval: Duration::ZERO,
        }),
        other => panic!("unknown event {other}"),
    }
}

/// The abstract state of a session, in the vectors' encoding.
fn state_of(session: &Session) -> (String, Option<String>, Option<bool>, bool) {
    let (link, reason) = match &session.link {
        Link::Disconnected => ("Disconnected", None),
        Link::Opening { .. } => ("Opening", None),
        Link::Open { .. } => ("Open", None),
        Link::Lost { .. } => ("Lost", None),
        Link::Waiting { reason, .. } => (
            "Waiting",
            Some(match reason {
                WaitReason::Lost(_) => "Lost",
                WaitReason::Released => "Released",
            }),
        ),
    };
    (
        link.to_owned(),
        reason.map(str::to_owned),
        session.recovery.wait.as_ref().map(|wait| wait.released),
        session.recovery.policy.enabled,
    )
}

fn expected(state: &Json) -> (String, Option<String>, Option<bool>, bool) {
    (
        state.get("link").str().to_owned(),
        state.get("reason").opt().map(|r| r.str().to_owned()),
        state.get("wait").opt().map(Json::bool),
        state.get("reconnect").bool(),
    )
}

#[test]
fn every_link_transition_matches_the_lean_model() {
    let vectors = load("link.json").get("transitions").arr().to_vec();
    assert_eq!(vectors.len(), 36 * 9, "every state and every event");
    for v in &vectors {
        let now = Instant::now();
        let mut session = session_in(v.get("from"), now);
        let event = v.get("event").str();
        apply(&mut session, event, now);
        assert_eq!(
            state_of(&session),
            expected(v.get("to")),
            "{event} from {:?}",
            v.get("from")
        );
        // Stops the port thread that an `open_ok` started.
        session.close();
    }
}
