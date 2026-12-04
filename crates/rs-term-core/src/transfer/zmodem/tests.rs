use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use super::frame::*;
use super::recv::{sanitize_name, Receiver};
use super::send::{Sender, STREAM_SILENCE};
use super::{abort_sequence, MAX_RETRIES, TIMEOUT};
use crate::transfer::{Transfer, TransferStatus};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "rs-term-zmodem-{}-{tag}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Deterministic bytes covering every value.
fn pattern(len: usize, seed: u32) -> Vec<u8> {
    let mut x = seed | 1;
    (0..len)
        .map(|i| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            if i % 7 == 0 {
                (i % 256) as u8
            } else {
                (x >> 8) as u8
            }
        })
        .collect()
}

fn write_files(dir: &Path, specs: &[(&str, &[u8])]) -> Vec<PathBuf> {
    specs
        .iter()
        .map(|(name, data)| {
            let path = dir.join(name);
            fs::write(&path, data).expect("write source");
            path
        })
        .collect()
}

fn decode(bytes: &[u8]) -> Vec<Event> {
    let mut events = Vec::new();
    let mut dec = Decoder::new();
    let mut at = 0;
    while at < bytes.len() {
        at += dec.push(&bytes[at..], &mut events);
    }
    events
}

fn headers(bytes: &[u8]) -> Vec<Header> {
    decode(bytes)
        .into_iter()
        .filter_map(|e| match e {
            Event::Header(h) => Some(h),
            _ => None,
        })
        .collect()
}

fn hex(h: Header) -> Vec<u8> {
    let mut out = Vec::new();
    Encoder::new(false).hex_header(&mut out, h);
    out
}

fn zfile_frame(name: &str, size: u64) -> Vec<u8> {
    zfile_info_frame(&format!("{name}\0{size} 0 100644 0 1 {size}\0"))
}

fn zfile_info_frame(info: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = Encoder::new(false);
    enc.bin_header(&mut out, Header::flags(ZFILE, 1), true);
    enc.subpacket(&mut out, info.as_bytes(), ZCRCW, true);
    out
}

fn zdata_frame(pos: u32, chunks: &[(&[u8], u8)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = Encoder::new(false);
    enc.bin_header(&mut out, Header::pos(ZDATA, pos), true);
    for (data, end) in chunks {
        enc.subpacket(&mut out, data, *end, true);
    }
    out
}

fn bin(h: Header, wide: bool) -> Vec<u8> {
    let mut out = Vec::new();
    Encoder::new(false).bin_header(&mut out, h, wide);
    out
}

// --- Wire format ---------------------------------------------------------

#[test]
fn crc_check_values() {
    assert_eq!(crc16(b"123456789"), 0x31C3);
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    assert_eq!(crc16(&[]), 0);
    assert_eq!(crc32(&[]), 0);
}

#[test]
fn hex_headers_match_known_frames() {
    assert_eq!(
        hex(Header::pos(ZRQINIT, 0)),
        b"**\x18B00000000000000\r\x8a\x11"
    );
    assert_eq!(
        hex(Header::zrinit(CANFDX | CANOVIO | CANFC32, 0)),
        b"**\x18B0100000023be50\r\x8a\x11"
    );
    // ZACK and ZFIN carry no trailing XON.
    assert_eq!(hex(Header::pos(ZFIN, 0)).last(), Some(&0x8a));
    assert_eq!(hex(Header::pos(ZACK, 1)).last(), Some(&0x8a));
}

#[test]
fn headers_round_trip_in_every_form_and_chunking() {
    let cases = [
        Header::pos(ZRPOS, 0),
        Header::pos(ZRPOS, 0x1811_1310),
        Header::pos(ZEOF, u32::MAX),
        Header::zrinit(CANFDX | CANFC32 | ESCCTL, 4096),
        Header::flags(ZFILE, 1),
    ];
    for h in cases {
        let forms = [
            hex(h),
            bin(h, false),
            bin(h, true),
            // Escaping everything a line might eat must not change the result.
            {
                let mut out = Vec::new();
                Encoder::new(true).bin_header(&mut out, h, true);
                out
            },
        ];
        for wire in forms {
            // Hex headers deliver at their LF; bin headers at the CRC. Data
            // follows only after ZFILE / ZDATA headers, so append a closer.
            let events = decode(&wire);
            assert_eq!(events.first(), Some(&Event::Header(h)), "{wire:?}");

            let mut dec = Decoder::new();
            let mut split = Vec::new();
            for b in &wire {
                dec.push(&[*b], &mut split);
            }
            assert_eq!(split.first(), Some(&Event::Header(h)), "{wire:?}");
        }
    }
}

#[test]
fn escaping_round_trips_every_byte_value() {
    let mut data: Vec<u8> = (0..=255u8).collect();
    data.extend_from_slice(b"@\r@\r\x8d@\x8d");
    data.extend((0..=255u8).rev());
    for escctl in [false, true] {
        for wide in [false, true] {
            for end in [ZCRCE, ZCRCG, ZCRCQ, ZCRCW] {
                let mut wire = Vec::new();
                let mut enc = Encoder::new(escctl);
                enc.bin_header(&mut wire, Header::pos(ZDATA, 7), wide);
                let start = wire.len();
                enc.subpacket(&mut wire, &data, end, wide);
                let body = &wire[start..];
                let body = if end == ZCRCW {
                    &body[..body.len() - 1]
                } else {
                    body
                };
                // No byte the line may swallow survives unescaped.
                assert!(
                    !body
                        .iter()
                        .any(|b| matches!(b, 0x10 | 0x11 | 0x13 | 0x90 | 0x91 | 0x93)),
                    "escctl={escctl} wide={wide}"
                );
                if escctl {
                    let mut it = body.iter();
                    while let Some(&b) = it.next() {
                        if b == ZDLE {
                            it.next();
                        } else {
                            assert!(b & 0x60 != 0, "raw control byte {b:#x}");
                        }
                    }
                }
                let events = decode(&wire);
                assert_eq!(
                    events.last(),
                    Some(&Event::Data {
                        data: data.clone(),
                        end
                    }),
                    "escctl={escctl} wide={wide} end={end}"
                );
            }
        }
    }
}

#[test]
fn cr_after_at_is_escaped_only_there() {
    let mut out = Vec::new();
    let mut enc = Encoder::new(false);
    for b in [b'@', 0x0d, 0x0d] {
        enc.push(&mut out, b);
    }
    assert_eq!(out, [b'@', ZDLE, 0x4d, 0x0d]);
}

#[test]
fn bad_crc_is_reported_and_the_decoder_resyncs() {
    let mut wire = zdata_frame(0, &[(b"hello world", ZCRCG)]);
    let flip = wire.len() - 8;
    wire[flip] ^= 0x04;
    wire.extend(hex(Header::pos(ZRPOS, 11)));
    let events = decode(&wire);
    assert_eq!(events[0], Event::Header(Header::pos(ZDATA, 0)));
    assert_eq!(events[1], Event::BadData);
    assert_eq!(events[2], Event::Header(Header::pos(ZRPOS, 11)));

    let mut bad = bin(Header::pos(ZRPOS, 5), false);
    let last = bad.len() - 1;
    bad[last] ^= 0x01;
    assert_eq!(decode(&bad), [Event::BadHeader]);
    let mut hexed = hex(Header::pos(ZRPOS, 5));
    hexed[6] = b'f';
    assert_eq!(decode(&hexed)[0], Event::BadHeader);
}

#[test]
fn data_frame_delivers_subpackets_in_order() {
    let mut wire = zdata_frame(1024, &[(b"aaaa", ZCRCG), (b"bbbb", ZCRCQ), (b"", ZCRCE)]);
    wire.extend(bin(Header::pos(ZEOF, 1032), true));
    let events = decode(&wire);
    assert_eq!(
        events,
        [
            Event::Header(Header::pos(ZDATA, 1024)),
            Event::Data {
                data: b"aaaa".to_vec(),
                end: ZCRCG
            },
            Event::Data {
                data: b"bbbb".to_vec(),
                end: ZCRCQ
            },
            Event::Data {
                data: Vec::new(),
                end: ZCRCE
            },
            Event::Header(Header::pos(ZEOF, 1032)),
        ]
    );
}

#[test]
fn five_cans_in_a_row_cancel() {
    assert_eq!(decode(&[CAN; 5]), [Event::Cancel]);
    assert_eq!(decode(&abort_sequence()), [Event::Cancel]);
    let mut dec = Decoder::new();
    let mut events = Vec::new();
    for _ in 0..4 {
        dec.push(&[CAN], &mut events);
    }
    dec.push(b"x", &mut events);
    dec.push(&[CAN; 4], &mut events);
    assert!(!events.contains(&Event::Cancel));
}

#[test]
fn names_are_made_safe() {
    assert_eq!(sanitize_name("../../etc/passwd"), "passwd");
    assert_eq!(sanitize_name("C:\\Users\\me\\a.txt"), "a.txt");
    assert_eq!(sanitize_name("we<i>rd:na?me*.txt"), "we_i_rd_na_me_.txt");
    assert_eq!(sanitize_name(".."), "file");
    assert_eq!(sanitize_name(""), "file");
    assert_eq!(sanitize_name("dir/"), "file");
    assert_eq!(sanitize_name("name. "), "name");
    assert_eq!(sanitize_name("con.txt"), "_con.txt");
    assert_eq!(sanitize_name("COM1"), "_COM1");
    assert_eq!(sanitize_name("computer.txt"), "computer.txt");
    assert_eq!(sanitize_name("a\x07b"), "a_b");
    assert!(sanitize_name(&"x".repeat(1000)).len() <= 200);
}

// --- In-memory transfers ---------------------------------------------------

struct Outcome {
    sender: TransferStatus,
    receiver: TransferStatus,
    /// Everything the sender wrote, before any corruption.
    wire: Vec<u8>,
    /// Headers the receiver wrote.
    replies: Vec<Header>,
}

/// Runs both machines against each other; `damage` may change the bytes
/// travelling to the receiver (given the offset of the chunk in the stream).
fn run(
    sender: &mut dyn Transfer,
    receiver: &mut dyn Transfer,
    mut damage: impl FnMut(usize, &mut Vec<u8>),
) -> Outcome {
    let mut now = Instant::now();
    let mut wire = Vec::new();
    let mut replies = Vec::new();
    let mut statuses = (TransferStatus::Running, TransferStatus::Running);
    for _ in 0..5000 {
        now += Duration::from_millis(10);
        let mut to_rx = sender.take_output();
        let offset = wire.len();
        wire.extend_from_slice(&to_rx);
        damage(offset, &mut to_rx);
        receiver.feed(&to_rx, now);
        let to_tx = receiver.take_output();
        replies.extend(headers(&to_tx));
        sender.feed(&to_tx, now);
        statuses = (sender.poll(now), receiver.poll(now));
        if statuses.0 != TransferStatus::Running && statuses.1 != TransferStatus::Running {
            break;
        }
    }
    // Whatever is still queued (the closing OO) belongs to the transfer.
    let tail = sender.take_output();
    wire.extend_from_slice(&tail);
    Outcome {
        sender: statuses.0,
        receiver: statuses.1,
        wire,
        replies,
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn assert_done(outcome: &Outcome) {
    assert!(
        matches!(outcome.sender, TransferStatus::Done(_)),
        "sender: {:?}",
        outcome.sender
    );
    assert!(
        matches!(outcome.receiver, TransferStatus::Done(_)),
        "receiver: {:?}",
        outcome.receiver
    );
}

fn same_content(dir: &Path, name: &str, expected: &[u8]) {
    let got = fs::read(dir.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
    assert!(
        got == expected,
        "{name}: content differs ({} vs {} bytes)",
        got.len(),
        expected.len()
    );
}

fn transfer_all(flags: u8, buf: u16) -> (Outcome, TempDir) {
    let src = TempDir::new("src");
    let dest = TempDir::new("dest");
    let big = pattern(70_001, 7);
    let exact = pattern(2048, 9);
    let files = write_files(
        src.path(),
        &[("empty.bin", &[]), ("big.bin", &big), ("exact.bin", &exact)],
    );
    let now = Instant::now();
    let mut sender = Sender::new(files, now).expect("sender");
    let mut receiver =
        Receiver::with_caps(dest.path().to_path_buf(), now, flags, buf).expect("receiver");
    let outcome = run(&mut sender, &mut receiver, |_, _| {});
    assert_done(&outcome);
    same_content(dest.path(), "empty.bin", &[]);
    same_content(dest.path(), "big.bin", &big);
    same_content(dest.path(), "exact.bin", &exact);
    assert_eq!(sender.progress().files_done, 3);
    assert_eq!(receiver.progress().files_done, 3);
    assert_eq!(receiver.progress().file, "exact.bin");
    assert_eq!(receiver.progress().bytes, 2048);
    assert_eq!(receiver.progress().total, Some(2048));
    assert_eq!(
        outcome.receiver,
        TransferStatus::Done("ZMODEM: received 3 files".to_string())
    );
    assert!(outcome.wire.ends_with(b"OO"));
    (outcome, dest)
}

#[test]
fn round_trip_with_crc32() {
    let (outcome, _dest) = transfer_all(CANFDX | CANOVIO | CANFC32, 0);
    assert!(contains(&outcome.wire, &[ZPAD, ZDLE, ZBIN32]));
    assert!(!contains(&outcome.wire, &[ZPAD, ZDLE, ZBIN]));
}

#[test]
fn round_trip_with_crc16() {
    let (outcome, _dest) = transfer_all(CANFDX | CANOVIO, 0);
    assert!(contains(&outcome.wire, &[ZPAD, ZDLE, ZBIN]));
    assert!(!contains(&outcome.wire, &[ZPAD, ZDLE, ZBIN32]));
}

#[test]
fn round_trip_with_receiver_window() {
    let (outcome, _dest) = transfer_all(CANFDX | CANOVIO | CANFC32, 4096);
    // Every window ends with a ZCRCW the receiver acknowledges.
    let acks = outcome.replies.iter().filter(|h| h.kind == ZACK).count();
    assert!(acks >= 70_000 / 4096, "{acks}");
    transfer_all(CANFDX | CANOVIO, 700);
}

#[test]
fn round_trip_with_escaped_control_characters() {
    transfer_all(CANFDX | CANOVIO | CANFC32 | ESCCTL, 0);
}

#[test]
fn round_trip_without_full_duplex() {
    let (outcome, _dest) = transfer_all(CANFC32, 0);
    let acks = outcome.replies.iter().filter(|h| h.kind == ZACK).count();
    assert!(acks >= 68, "{acks}");
}

fn recover_from(damage: impl FnMut(usize, &mut Vec<u8>), flags: u8) {
    let src = TempDir::new("src");
    let dest = TempDir::new("dest");
    let big = pattern(150_000, 3);
    let files = write_files(src.path(), &[("big.bin", &big)]);
    let now = Instant::now();
    let mut sender = Sender::new(files, now).expect("sender");
    let mut receiver =
        Receiver::with_caps(dest.path().to_path_buf(), now, flags, 0).expect("receiver");
    let outcome = run(&mut sender, &mut receiver, damage);
    assert_done(&outcome);
    same_content(dest.path(), "big.bin", &big);
    let repairs = outcome
        .replies
        .iter()
        .filter(|h| h.kind == ZRPOS && h.position() > 0)
        .count();
    assert!(repairs >= 1, "no ZRPOS after the damage");
}

#[test]
fn flipped_bytes_are_repaired_with_zrpos() {
    for flags in [CANFDX | CANOVIO | CANFC32, CANFDX | CANOVIO] {
        let mut done = false;
        recover_from(
            |offset, chunk| {
                if !done && offset + chunk.len() > 30_000 && offset <= 30_000 {
                    chunk[30_000 - offset] ^= 0x20;
                    done = true;
                }
            },
            flags,
        );
        assert!(done);
    }
}

#[test]
fn lost_bytes_are_repaired_with_zrpos() {
    let mut done = false;
    recover_from(
        |offset, chunk| {
            if !done && offset + chunk.len() > 40_000 && offset <= 40_000 {
                let at = 40_000 - offset;
                chunk.drain(at..(at + 50).min(chunk.len()));
                done = true;
            }
        },
        CANFDX | CANOVIO | CANFC32,
    );
    assert!(done);
}

#[test]
fn repeated_damage_still_converges() {
    let mut count = 0;
    recover_from(
        |offset, chunk| {
            // Hit the first chunk that covers each of these offsets.
            for target in [20_000usize, 60_000, 100_000] {
                if offset <= target && target < offset + chunk.len() {
                    chunk[target - offset] ^= 0x01;
                    count += 1;
                }
            }
        },
        CANFDX | CANOVIO | CANFC32,
    );
    assert!(count >= 3);
}

#[test]
fn receiver_never_overwrites() {
    let src = TempDir::new("src");
    let other = TempDir::new("other");
    let dest = TempDir::new("dest");
    fs::write(dest.path().join("a.txt"), b"old").expect("seed");
    let files = vec![
        write_files(src.path(), &[("a.txt", b"first")]).remove(0),
        write_files(other.path(), &[("a.txt", b"second")]).remove(0),
    ];
    let now = Instant::now();
    let mut sender = Sender::new(files, now).expect("sender");
    let mut receiver = Receiver::new(dest.path().to_path_buf(), now).expect("receiver");
    assert_done(&run(&mut sender, &mut receiver, |_, _| {}));
    same_content(dest.path(), "a.txt", b"old");
    same_content(dest.path(), "a.txt.1", b"first");
    same_content(dest.path(), "a.txt.2", b"second");
}

// --- Cancel, timeouts, protocol corners -------------------------------------

fn one_file_sender(src: &TempDir, now: Instant) -> Sender {
    let files = write_files(src.path(), &[("f.bin", &pattern(3000, 5))]);
    Sender::new(files, now).expect("sender")
}

fn failed_with(status: TransferStatus, text: &str) {
    match status {
        TransferStatus::Failed(msg) => assert!(msg.contains(text), "{msg}"),
        other => panic!("expected Failed({text}), got {other:?}"),
    }
}

#[test]
fn peer_cancel_ends_both_sides() {
    let src = TempDir::new("src");
    let dest = TempDir::new("dest");
    let now = Instant::now();
    let mut sender = one_file_sender(&src, now);
    sender.take_output();
    sender.feed(&[CAN; 5], now);
    failed_with(sender.poll(now), "canceled by the receiver");
    assert!(
        sender.take_output().is_empty(),
        "no abort sequence for a peer abort"
    );

    let mut receiver = Receiver::new(dest.path().to_path_buf(), now).expect("receiver");
    receiver.take_output();
    receiver.feed(b"junk\x18\x18\x18\x18\x18", now);
    failed_with(receiver.poll(now), "canceled by the sender");
}

#[test]
fn local_cancel_sends_the_abort_sequence() {
    let src = TempDir::new("src");
    let dest = TempDir::new("dest");
    let now = Instant::now();
    let mut sender = one_file_sender(&src, now);
    sender.cancel();
    assert_eq!(sender.take_output(), abort_sequence());
    failed_with(sender.poll(now), "canceled");
    assert_eq!(&abort_sequence()[..8], &[CAN; 8]);
    assert_eq!(&abort_sequence()[8..], &[BS; 8]);

    let mut receiver = Receiver::new(dest.path().to_path_buf(), now).expect("receiver");
    receiver.cancel();
    assert_eq!(receiver.take_output(), abort_sequence());
    failed_with(receiver.poll(now), "canceled");
}

#[test]
fn sender_repeats_then_gives_up_on_a_silent_peer() {
    let src = TempDir::new("src");
    let t0 = Instant::now();
    let mut sender = one_file_sender(&src, t0);
    let first = sender.take_output();
    assert_eq!(headers(&first), [Header::pos(ZRQINIT, 0)]);

    assert_eq!(
        sender.poll(t0 + TIMEOUT - Duration::from_millis(1)),
        TransferStatus::Running
    );
    assert!(sender.take_output().is_empty());
    let mut now = t0;
    for _ in 0..MAX_RETRIES {
        now += TIMEOUT;
        assert_eq!(sender.poll(now), TransferStatus::Running);
        assert_eq!(sender.take_output(), first);
    }
    now += TIMEOUT;
    failed_with(sender.poll(now), "timed out");
    assert_eq!(sender.take_output(), abort_sequence());
}

#[test]
fn any_header_from_the_peer_restarts_the_timeout() {
    let src = TempDir::new("src");
    let t0 = Instant::now();
    let mut sender = one_file_sender(&src, t0);
    sender.take_output();
    let mut now = t0;
    for _ in 0..(MAX_RETRIES * 3) {
        now += TIMEOUT - Duration::from_secs(1);
        sender.feed(&hex(Header::zrinit(CANFDX | CANOVIO, 0)), now);
        sender.poll(now);
        sender.take_output();
    }
    assert_eq!(sender.poll(now), TransferStatus::Running);
}

#[test]
fn receiver_repeats_zrinit_then_gives_up() {
    let dest = TempDir::new("dest");
    let t0 = Instant::now();
    let mut receiver = Receiver::new(dest.path().to_path_buf(), t0).expect("receiver");
    let first = receiver.take_output();
    let h = headers(&first)[0];
    assert_eq!(h.kind, ZRINIT);
    assert_eq!(h.f0(), CANFDX | CANOVIO | CANFC32);
    let mut now = t0;
    for _ in 0..MAX_RETRIES {
        now += TIMEOUT;
        assert_eq!(receiver.poll(now), TransferStatus::Running);
        assert_eq!(receiver.take_output(), first);
    }
    now += TIMEOUT;
    failed_with(receiver.poll(now), "timed out");
}

#[test]
fn receiver_asks_for_the_missing_data_when_the_stream_stalls() {
    let dest = TempDir::new("dest");
    let t0 = Instant::now();
    let mut receiver = Receiver::new(dest.path().to_path_buf(), t0).expect("receiver");
    receiver.take_output();
    receiver.feed(&zfile_frame("x.bin", 300), t0);
    assert_eq!(headers(&receiver.take_output()), [Header::pos(ZRPOS, 0)]);
    receiver.feed(&zdata_frame(0, &[(&[1u8; 100], ZCRCG)]), t0);
    assert!(receiver.take_output().is_empty());
    assert_eq!(receiver.progress().bytes, 100);
    let late = t0 + TIMEOUT;
    assert_eq!(receiver.poll(late), TransferStatus::Running);
    assert_eq!(headers(&receiver.take_output()), [Header::pos(ZRPOS, 100)]);
}

#[test]
fn receiver_resyncs_on_wrong_position_and_bad_data() {
    let dest = TempDir::new("dest");
    let t0 = Instant::now();
    let mut receiver = Receiver::new(dest.path().to_path_buf(), t0).expect("receiver");
    receiver.take_output();
    receiver.feed(&zfile_frame("x.bin", 300), t0);
    receiver.take_output();
    receiver.feed(&zdata_frame(0, &[(&[1u8; 100], ZCRCG)]), t0);

    // A frame that starts elsewhere is not written.
    receiver.feed(&zdata_frame(500, &[(&[2u8; 100], ZCRCG)]), t0);
    assert_eq!(headers(&receiver.take_output()), [Header::pos(ZRPOS, 100)]);
    assert_eq!(receiver.progress().bytes, 100);

    // Neither is a subpacket with a bad CRC, and only one ZRPOS is asked for.
    let mut bad = zdata_frame(100, &[(&[3u8; 100], ZCRCG), (&[4u8; 100], ZCRCG)]);
    bad[40] ^= 0x01;
    receiver.feed(&bad, t0);
    assert_eq!(headers(&receiver.take_output()), [Header::pos(ZRPOS, 100)]);
    assert_eq!(receiver.progress().bytes, 100);

    // A ZEOF from before the repair is stale.
    receiver.feed(&bin(Header::pos(ZEOF, 300), true), t0);
    assert!(receiver.take_output().is_empty());
    assert_eq!(receiver.poll(t0), TransferStatus::Running);
}

#[test]
fn receiver_checks_the_size_at_zeof() {
    let dest = TempDir::new("dest");
    let t0 = Instant::now();
    let mut receiver = Receiver::new(dest.path().to_path_buf(), t0).expect("receiver");
    receiver.take_output();
    receiver.feed(&zfile_frame("x.bin", 10), t0);
    receiver.feed(&zdata_frame(0, &[(&[1u8; 5], ZCRCE)]), t0);
    receiver.feed(&bin(Header::pos(ZEOF, 5), true), t0);
    failed_with(receiver.poll(t0), "received 5 of 10 bytes");
}

#[test]
fn receiver_waits_briefly_for_oo_after_zfin() {
    let dest = TempDir::new("dest");
    let t0 = Instant::now();
    let mut receiver = Receiver::new(dest.path().to_path_buf(), t0).expect("receiver");
    receiver.take_output();
    receiver.feed(&hex(Header::pos(ZFIN, 0)), t0);
    assert_eq!(headers(&receiver.take_output()), [Header::pos(ZFIN, 0)]);
    assert_eq!(receiver.poll(t0), TransferStatus::Running);
    receiver.feed(b"O", t0);
    assert_eq!(receiver.poll(t0), TransferStatus::Running);
    assert_eq!(
        receiver.poll(t0 + Duration::from_secs(1)),
        TransferStatus::Done("ZMODEM: received 0 files".to_string())
    );

    let mut quick = Receiver::new(dest.path().to_path_buf(), t0).expect("receiver");
    quick.feed(&hex(Header::pos(ZFIN, 0)), t0);
    quick.feed(b"OO", t0);
    assert!(matches!(quick.poll(t0), TransferStatus::Done(_)));
}

#[test]
fn sender_follows_zskip_zrpos_and_znak() {
    let src = TempDir::new("src");
    let a = pattern(3000, 1);
    let files = write_files(src.path(), &[("a.bin", &a), ("b.bin", b"bb")]);
    let t0 = Instant::now();
    let mut sender = Sender::new(files, t0).expect("sender");
    sender.take_output();
    sender.feed(&hex(Header::zrinit(CANFDX | CANOVIO | CANFC32, 0)), t0);
    let zfile = sender.take_output();
    assert_eq!(headers(&zfile)[0].kind, ZFILE);
    assert!(contains(&zfile, b"a.bin"));
    assert_eq!(sender.progress().file, "a.bin");
    assert_eq!(sender.progress().total, Some(3000));

    // A garbled ZFILE makes the receiver ZNAK; the same frame goes out again.
    sender.feed(&hex(Header::pos(ZNAK, 0)), t0);
    assert_eq!(sender.take_output(), zfile);

    // Resume in the middle: ZDATA starts there and carries the rest.
    sender.feed(&hex(Header::pos(ZRPOS, 1500)), t0);
    let events = decode(&sender.take_output());
    assert_eq!(events[0], Event::Header(Header::pos(ZDATA, 1500)));
    let sent: usize = events
        .iter()
        .map(|e| match e {
            Event::Data { data, .. } => data.len(),
            _ => 0,
        })
        .sum();
    assert_eq!(sent, 1500);
    assert_eq!(events.last(), Some(&Event::Header(Header::pos(ZEOF, 3000))));

    // The receiver does not want the rest: next file.
    sender.feed(&hex(Header::pos(ZSKIP, 0)), t0);
    let next = sender.take_output();
    assert!(contains(&next, b"b.bin"));
    sender.feed(&hex(Header::pos(ZSKIP, 0)), t0);
    assert_eq!(headers(&sender.take_output()), [Header::pos(ZFIN, 0)]);
    sender.feed(&hex(Header::pos(ZFIN, 0)), t0);
    assert_eq!(sender.take_output(), b"OO");
    assert_eq!(
        sender.poll(t0),
        TransferStatus::Done("ZMODEM: sent 0 files".to_string())
    );
}

#[test]
fn sender_answers_zcrc_with_the_file_crc32_and_carries_on() {
    let src = TempDir::new("src");
    let data = pattern(3000, 5);
    let t0 = Instant::now();
    let mut sender = one_file_sender(&src, t0);
    sender.take_output();
    sender.feed(&hex(Header::zrinit(CANFDX | CANOVIO | CANFC32, 0)), t0);
    assert_eq!(headers(&sender.take_output())[0].kind, ZFILE);

    // 0 asks for the whole file, N for its first N bytes.
    sender.feed(&hex(Header::pos(ZCRC, 0)), t0);
    assert_eq!(
        headers(&sender.take_output()),
        [Header::pos(ZCRC, crc32(&data))]
    );
    sender.feed(&hex(Header::pos(ZCRC, 1000)), t0);
    assert_eq!(
        headers(&sender.take_output()),
        [Header::pos(ZCRC, crc32(&data[..1000]))]
    );
    assert_eq!(sender.poll(t0), TransferStatus::Running);

    // The transfer goes on from the receiver's decision.
    sender.feed(&hex(Header::pos(ZRPOS, 1000)), t0);
    let events = decode(&sender.take_output());
    assert_eq!(events[0], Event::Header(Header::pos(ZDATA, 1000)));
    assert_eq!(events.last(), Some(&Event::Header(Header::pos(ZEOF, 3000))));
    sender.feed(&hex(Header::zrinit(CANFDX | CANOVIO | CANFC32, 0)), t0);
    assert_eq!(headers(&sender.take_output()), [Header::pos(ZFIN, 0)]);
    sender.feed(&hex(Header::pos(ZFIN, 0)), t0);
    assert_eq!(sender.take_output(), b"OO");
    assert!(matches!(sender.poll(t0), TransferStatus::Done(_)));
}

#[test]
fn sender_gives_up_on_endless_zrpos_at_one_position() {
    let src = TempDir::new("src");
    let t0 = Instant::now();
    let mut sender = one_file_sender(&src, t0);
    sender.take_output();
    sender.feed(&hex(Header::zrinit(CANFDX | CANOVIO | CANFC32, 0)), t0);
    sender.take_output();
    sender.feed(&hex(Header::pos(ZRPOS, 0)), t0);
    for _ in 0..20 {
        sender.take_output();
        sender.feed(&hex(Header::pos(ZRPOS, 1024)), t0);
    }
    failed_with(sender.poll(t0), "too many errors");
}

#[test]
fn sender_refuses_bad_input() {
    let src = TempDir::new("src");
    let now = Instant::now();
    assert!(Sender::new(Vec::new(), now).is_err());
    assert!(Sender::new(vec![src.path().join("missing")], now).is_err());
    assert!(Sender::new(vec![src.path().to_path_buf()], now).is_err());
}

// --- Findings from review ---------------------------------------------------

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("read dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// A receiver that is half way into `x.bin`, announced as `size` bytes.
fn receiver_with_partial(dest: &TempDir, t0: Instant, size: u64) -> Receiver {
    let mut receiver = Receiver::new(dest.path().to_path_buf(), t0).expect("receiver");
    receiver.take_output();
    receiver.feed(&zfile_frame("x.bin", size), t0);
    receiver.feed(&zdata_frame(0, &[(&[7u8; 5], ZCRCE)]), t0);
    receiver.take_output();
    assert_eq!(entries(dest.path()), ["x.bin"]);
    assert_eq!(receiver.progress().bytes, 5);
    receiver
}

#[test]
fn a_slow_stream_of_zcrcg_subpackets_longer_than_the_timeout_completes() {
    let dest = TempDir::new("dest");
    let t0 = Instant::now();
    let mut receiver = Receiver::new(dest.path().to_path_buf(), t0).expect("receiver");
    receiver.take_output();
    let data = pattern(600, 11);
    receiver.feed(&zfile_frame("slow.bin", 600), t0);
    receiver.take_output();

    let mut enc = Encoder::new(false);
    let mut head = Vec::new();
    enc.bin_header(&mut head, Header::pos(ZDATA, 0), true);
    receiver.feed(&head, t0);
    let mut now = t0;
    let chunks: Vec<&[u8]> = data.chunks(100).collect();
    for (i, chunk) in chunks.iter().enumerate() {
        // Each gap is short, the whole stream takes 2.4 timeouts.
        now += TIMEOUT / 5 * 2;
        let end = if i + 1 == chunks.len() { ZCRCE } else { ZCRCG };
        let mut sub = Vec::new();
        enc.subpacket(&mut sub, chunk, end, true);
        receiver.feed(&sub, now);
        assert_eq!(receiver.poll(now), TransferStatus::Running, "chunk {i}");
        assert!(receiver.take_output().is_empty(), "chunk {i}");
    }
    assert!(now - t0 > TIMEOUT * 2);
    receiver.feed(&bin(Header::pos(ZEOF, 600), true), now);
    assert_eq!(receiver.poll(now), TransferStatus::Running);
    assert_eq!(receiver.progress().files_done, 1);
    same_content(dest.path(), "slow.bin", &data);
}

#[test]
fn an_unrepresentable_modification_time_is_skipped() {
    let dest = TempDir::new("dest");
    let t0 = Instant::now();
    let mut receiver = Receiver::new(dest.path().to_path_buf(), t0).expect("receiver");
    receiver.take_output();
    // u64::MAX seconds, in octal.
    receiver.feed(
        &zfile_info_frame("m.bin\x003 1777777777777777777777 100644 0 1 3\0"),
        t0,
    );
    receiver.feed(&zdata_frame(0, &[(b"abc", ZCRCE)]), t0);
    receiver.feed(&bin(Header::pos(ZEOF, 3), true), t0);
    assert_eq!(receiver.poll(t0), TransferStatus::Running);
    assert_eq!(receiver.progress().files_done, 1);
    same_content(dest.path(), "m.bin", b"abc");
}

#[test]
fn a_failed_receive_deletes_the_partial_file() {
    let t0 = Instant::now();

    let dest = TempDir::new("cancel");
    let mut receiver = receiver_with_partial(&dest, t0, 10);
    receiver.cancel();
    failed_with(receiver.poll(t0), "canceled");
    assert!(entries(dest.path()).is_empty());

    let dest = TempDir::new("peer");
    let mut receiver = receiver_with_partial(&dest, t0, 10);
    receiver.feed(&[CAN; 5], t0);
    failed_with(receiver.poll(t0), "canceled by the sender");
    assert!(entries(dest.path()).is_empty());

    let dest = TempDir::new("timeout");
    let mut receiver = receiver_with_partial(&dest, t0, 10);
    let mut now = t0;
    for _ in 0..=MAX_RETRIES {
        now += TIMEOUT;
        receiver.poll(now);
    }
    failed_with(receiver.poll(now), "timed out");
    assert!(entries(dest.path()).is_empty());

    let dest = TempDir::new("short");
    let mut receiver = receiver_with_partial(&dest, t0, 10);
    receiver.feed(&bin(Header::pos(ZEOF, 5), true), t0);
    failed_with(receiver.poll(t0), "received 5 of 10 bytes");
    assert!(entries(dest.path()).is_empty());

    let dest = TempDir::new("fin");
    let mut receiver = receiver_with_partial(&dest, t0, 10);
    receiver.feed(&hex(Header::pos(ZFIN, 0)), t0);
    failed_with(receiver.poll(t0), "stopped inside");
    assert!(entries(dest.path()).is_empty());
}

#[test]
fn a_finished_file_survives_a_later_failure() {
    let dest = TempDir::new("dest");
    let t0 = Instant::now();
    let mut receiver = Receiver::new(dest.path().to_path_buf(), t0).expect("receiver");
    receiver.take_output();
    receiver.feed(&zfile_frame("a.bin", 3), t0);
    receiver.feed(&zdata_frame(0, &[(b"abc", ZCRCE)]), t0);
    receiver.feed(&bin(Header::pos(ZEOF, 3), true), t0);
    receiver.feed(&zfile_frame("b.bin", 3), t0);
    receiver.cancel();
    assert_eq!(entries(dest.path()), ["a.bin"]);
}

#[test]
fn data_past_the_announced_size_fails_instead_of_being_written() {
    let dest = TempDir::new("dest");
    let t0 = Instant::now();
    let mut receiver = receiver_with_partial(&dest, t0, 10);
    receiver.feed(&zdata_frame(5, &[(&[8u8; 6], ZCRCE)]), t0);
    failed_with(receiver.poll(t0), "more data than announced");
    assert_eq!(receiver.progress().bytes, 5);
    assert_eq!(receiver.take_output(), abort_sequence());
    assert!(entries(dest.path()).is_empty());
}

#[test]
fn a_file_over_4_gib_is_refused_on_receive() {
    let dest = TempDir::new("dest");
    let t0 = Instant::now();
    let mut receiver = Receiver::new(dest.path().to_path_buf(), t0).expect("receiver");
    receiver.take_output();
    receiver.feed(&zfile_frame("huge.bin", u64::from(u32::MAX) + 1), t0);
    failed_with(receiver.poll(t0), "4 GiB");
    assert!(entries(dest.path()).is_empty());
}

#[test]
fn the_receive_directory_must_exist() {
    let dest = TempDir::new("dest");
    let missing = dest.path().join("missing");
    assert!(Receiver::new(missing.clone(), Instant::now()).is_err());
    assert!(!missing.exists());
}

#[test]
fn a_sender_that_hears_nothing_while_streaming_asks_and_then_fails() {
    let src = TempDir::new("src");
    let big = pattern(300_000, 5);
    let files = write_files(src.path(), &[("f.bin", &big)]);
    let t0 = Instant::now();
    let mut sender = Sender::new(files, t0).expect("sender");
    sender.take_output();
    sender.feed(&hex(Header::zrinit(CANFDX | CANOVIO | CANFC32, 0)), t0);
    sender.take_output();
    sender.feed(&hex(Header::pos(ZRPOS, 0)), t0);
    assert!(sender.take_output().len() >= 8 * 1024, "streams");

    // Just short of the bound nothing happens; at it the sender asks.
    assert_eq!(
        sender.poll(t0 + STREAM_SILENCE - Duration::from_millis(1)),
        TransferStatus::Running
    );
    let mut now = t0 + STREAM_SILENCE;
    assert_eq!(sender.poll(now), TransferStatus::Running);
    let mut wire = bin(Header::pos(ZDATA, 0), true);
    wire.extend_from_slice(&sender.take_output());
    assert_eq!(
        decode(&wire).last(),
        Some(&Event::Data {
            data: Vec::new(),
            end: ZCRCW
        })
    );

    // The receiver stays silent: every wait repeats, then the transfer fails.
    let mut status = TransferStatus::Running;
    for _ in 0..(2 * (MAX_RETRIES + 1)) {
        if status != TransferStatus::Running {
            break;
        }
        now += STREAM_SILENCE;
        status = sender.poll(now);
        sender.take_output();
    }
    failed_with(status, "timed out");
    assert!(now - t0 < STREAM_SILENCE * 2 * (MAX_RETRIES + 1));
}

#[test]
fn an_answer_to_the_streaming_query_lets_the_stream_go_on() {
    let src = TempDir::new("src");
    let big = pattern(300_000, 5);
    let files = write_files(src.path(), &[("f.bin", &big)]);
    let t0 = Instant::now();
    let mut sender = Sender::new(files, t0).expect("sender");
    sender.take_output();
    sender.feed(&hex(Header::zrinit(CANFDX | CANOVIO | CANFC32, 0)), t0);
    sender.take_output();
    sender.feed(&hex(Header::pos(ZRPOS, 0)), t0);
    sender.take_output();
    let pos = sender.progress().bytes;
    let now = t0 + STREAM_SILENCE;
    sender.poll(now);
    sender.take_output();
    sender.feed(&hex(Header::pos(ZACK, pos as u32)), now);
    let more = sender.take_output();
    assert_eq!(headers(&more)[0], Header::pos(ZDATA, pos as u32));
    // A full bound of silence is needed again before the next question.
    assert_eq!(
        sender.poll(now + STREAM_SILENCE - Duration::from_millis(1)),
        TransferStatus::Running
    );
    assert!(sender.take_output().len() >= 8 * 1024);
}

#[test]
fn the_transfer_keeps_only_the_bytes_up_to_its_end() {
    let dest = TempDir::new("dest");
    let t0 = Instant::now();
    let zfin = hex(Header::pos(ZFIN, 0));

    // Receiver: the sender's OO ends it; what follows is the terminal's.
    let mut receiver = Receiver::new(dest.path().to_path_buf(), t0).expect("receiver");
    let mut wire = zfin.clone();
    wire.extend_from_slice(b"OOlogin: ");
    assert_eq!(receiver.feed(&wire, t0), zfin.len() + 2);
    assert!(matches!(receiver.poll(t0), TransferStatus::Done(_)));

    // The OO may come in a later piece.
    let mut receiver = Receiver::new(dest.path().to_path_buf(), t0).expect("receiver");
    assert_eq!(receiver.feed(&zfin, t0), zfin.len());
    assert_eq!(receiver.feed(b"OOprompt", t0), 2);
    assert!(matches!(receiver.poll(t0), TransferStatus::Done(_)));

    // A cancel from the peer ends it at the fifth CAN.
    let mut receiver = Receiver::new(dest.path().to_path_buf(), t0).expect("receiver");
    assert_eq!(receiver.feed(b"junk\x18\x18\x18\x18\x18$ ", t0), 9);
    failed_with(receiver.poll(t0), "canceled by the sender");

    // Sender: the receiver's ZFIN ends it.
    let src = TempDir::new("src");
    let mut sender = one_file_sender(&src, t0);
    sender.take_output();
    sender.feed(&hex(Header::zrinit(CANFDX | CANOVIO | CANFC32, 0)), t0);
    sender.feed(&hex(Header::pos(ZSKIP, 0)), t0);
    sender.take_output();
    let mut wire = zfin.clone();
    wire.extend_from_slice(b"$ ");
    assert_eq!(sender.feed(&wire, t0), zfin.len());
    assert!(matches!(sender.poll(t0), TransferStatus::Done(_)));

    // Nothing is taken once it is over.
    assert_eq!(sender.feed(b"$ ", t0), 0);
}

/// A garbled header makes the receiver ZNAK, the sender answers a ZNAK with
/// its last frame (a ZEOF), and the receiver, which has no file, answers that
/// with its last frame. That must be the ZRINIT, not the ZNAK again: a ZNAK
/// is answered by the sender with the same ZEOF, for ever.
#[test]
fn a_znak_is_not_what_the_receiver_repeats() {
    let dest = TempDir::new("dest");
    let t0 = Instant::now();
    let mut receiver = Receiver::new(dest.path().to_path_buf(), t0).expect("receiver");
    receiver.take_output();
    let mut garbled = hex(Header::pos(ZEOF, 5));
    garbled[6] ^= 0x01;
    receiver.feed(&garbled, t0);
    assert_eq!(headers(&receiver.take_output()), [Header::pos(ZNAK, 0)]);
    receiver.feed(&bin(Header::pos(ZEOF, 5), true), t0);
    assert_eq!(
        headers(&receiver.take_output()),
        [Header::zrinit(CANFDX | CANOVIO | CANFC32, 0)]
    );
}
