//! Conformance with the Lean model of XMODEM stop-and-wait
//! (`formal/Formal/StopAndWait.lean`). `formal/vectors/xmodem.json` holds
//! scripted runs computed by the model's sender (one ACK per block that went
//! out, untaken retransmissions dropped by that ACK) and receiver (block
//! numbers mod 256, duplicates ACKed without storing, double EOT); the model
//! proves that with these rules the receiver only ever holds a prefix of the
//! file in order, and all of it once it reports success. These tests run the
//! same scripts through `Sender` and `Receiver`.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use super::block::{
    cancel_sequence, encode, Flavor, ACK, BLOCK_TIMEOUT, CRC_REQUEST, EOT, NAK, SHORT_BLOCK, SOH,
};
use super::receiver::Receiver;
use super::sender::Sender;
use super::{Transfer, TransferStatus};
use crate::lean_json::{load, Json};

/// A directory of its own, removed afterwards.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("rs-term-lean-{}-{n}", std::process::id()));
        fs::create_dir_all(&path).expect("scratch dir");
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The packets in what the sender handed out: block numbers, or `EOT`.
fn packets(mut bytes: &[u8]) -> Vec<String> {
    let mut found = Vec::new();
    while let Some(&first) = bytes.first() {
        match first {
            SOH => {
                found.push(bytes[1].to_string());
                bytes = &bytes[3 + SHORT_BLOCK + 2..];
            }
            EOT => {
                found.push("EOT".to_owned());
                bytes = &bytes[1..];
            }
            other => panic!("unexpected byte {other:#04x} in the sender's output"),
        }
    }
    found
}

fn packet_names(take: &Json) -> Vec<String> {
    take.arr()
        .iter()
        .map(|p| match p {
            Json::Num(n) => n.to_string(),
            other => other.str().to_owned(),
        })
        .collect()
}

fn phase_matches(phase: &str, status: &TransferStatus) -> bool {
    matches!(
        (phase, status),
        ("data" | "eot", TransferStatus::Running)
            | ("done", TransferStatus::Done(_))
            | ("failed", TransferStatus::Failed(_))
            | ("running", TransferStatus::Running)
    )
}

#[test]
fn the_xmodem_sender_follows_the_lean_model() {
    for case in load("xmodem.json").get("sender").arr() {
        let name = case.get("name").str();
        let blocks = usize::try_from(case.get("blocks").num()).expect("block count");
        let dir = Scratch::new();
        let src = dir.0.join("src.bin");
        let data: Vec<u8> = (0..blocks * SHORT_BLOCK).map(|i| (i % 251) as u8).collect();
        fs::write(&src, &data).expect("source file");
        let mut now = Instant::now();
        let mut sender = Sender::new(Flavor::Xmodem, vec![src], now).expect("sender");
        sender.feed(&[CRC_REQUEST], now);
        let mut takes = Vec::new();
        for op in case.get("ops").arr() {
            match op.str() {
                "ack" => drop(sender.feed(&[ACK], now)),
                "nak" => drop(sender.feed(&[NAK], now)),
                "timer" => {
                    now += BLOCK_TIMEOUT;
                    sender.poll(now);
                }
                "take" => takes.push(packets(&sender.take_output())),
                other => panic!("unknown operation {other}"),
            }
        }
        let expected: Vec<Vec<String>> = case.get("takes").arr().iter().map(packet_names).collect();
        assert_eq!(takes, expected, "{name}");
        let status = sender.poll(now);
        assert!(
            phase_matches(case.get("phase").str(), &status),
            "{name}: {status:?}"
        );
    }
}

/// The data byte of a scripted block with payload `id`.
fn payload(id: &Json) -> u8 {
    b'A' + id.byte()
}

fn response_bytes(responses: &Json) -> Vec<u8> {
    responses
        .arr()
        .iter()
        .flat_map(|r| match r.str() {
            "ACK" => vec![ACK],
            "NAK" => vec![NAK],
            "CAN" => cancel_sequence(),
            other => panic!("unknown response {other}"),
        })
        .collect()
}

#[test]
fn the_xmodem_receiver_follows_the_lean_model() {
    for case in load("xmodem.json").get("receiver").arr() {
        let name = case.get("name").str();
        let dir = Scratch::new();
        let dst = dir.0.join("dst.bin");
        let now = Instant::now();
        let mut receiver = Receiver::xmodem(dst.clone(), now).expect("receiver");
        assert_eq!(receiver.take_output(), [CRC_REQUEST]);
        let inputs = case.get("inputs").arr();
        let responses = case.get("responses").arr();
        assert_eq!(inputs.len(), responses.len());
        for (i, (input, response)) in inputs.iter().zip(responses).enumerate() {
            let bytes = match input {
                Json::Str(eot) if eot == "EOT" => vec![EOT],
                block => {
                    let [number, id] = block.arr() else {
                        panic!("block input expected: {block:?}");
                    };
                    encode(number.byte(), &[payload(id); SHORT_BLOCK], true)
                }
            };
            receiver.feed(&bytes, now);
            assert_eq!(
                receiver.take_output(),
                response_bytes(response),
                "{name}: input {i}"
            );
        }
        let status = receiver.poll(now);
        let phase = case.get("phase").str();
        assert!(phase_matches(phase, &status), "{name}: {status:?}");
        let delivered: Vec<u8> = case
            .get("delivered")
            .arr()
            .iter()
            .flat_map(|id| [payload(id); SHORT_BLOCK])
            .collect();
        match phase {
            "done" => assert_eq!(fs::read(&dst).expect("received file"), delivered, "{name}"),
            "running" => assert_eq!(receiver.progress().bytes, delivered.len() as u64, "{name}"),
            _ => {}
        }
    }
}
