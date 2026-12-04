//! Protocol tests: a sender and a receiver wired together in memory, with a
//! fake clock and a hook that can damage what goes over the wire.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, UNIX_EPOCH};

use super::block::{
    crc16, encode, parse, Parsed, ACK, CAN, CRC_REQUEST, EOT, NAK, SHORT_BLOCK, SOH, STX, SUB,
};
use super::{start, ymodem, Protocol, Transfer, TransferJob, TransferStatus};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("rs-term-xfer-{}-{n}", std::process::id()));
        fs::create_dir_all(&path).expect("temp dir");
        Self(path)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn file(&self, name: &str, data: &[u8]) -> PathBuf {
        let path = self.path(name);
        fs::write(&path, data).expect("write file");
        path
    }

    fn subdir(&self, name: &str) -> PathBuf {
        let path = self.path(name);
        fs::create_dir_all(&path).expect("subdir");
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    ToReceiver,
    ToSender,
}

/// A pair of transfers with a clock that only moves when asked.
struct Pair {
    sender: Box<dyn Transfer>,
    receiver: Box<dyn Transfer>,
    now: Instant,
}

impl Pair {
    fn new(sender: Box<dyn Transfer>, receiver: Box<dyn Transfer>, now: Instant) -> Self {
        Self {
            sender,
            receiver,
            now,
        }
    }

    /// Carries what each side wrote to the other (through `wire`), then runs
    /// their timers. True when any byte moved.
    fn round(&mut self, wire: &mut impl FnMut(Way, Vec<u8>) -> Vec<u8>) -> bool {
        let mut moved = false;
        let out = self.sender.take_output();
        if !out.is_empty() {
            moved = true;
            let bytes = wire(Way::ToReceiver, out);
            self.receiver.feed(&bytes, self.now);
        }
        let out = self.receiver.take_output();
        if !out.is_empty() {
            moved = true;
            let bytes = wire(Way::ToSender, out);
            self.sender.feed(&bytes, self.now);
        }
        self.sender.poll(self.now);
        self.receiver.poll(self.now);
        moved
    }

    fn ended(&mut self) -> Option<(TransferStatus, TransferStatus)> {
        let sender = self.sender.poll(self.now);
        let receiver = self.receiver.poll(self.now);
        (sender != TransferStatus::Running && receiver != TransferStatus::Running)
            .then_some((sender, receiver))
    }

    /// Runs until both sides have ended; a quiet wire moves the clock on by a
    /// second.
    fn drive(
        &mut self,
        mut wire: impl FnMut(Way, Vec<u8>) -> Vec<u8>,
    ) -> (TransferStatus, TransferStatus) {
        for _ in 0..200_000 {
            if !self.round(&mut wire) {
                self.now += Duration::from_secs(1);
            }
            if let Some(ended) = self.ended() {
                return ended;
            }
        }
        panic!("the transfer never ended");
    }
}

fn pass(_: Way, bytes: Vec<u8>) -> Vec<u8> {
    bytes
}

fn is_block(bytes: &[u8]) -> bool {
    bytes.len() >= 132 && (bytes[0] == SOH || bytes[0] == STX)
}

/// Bytes that contain the awkward values (CAN CAN, SUB, EOT, `C`).
fn pattern(len: usize) -> Vec<u8> {
    let mut data: Vec<u8> = (0..len).map(|i| (i * 7 + i / 251) as u8).collect();
    for at in [5, 300, 301, 700] {
        if at + 1 < len {
            data[at] = CAN;
            data[at + 1] = CAN;
        }
    }
    if len > 900 {
        data[900] = EOT;
        data[901] = CRC_REQUEST;
    }
    data
}

fn send_job(files: &[&Path]) -> TransferJob {
    TransferJob::Send {
        files: files.iter().map(|p| p.to_path_buf()).collect(),
    }
}

fn recv_job(target: &Path) -> TransferJob {
    TransferJob::Receive {
        target: target.to_path_buf(),
    }
}

fn pair(protocol: Protocol, send: TransferJob, recv: TransferJob) -> Pair {
    let now = Instant::now();
    let sender = start(protocol, send, now).expect("sender");
    let receiver = start(protocol, recv, now).expect("receiver");
    Pair::new(sender, receiver, now)
}

fn done(status: &TransferStatus) -> &str {
    match status {
        TransferStatus::Done(text) => text,
        other => panic!("not done: {other:?}"),
    }
}

fn failed(status: &TransferStatus) -> &str {
    match status {
        TransferStatus::Failed(text) => text,
        other => panic!("not failed: {other:?}"),
    }
}

fn has_cancel(bytes: &[u8]) -> bool {
    bytes.windows(2).any(|pair| pair == [CAN, CAN])
}

#[test]
fn zmodem_starts_through_the_same_entry_point() {
    let dir = TempDir::new();
    let data = pattern(5000);
    let src = dir.file("z.bin", &data);
    let out = dir.subdir("in");
    let mut link = pair(Protocol::Zmodem, send_job(&[&src]), recv_job(&out));
    let (sent, received) = link.drive(pass);
    assert!(matches!(sent, TransferStatus::Done(_)), "{sent:?}");
    assert!(matches!(received, TransferStatus::Done(_)), "{received:?}");
    assert_eq!(fs::read(out.join("z.bin")).unwrap(), data);
}

#[test]
fn crc16_matches_the_xmodem_check_value() {
    assert_eq!(crc16(b"123456789"), 0x31C3);
}

#[test]
fn xmodem_crc_transfer_trims_the_padding() {
    let dir = TempDir::new();
    let mut data = pattern(1000);
    data[999] = 0x55;
    let src = dir.file("src.bin", &data);
    let dst = dir.path("dst.bin");
    let mut link = pair(Protocol::Xmodem, send_job(&[&src]), recv_job(&dst));
    let mut blocks = 0;
    let (sent, received) = link.drive(|way, bytes| {
        if way == Way::ToReceiver && is_block(&bytes) {
            blocks += 1;
            assert_eq!(bytes.len(), 133, "128 bytes, CRC");
        }
        bytes
    });
    assert_eq!(done(&sent), "Sent src.bin (1000 bytes)");
    assert_eq!(done(&received), "Received dst.bin (1000 bytes)");
    assert_eq!(blocks, 8);
    assert_eq!(fs::read(&dst).unwrap(), data);
}

#[test]
fn xmodem_cuts_trailing_sub_bytes_it_cannot_tell_from_padding() {
    let dir = TempDir::new();
    let src = dir.file("src.bin", &[1, 2, 3, SUB, SUB]);
    let dst = dir.path("dst.bin");
    let mut link = pair(Protocol::Xmodem, send_job(&[&src]), recv_job(&dst));
    link.drive(pass);
    assert_eq!(fs::read(&dst).unwrap(), [1, 2, 3]);
}

#[test]
fn xmodem_falls_back_to_the_checksum_after_three_crc_requests() {
    let dir = TempDir::new();
    let mut data = pattern(300);
    data[299] = 0x55;
    let src = dir.file("src.bin", &data);
    let dst = dir.path("dst.bin");
    let mut link = pair(Protocol::Xmodem, send_job(&[&src]), recv_job(&dst));
    let mut asked = Vec::new();
    let mut checksum_blocks = 0;
    let (sent, received) = link.drive(|way, bytes| match way {
        Way::ToSender if bytes == [CRC_REQUEST] || bytes == [NAK] => {
            asked.push(bytes[0]);
            // The sender does not hear the CRC requests, as one that only
            // knows the checksum would not.
            if bytes[0] == CRC_REQUEST {
                Vec::new()
            } else {
                bytes
            }
        }
        Way::ToReceiver if is_block(&bytes) => {
            checksum_blocks += 1;
            assert_eq!(bytes.len(), 132, "128 bytes, checksum");
            bytes
        }
        _ => bytes,
    });
    assert!(matches!(sent, TransferStatus::Done(_)), "{sent:?}");
    assert!(matches!(received, TransferStatus::Done(_)), "{received:?}");
    assert_eq!(&asked[..4], [CRC_REQUEST, CRC_REQUEST, CRC_REQUEST, NAK]);
    assert_eq!(checksum_blocks, 3);
    assert_eq!(fs::read(&dst).unwrap(), data);
}

#[test]
fn xmodem_1k_sends_1024_byte_blocks() {
    let dir = TempDir::new();
    let mut data = pattern(3000);
    data[2999] = 0x55;
    let src = dir.file("src.bin", &data);
    let dst = dir.path("dst.bin");
    let mut link = pair(Protocol::Xmodem1k, send_job(&[&src]), recv_job(&dst));
    let mut sizes = Vec::new();
    let (sent, _) = link.drive(|way, bytes| {
        if way == Way::ToReceiver && is_block(&bytes) {
            sizes.push((bytes[0], bytes.len()));
        }
        bytes
    });
    assert!(matches!(sent, TransferStatus::Done(_)));
    assert_eq!(sizes, vec![(STX, 1029); 3]);
    assert_eq!(fs::read(&dst).unwrap(), data);
}

#[test]
fn ymodem_batch_carries_names_sizes_and_times() {
    let dir = TempDir::new();
    let mut first = pattern(1500);
    first[1498] = SUB;
    first[1499] = SUB;
    let first_path = dir.file("first.bin", &first);
    let stamp = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    File::options()
        .write(true)
        .open(&first_path)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    let empty_path = dir.file("empty.txt", b"");
    let exact = pattern(1024);
    let exact_path = dir.file("exact.bin", &exact);
    let out = dir.subdir("in");
    let mut link = pair(
        Protocol::Ymodem,
        send_job(&[&first_path, &empty_path, &exact_path]),
        recv_job(&out),
    );
    let (sent, received) = link.drive(pass);
    assert_eq!(done(&sent), "Sent 3 files (2524 bytes)");
    assert_eq!(done(&received), "Received 3 files (2524 bytes)");
    assert_eq!(fs::read(out.join("first.bin")).unwrap(), first);
    assert_eq!(fs::read(out.join("empty.txt")).unwrap(), b"");
    assert_eq!(fs::read(out.join("exact.bin")).unwrap(), exact);
    let modified = fs::metadata(out.join("first.bin"))
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(modified, stamp);
}

#[test]
fn ymodem_sends_a_short_tail_in_a_128_byte_block() {
    let dir = TempDir::new();
    let src = dir.file("a.bin", &pattern(1100));
    let out = dir.subdir("in");
    let mut link = pair(Protocol::Ymodem, send_job(&[&src]), recv_job(&out));
    let mut sizes = Vec::new();
    link.drive(|way, bytes| {
        if way == Way::ToReceiver && is_block(&bytes) {
            sizes.push(bytes.len());
        }
        bytes
    });
    // Header, 1024 + 76 bytes as 1024 + 128, the empty closing header.
    assert_eq!(sizes, vec![133, 1029, 133, 133]);
}

#[test]
fn a_damaged_block_is_asked_for_again() {
    let dir = TempDir::new();
    let mut data = pattern(1000);
    data[999] = 0x55;
    let src = dir.file("src.bin", &data);
    for flip in [10, 3 + SHORT_BLOCK, 3 + SHORT_BLOCK + 1] {
        let dst = dir.path(&format!("dst{flip}.bin"));
        let mut link = pair(Protocol::Xmodem, send_job(&[&src]), recv_job(&dst));
        let mut blocks = 0;
        let (sent, received) = link.drive(|way, mut bytes| {
            if way == Way::ToReceiver && is_block(&bytes) {
                blocks += 1;
                if blocks == 3 {
                    bytes[flip] ^= 0x01;
                }
            }
            bytes
        });
        assert!(matches!(sent, TransferStatus::Done(_)), "{flip}: {sent:?}");
        assert!(matches!(received, TransferStatus::Done(_)));
        assert_eq!(blocks, 9, "eight blocks and one repeated");
        assert_eq!(fs::read(&dst).unwrap(), data);
    }
}

#[test]
fn a_lost_block_is_sent_again_after_the_block_timeout() {
    let dir = TempDir::new();
    let data = pattern(500);
    let src = dir.file("src.bin", &data);
    let out = dir.subdir("in");
    let mut link = pair(Protocol::Ymodem, send_job(&[&src]), recv_job(&out));
    let start = link.now;
    let mut seen = 0;
    let mut resent_at = None;
    let (sent, _) = link.drive(|way, bytes| {
        if way == Way::ToReceiver && is_block(&bytes) {
            seen += 1;
            if seen == 2 {
                return Vec::new();
            }
            if seen == 3 {
                resent_at = Some(bytes.len());
            }
        }
        bytes
    });
    assert!(matches!(sent, TransferStatus::Done(_)), "{sent:?}");
    assert_eq!(resent_at, Some(1029));
    assert!(link.now - start >= Duration::from_secs(10));
    assert_eq!(fs::read(out.join("src.bin")).unwrap(), data);
}

#[test]
fn a_lost_ack_makes_a_duplicate_that_is_not_written_twice() {
    let dir = TempDir::new();
    let mut data = pattern(1000);
    data[999] = 0x55;
    let src = dir.file("src.bin", &data);
    let dst = dir.path("dst.bin");
    let mut link = pair(Protocol::Xmodem, send_job(&[&src]), recv_job(&dst));
    let mut acks = 0;
    let (sent, received) = link.drive(|way, bytes| {
        if way == Way::ToSender && bytes == [ACK] {
            acks += 1;
            if acks == 4 {
                return Vec::new();
            }
        }
        bytes
    });
    assert!(matches!(sent, TransferStatus::Done(_)), "{sent:?}");
    assert!(matches!(received, TransferStatus::Done(_)), "{received:?}");
    assert_eq!(fs::read(&dst).unwrap(), data);
}

#[test]
fn a_lost_header_ack_is_recovered_by_the_repeated_header() {
    let dir = TempDir::new();
    let data = pattern(300);
    let src = dir.file("src.bin", &data);
    let out = dir.subdir("in");
    let mut link = pair(Protocol::Ymodem, send_job(&[&src]), recv_job(&out));
    let mut dropped = false;
    let (sent, received) = link.drive(|way, bytes| {
        if way == Way::ToSender && bytes == [ACK, CRC_REQUEST] && !dropped {
            dropped = true;
            return Vec::new();
        }
        bytes
    });
    assert!(dropped);
    assert!(matches!(sent, TransferStatus::Done(_)), "{sent:?}");
    assert!(matches!(received, TransferStatus::Done(_)), "{received:?}");
    assert_eq!(fs::read(out.join("src.bin")).unwrap(), data);
}

#[test]
fn both_sides_give_up_when_every_block_is_damaged() {
    let dir = TempDir::new();
    let src = dir.file("src.bin", &pattern(300));
    let dst = dir.path("dst.bin");
    let mut link = pair(Protocol::Xmodem, send_job(&[&src]), recv_job(&dst));
    let mut blocks = 0;
    let (sent, received) = link.drive(|way, mut bytes| {
        if way == Way::ToReceiver && is_block(&bytes) {
            blocks += 1;
            bytes[20] ^= 0xFF;
        }
        bytes
    });
    assert!(!failed(&sent).is_empty() && !failed(&received).is_empty());
    assert_eq!(blocks, 11, "the first try and ten more");
    assert!(!dst.exists(), "the partial file is removed");
}

#[test]
fn the_sender_cancels_the_receiver_with_can_can() {
    let dir = TempDir::new();
    let src = dir.file("src.bin", &pattern(5000));
    let out = dir.subdir("in");
    let mut link = pair(Protocol::Ymodem, send_job(&[&src]), recv_job(&out));
    for _ in 0..6 {
        link.round(&mut pass);
    }
    assert!(out.join("src.bin").exists());
    link.sender.cancel();
    let cancel = link.sender.take_output();
    assert!(has_cancel(&cancel));
    assert_eq!(failed(&link.sender.poll(link.now)), "Cancelled");
    link.receiver.feed(&cancel, link.now);
    assert_eq!(
        failed(&link.receiver.poll(link.now)),
        "Cancelled by the sender"
    );
    assert!(!out.join("src.bin").exists(), "the partial file is removed");
}

#[test]
fn the_receiver_cancels_the_sender_with_can_can() {
    let dir = TempDir::new();
    let src = dir.file("src.bin", &pattern(5000));
    let dst = dir.path("dst.bin");
    let mut link = pair(Protocol::Xmodem1k, send_job(&[&src]), recv_job(&dst));
    for _ in 0..4 {
        link.round(&mut pass);
    }
    link.receiver.cancel();
    let cancel = link.receiver.take_output();
    assert!(has_cancel(&cancel));
    link.sender.feed(&cancel, link.now);
    assert_eq!(
        failed(&link.sender.poll(link.now)),
        "Cancelled by the receiver"
    );
    assert!(!dst.exists());
}

#[test]
fn a_single_can_does_not_stop_a_transfer() {
    let dir = TempDir::new();
    let src = dir.file("src.bin", &pattern(300));
    let now = Instant::now();
    let mut sender = start(Protocol::Xmodem, send_job(&[&src]), now).unwrap();
    sender.feed(&[CAN, CRC_REQUEST, CAN], now);
    assert_eq!(sender.poll(now), TransferStatus::Running);
    sender.feed(&[CAN], now);
    assert!(matches!(sender.poll(now), TransferStatus::Failed(_)));
}

#[test]
fn the_receiver_asks_every_three_seconds_and_gives_up_after_a_minute() {
    let dir = TempDir::new();
    let dst = dir.path("dst.bin");
    let t0 = Instant::now();
    let mut receiver = start(Protocol::Xmodem, recv_job(&dst), t0).unwrap();
    let mut asked = receiver.take_output();
    for second in 1..60 {
        let now = t0 + Duration::from_secs(second);
        assert_eq!(receiver.poll(now), TransferStatus::Running, "{second} s");
        asked.extend(receiver.take_output());
    }
    assert_eq!(asked.len(), 20);
    assert_eq!(&asked[..4], [CRC_REQUEST, CRC_REQUEST, CRC_REQUEST, NAK]);
    assert!(asked[3..].iter().all(|&b| b == NAK));
    let end = receiver.poll(t0 + Duration::from_secs(60));
    assert_eq!(failed(&end), "Timed out waiting for the sender");
    assert!(has_cancel(&receiver.take_output()));
    assert!(!dst.exists());
}

#[test]
fn the_sender_waits_a_minute_for_the_receiver() {
    let dir = TempDir::new();
    let src = dir.file("src.bin", &pattern(10));
    let t0 = Instant::now();
    let mut sender = start(Protocol::Xmodem, send_job(&[&src]), t0).unwrap();
    assert!(sender.take_output().is_empty());
    assert_eq!(
        sender.poll(t0 + Duration::from_secs(59)),
        TransferStatus::Running
    );
    let end = sender.poll(t0 + Duration::from_secs(60));
    assert_eq!(failed(&end), "Timed out waiting for the receiver");
}

#[test]
fn the_sender_repeats_a_block_every_ten_seconds_and_stops_after_ten_repeats() {
    let dir = TempDir::new();
    let src = dir.file("src.bin", &pattern(10));
    let t0 = Instant::now();
    let mut sender = start(Protocol::Xmodem, send_job(&[&src]), t0).unwrap();
    sender.feed(&[CRC_REQUEST], t0);
    let block = sender.take_output();
    assert_eq!(block.len(), 133);
    let at = |s: u64| t0 + Duration::from_secs(s);
    sender.poll(at(9));
    assert!(sender.take_output().is_empty(), "not yet at 9 s");
    for repeat in 1..=10 {
        assert_eq!(sender.poll(at(10 * repeat)), TransferStatus::Running);
        assert_eq!(sender.take_output(), block, "repeat {repeat}");
    }
    let end = sender.poll(at(110));
    assert!(matches!(end, TransferStatus::Failed(_)));
    assert!(has_cancel(&sender.take_output()));
}

#[test]
fn the_first_eot_is_answered_with_nak_and_the_second_with_ack() {
    let dir = TempDir::new();
    let dst = dir.path("dst.bin");
    let now = Instant::now();
    let mut receiver = start(Protocol::Xmodem, recv_job(&dst), now).unwrap();
    assert_eq!(receiver.take_output(), [CRC_REQUEST]);
    let data = vec![b'x'; SHORT_BLOCK];
    receiver.feed(&encode(1, &data, true), now);
    assert_eq!(receiver.take_output(), [ACK]);
    receiver.feed(&[EOT], now);
    assert_eq!(receiver.take_output(), [NAK]);
    assert_eq!(receiver.poll(now), TransferStatus::Running);
    receiver.feed(&[EOT], now);
    assert_eq!(receiver.take_output(), [ACK]);
    assert!(matches!(receiver.poll(now), TransferStatus::Done(_)));
    assert_eq!(fs::read(&dst).unwrap(), data);
}

#[test]
fn a_block_out_of_sequence_ends_the_transfer() {
    let dir = TempDir::new();
    let dst = dir.path("dst.bin");
    let now = Instant::now();
    let mut receiver = start(Protocol::Xmodem, recv_job(&dst), now).unwrap();
    receiver.take_output();
    receiver.feed(&encode(5, &[0; SHORT_BLOCK], true), now);
    assert!(failed(&receiver.poll(now)).contains("out of sequence"));
    assert!(has_cancel(&receiver.take_output()));
}

#[test]
fn a_ymodem_file_shorter_than_announced_fails_and_is_removed() {
    let dir = TempDir::new();
    let out = dir.subdir("in");
    let now = Instant::now();
    let mut receiver = start(Protocol::Ymodem, recv_job(&out), now).unwrap();
    receiver.take_output();
    receiver.feed(&encode(0, &ymodem::header("a.bin", 300, 0), true), now);
    assert_eq!(receiver.take_output(), [ACK, CRC_REQUEST]);
    receiver.feed(&encode(1, &[7; SHORT_BLOCK], true), now);
    receiver.feed(&[EOT], now);
    receiver.feed(&[EOT], now);
    assert!(failed(&receiver.poll(now)).contains("received 128 of 300 bytes"));
    assert!(!out.join("a.bin").exists());
}

#[test]
fn a_truncated_block_is_asked_for_after_a_second_of_silence() {
    let dir = TempDir::new();
    let dst = dir.path("dst.bin");
    let t0 = Instant::now();
    let mut receiver = start(Protocol::Xmodem, recv_job(&dst), t0).unwrap();
    receiver.take_output();
    let data = vec![b'y'; SHORT_BLOCK];
    receiver.feed(&encode(1, &data, true), t0);
    receiver.take_output();
    let block = encode(2, &data, true);
    receiver.feed(&block[..50], t0);
    receiver.poll(t0 + Duration::from_millis(900));
    assert!(receiver.take_output().is_empty());
    receiver.poll(t0 + Duration::from_secs(1));
    assert_eq!(receiver.take_output(), [NAK]);
    receiver.feed(&block, t0 + Duration::from_secs(1));
    assert_eq!(receiver.take_output(), [ACK]);
}

#[test]
fn received_names_are_sanitized() {
    for (raw, clean) in [
        ("plain.txt", "plain.txt"),
        ("../../etc/passwd", "passwd"),
        ("C:\\dir\\x.bin", "x.bin"),
        ("a:b*?.txt", "a_b__.txt"),
        ("tab\tname", "tab_name"),
        ("..", "file"),
        (".", "file"),
        ("dir/", "file"),
        ("name. ", "name"),
        (".hidden", ".hidden"),
        ("con.txt", "_con.txt"),
        ("LPT1", "_LPT1"),
        ("com10.txt", "com10.txt"),
        ("héllo.txt", "héllo.txt"),
    ] {
        assert_eq!(ymodem::sanitize_name(raw), clean, "{raw:?}");
    }
    assert_eq!(ymodem::sanitize_name(&"n".repeat(500)).len(), 200);
}

#[test]
fn a_taken_name_gets_a_numbered_suffix_and_the_old_file_stays() {
    let dir = TempDir::new();
    let out = dir.subdir("in");
    fs::write(out.join("a.bin"), b"old").unwrap();
    fs::write(out.join("a.bin.1"), b"older").unwrap();
    let src = dir.file("a.bin", &pattern(200));
    let mut link = pair(Protocol::Ymodem, send_job(&[&src]), recv_job(&out));
    let (_, received) = link.drive(pass);
    assert!(matches!(received, TransferStatus::Done(_)));
    assert_eq!(fs::read(out.join("a.bin")).unwrap(), b"old");
    assert_eq!(fs::read(out.join("a.bin.1")).unwrap(), b"older");
    assert_eq!(fs::read(out.join("a.bin.2")).unwrap(), pattern(200));
}

#[test]
fn the_header_names_the_file_and_gives_size_and_time() {
    let data = ymodem::header("x y.bin", 1234, 0o7654321);
    assert_eq!(data.len(), 128);
    let header = ymodem::parse_header(&data);
    assert_eq!(header.name, "x y.bin");
    assert_eq!(header.size, Some(1234));
    assert_eq!(header.mtime, Some(0o7654321));
    assert_eq!(ymodem::parse_header(&[0; 128]).name, "");
    let bare = ymodem::parse_header(b"only.bin\0");
    assert_eq!((bare.size, bare.mtime), (None, None));
}

#[test]
fn a_block_roundtrips_through_the_wire_format() {
    let data: Vec<u8> = (0..=255).cycle().take(1024).collect();
    for crc in [true, false] {
        let wire = encode(200, &data, crc);
        match parse(&wire, crc) {
            Parsed::Good(block) => assert_eq!((block.number, block.data), (200, data.clone())),
            other => panic!("{other:?}"),
        }
        assert_eq!(parse(&wire[..wire.len() - 1], crc), Parsed::More);
        let mut bad = wire.clone();
        bad[2] ^= 1;
        assert_eq!(parse(&bad, crc), Parsed::Bad, "number complement");
    }
}

#[test]
fn jobs_that_cannot_start_say_why() {
    let dir = TempDir::new();
    let src = dir.file("a.bin", b"abc");
    let other = dir.file("b.bin", b"abc");
    let now = Instant::now();
    let error = |result: Result<Box<dyn Transfer>, String>| result.err().expect("an error");
    assert!(error(start(Protocol::Xmodem, send_job(&[&src, &other]), now)).contains("one file"));
    assert!(error(start(Protocol::Ymodem, send_job(&[]), now)).contains("No file"));
    let missing = dir.path("missing.bin");
    assert!(error(start(Protocol::Ymodem, send_job(&[&missing]), now)).contains("Cannot read"));
    assert!(error(start(Protocol::Xmodem, send_job(&[&dir.0]), now)).contains("not a regular"));
    assert!(error(start(Protocol::Xmodem, recv_job(&src), now)).contains("already exists"));
    assert_eq!(fs::read(&src).unwrap(), b"abc", "an existing file is kept");
    assert!(error(start(Protocol::Ymodem, recv_job(&missing), now)).contains("not a directory"));
}

#[test]
fn a_peer_time_the_platform_cannot_hold_is_skipped() {
    let dir = TempDir::new();
    let out = dir.subdir("in");
    let now = Instant::now();
    let mut receiver = start(Protocol::Ymodem, recv_job(&out), now).unwrap();
    receiver.take_output();
    receiver.feed(&encode(0, &ymodem::header("a.bin", 3, u64::MAX), true), now);
    assert_eq!(receiver.take_output(), [ACK, CRC_REQUEST]);
    let mut data = b"abc".to_vec();
    data.resize(SHORT_BLOCK, SUB);
    receiver.feed(&encode(1, &data, true), now);
    receiver.feed(&[EOT, EOT], now);
    receiver.feed(&encode(0, &[0; SHORT_BLOCK], true), now);
    assert!(matches!(receiver.poll(now), TransferStatus::Done(_)));
    assert_eq!(fs::read(out.join("a.bin")).unwrap(), b"abc");
}

#[test]
fn a_late_duplicate_ack_does_not_skip_a_block() {
    let dir = TempDir::new();
    let data = pattern(300);
    let src = dir.file("src.bin", &data);
    for split in [false, true] {
        let dst = dir.path(&format!("dst{split}.bin"));
        let t0 = Instant::now();
        let mut sender = start(Protocol::Xmodem, send_job(&[&src]), t0).unwrap();
        let mut receiver = start(Protocol::Xmodem, recv_job(&dst), t0).unwrap();
        assert_eq!(receiver.take_output(), [CRC_REQUEST]);
        sender.feed(&[CRC_REQUEST], t0);
        let first = sender.take_output();
        // No answer in time: the block goes out again, and the receiver
        // acknowledges the block and its repeat.
        let later = t0 + Duration::from_secs(10);
        sender.poll(later);
        let repeat = sender.take_output();
        assert_eq!(repeat, first);
        receiver.feed(&first, later);
        receiver.feed(&repeat, later);
        assert_eq!(receiver.take_output(), [ACK, ACK]);
        if split {
            assert_eq!(sender.feed(&[ACK], later), 1);
            assert_eq!(sender.feed(&[ACK], later), 1);
        } else {
            assert_eq!(sender.feed(&[ACK, ACK], later), 2);
        }
        let second = sender.take_output();
        assert_eq!(second.len(), 133, "one block, not two (split: {split})");
        assert_eq!(second[1], 2, "block 2 follows block 1");
        receiver.feed(&second, later);
        let mut link = Pair::new(sender, receiver, later);
        // The receiver's ACK for block 2 is still in its output.
        let (sent, received) = link.drive(pass);
        assert!(matches!(sent, TransferStatus::Done(_)), "{sent:?}");
        assert!(matches!(received, TransferStatus::Done(_)), "{received:?}");
        assert_eq!(fs::read(&dst).unwrap(), data);
    }
}

#[test]
fn a_retransmission_the_port_never_took_is_dropped_when_its_block_is_acknowledged() {
    let dir = TempDir::new();
    let data = pattern(300);
    let src = dir.file("src.bin", &data);
    let dst = dir.path("dst.bin");
    let t0 = Instant::now();
    let mut sender = start(Protocol::Xmodem, send_job(&[&src]), t0).unwrap();
    let mut receiver = start(Protocol::Xmodem, recv_job(&dst), t0).unwrap();
    receiver.take_output();
    sender.feed(&[CRC_REQUEST], t0);
    let first = sender.take_output();
    receiver.feed(&first, t0);
    let ack = receiver.take_output();
    assert_eq!(ack, [ACK]);
    // No answer in time, so the block is queued again; the port is full and
    // the copy stays in the sender's output. Then the ACK of the first
    // block arrives.
    let later = t0 + Duration::from_secs(10);
    sender.poll(later);
    sender.feed(&ack, later);
    let out = sender.take_output();
    assert_eq!(
        out.len(),
        133,
        "block 2 only, not a copy of block 1 before it"
    );
    assert_eq!(out[1], 2);
    // Block 2 is lost; the receiver has seen nothing but block 1, and
    // nothing is left in the sender that its answer could be taken for an
    // ACK of block 2.
    let answer = receiver.take_output();
    assert!(answer.is_empty());
    sender.feed(&answer, later);
    assert!(
        sender.take_output().is_empty(),
        "block 3 went out unacknowledged"
    );
    assert_eq!(sender.poll(later), TransferStatus::Running);
    // The repeat of block 2 after the next timeout carries on normally.
    let mut link = Pair::new(sender, receiver, later + Duration::from_secs(10));
    let (sent, received) = link.drive(pass);
    assert!(matches!(sent, TransferStatus::Done(_)), "{sent:?}");
    assert!(matches!(received, TransferStatus::Done(_)), "{received:?}");
    assert_eq!(fs::read(&dst).unwrap(), data);
}

#[test]
fn a_block_that_lost_its_first_byte_is_dropped_not_read_for_eot() {
    let dir = TempDir::new();
    let dst = dir.path("dst.bin");
    let t0 = Instant::now();
    let mut receiver = start(Protocol::Xmodem, recv_job(&dst), t0).unwrap();
    receiver.take_output();
    let good = vec![b'g'; SHORT_BLOCK];
    let eots = vec![EOT; SHORT_BLOCK];
    for number in 1..=2 {
        receiver.feed(&encode(number, &good, true), t0);
    }
    assert_eq!(receiver.take_output(), [ACK, ACK]);
    // Block 3 without its SOH: its data is not a frame, however many EOT it
    // holds.
    let block = encode(3, &eots, true);
    receiver.feed(&block[1..], t0);
    assert_eq!(receiver.poll(t0), TransferStatus::Running);
    assert!(
        receiver.take_output().is_empty(),
        "nothing is answered while the line is busy"
    );
    let quiet = t0 + Duration::from_secs(1);
    assert_eq!(receiver.poll(quiet), TransferStatus::Running);
    assert_eq!(receiver.take_output(), [NAK]);
    receiver.feed(&block, quiet);
    assert_eq!(receiver.take_output(), [ACK]);
}

#[test]
fn a_stray_eot_is_not_confirmed_by_the_data_that_follows() {
    let dir = TempDir::new();
    let dst = dir.path("dst.bin");
    let t0 = Instant::now();
    let mut receiver = start(Protocol::Xmodem, recv_job(&dst), t0).unwrap();
    receiver.take_output();
    for number in 1..=3 {
        receiver.feed(&encode(number, &[b'a'; SHORT_BLOCK], true), t0);
    }
    receiver.take_output();
    // Block 4 lost its SOH: its number is taken for an EOT and answered
    // with NAK, but the 0x04 bytes in the data are no frame start.
    let block = encode(4, &[EOT; SHORT_BLOCK], true);
    receiver.feed(&block[1..], t0);
    assert_eq!(receiver.take_output(), [NAK]);
    assert_eq!(receiver.poll(t0), TransferStatus::Running);
    let quiet = t0 + Duration::from_secs(1);
    receiver.poll(quiet);
    assert_eq!(receiver.take_output(), [NAK]);
    // The EOT after that is a first one again.
    receiver.feed(&[EOT], quiet);
    assert_eq!(receiver.take_output(), [NAK]);
    assert_eq!(receiver.poll(quiet), TransferStatus::Running);
}

#[test]
fn a_crc_block_is_read_as_one_after_the_receiver_asked_for_the_checksum() {
    let dir = TempDir::new();
    let dst = dir.path("dst.bin");
    let t0 = Instant::now();
    let mut receiver = start(Protocol::Xmodem, recv_job(&dst), t0).unwrap();
    let mut asked = receiver.take_output();
    for second in [3, 6, 9] {
        receiver.poll(t0 + Duration::from_secs(second));
        asked.extend(receiver.take_output());
    }
    assert_eq!(asked, [CRC_REQUEST, CRC_REQUEST, CRC_REQUEST, NAK]);
    // The sender locked CRC on the first `C`; its first block was lost and
    // comes again after the NAK. A CRC of 0x04 0x04 must not look like EOTs.
    let late = t0 + Duration::from_secs(9);
    let data = (0..SHORT_BLOCK).map(|i| i as u8).collect::<Vec<_>>();
    let mut block = encode(1, &data, true);
    let end = block.len();
    block[end - 2..].copy_from_slice(&[EOT, EOT]);
    receiver.feed(&block, late);
    assert!(receiver.take_output().is_empty(), "a bad CRC is not an ACK");
    let quiet = late + Duration::from_secs(1);
    receiver.poll(quiet);
    assert_eq!(receiver.take_output(), [NAK]);
    receiver.feed(&encode(1, &data, true), quiet);
    assert_eq!(receiver.take_output(), [ACK]);
    receiver.feed(&[EOT], quiet);
    receiver.feed(&[EOT], quiet);
    assert!(matches!(receiver.poll(quiet), TransferStatus::Done(_)));
    assert_eq!(fs::read(&dst).unwrap(), data);
}

#[test]
fn a_ymodem_receiver_keeps_asking_for_the_next_header_until_the_closing_one() {
    let dir = TempDir::new();
    let out = dir.subdir("in");
    let t0 = Instant::now();
    let mut receiver = start(Protocol::Ymodem, recv_job(&out), t0).unwrap();
    receiver.take_output();
    receiver.feed(&encode(0, &ymodem::header("a.bin", 4, 0), true), t0);
    receiver.feed(&encode(1, &[7; SHORT_BLOCK], true), t0);
    receiver.feed(&[EOT, EOT], t0);
    assert_eq!(
        receiver.take_output(),
        [ACK, CRC_REQUEST, ACK, NAK, ACK, CRC_REQUEST]
    );
    // No header for 55 seconds: still waiting, and asking.
    for second in 1..55 {
        let now = t0 + Duration::from_secs(second);
        assert_eq!(receiver.poll(now), TransferStatus::Running, "{second} s");
    }
    let asked = receiver.take_output();
    assert!(
        asked.len() >= 10 && asked.iter().all(|&b| b == CRC_REQUEST),
        "{asked:?}"
    );
    let late = t0 + Duration::from_secs(55);
    receiver.feed(&encode(0, &[0; SHORT_BLOCK], true), late);
    assert!(done(&receiver.poll(late)).contains("a.bin"));
    assert_eq!(fs::read(out.join("a.bin")).unwrap(), [7; 4]);

    // A sender that never comes back after the first file ends the batch
    // as failed, the finished file stays.
    let other = dir.subdir("again");
    let mut receiver = start(Protocol::Ymodem, recv_job(&other), t0).unwrap();
    receiver.take_output();
    receiver.feed(&encode(0, &ymodem::header("b.bin", 4, 0), true), t0);
    receiver.feed(&encode(1, &[9; SHORT_BLOCK], true), t0);
    receiver.feed(&[EOT, EOT], t0);
    let end = receiver.poll(t0 + Duration::from_secs(60));
    assert_eq!(failed(&end), "Timed out waiting for the sender");
    assert_eq!(fs::read(other.join("b.bin")).unwrap(), [9; 4]);
}

#[test]
fn bytes_after_the_final_frame_are_left_to_the_terminal() {
    let dir = TempDir::new();
    let now = Instant::now();

    // XMODEM receiver: the second EOT ends the file.
    let dst = dir.path("x.bin");
    let mut receiver = start(Protocol::Xmodem, recv_job(&dst), now).unwrap();
    receiver.take_output();
    receiver.feed(&encode(1, &[b'x'; SHORT_BLOCK], true), now);
    assert_eq!(receiver.feed(&[EOT], now), 1);
    assert_eq!(receiver.feed(&[EOT, b'o', b'k'], now), 1);
    assert!(matches!(receiver.poll(now), TransferStatus::Done(_)));
    assert_eq!(receiver.feed(b"ok", now), 0);

    // YMODEM receiver: the empty header ends the batch.
    let out = dir.subdir("in");
    let mut receiver = start(Protocol::Ymodem, recv_job(&out), now).unwrap();
    receiver.take_output();
    let closing = encode(0, &[0; SHORT_BLOCK], true);
    let mut bytes = closing.clone();
    bytes.extend_from_slice(b"login:");
    assert_eq!(receiver.feed(&bytes, now), closing.len());
    assert!(matches!(receiver.poll(now), TransferStatus::Done(_)));

    // Sender: the ACK of the EOT ends the file.
    let src = dir.file("src.bin", &pattern(10));
    let mut sender = start(Protocol::Xmodem, send_job(&[&src]), now).unwrap();
    sender.feed(&[CRC_REQUEST], now);
    sender.take_output();
    sender.feed(&[ACK], now);
    assert_eq!(sender.take_output(), [EOT]);
    assert_eq!(sender.feed(&[ACK, b'l', b'o'], now), 1);
    assert!(matches!(sender.poll(now), TransferStatus::Done(_)));
}
