//! Shared driver of the receiving transfer targets.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use rs_term_core::{start, Protocol, TransferJob, TransferStatus};

/// Past every timeout of the three protocols (the longest is 60 s).
const TIMEOUT_JUMP: Duration = Duration::from_secs(61);

/// Receives `data` as the peer's bytes into a fresh directory, moving the
/// clock so that timeouts and retries run too, then checks that nothing
/// outside the receive directory changed and that nothing in it is a
/// directory or a link.
pub fn receive(protocol: Protocol, data: &[u8]) {
    let base = tempfile::tempdir().expect("temp dir");
    let dir = base.path().join("recv");
    fs::create_dir(&dir).expect("receive dir");
    // XMODEM names no file: it creates exactly the path it is given.
    let target = match protocol {
        Protocol::Xmodem | Protocol::Xmodem1k => dir.join("out.bin"),
        Protocol::Ymodem | Protocol::Zmodem => dir.clone(),
    };

    let mut now = Instant::now();
    let Ok(mut transfer) = start(protocol, TransferJob::Receive { target }, now) else {
        return;
    };
    let mut running = true;
    let chunk = data.len() % 97 + 1;
    for (index, piece) in data.chunks(chunk).enumerate() {
        if index % 8 == 7 {
            now += TIMEOUT_JUMP;
        }
        let used = transfer.feed(piece, now);
        assert!(
            used <= piece.len(),
            "transfer took more bytes than it was given"
        );
        let _ = transfer.take_output();
        let _ = transfer.progress();
        if transfer.poll(now) != TransferStatus::Running {
            running = false;
            break;
        }
    }
    // A silent peer: every timeout must end in a failure, not a hang.
    for _ in 0..32 {
        if !running {
            break;
        }
        now += TIMEOUT_JUMP;
        let _ = transfer.take_output();
        running = transfer.poll(now) == TransferStatus::Running;
    }
    assert!(!running, "a silent peer did not end the transfer");
    transfer.cancel();
    let _ = transfer.poll(now);
    drop(transfer);

    assert_only(base.path(), "recv");
    for entry in fs::read_dir(&dir).expect("read receive dir") {
        let entry = entry.expect("entry");
        let kind = entry.file_type().expect("file type");
        assert!(kind.is_file(), "{:?} is not a regular file", entry.path());
    }
}

fn assert_only(path: &Path, name: &str) {
    let names: Vec<_> = fs::read_dir(path)
        .expect("read dir")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    assert_eq!(
        names,
        [name],
        "something was created next to the receive directory"
    );
}
