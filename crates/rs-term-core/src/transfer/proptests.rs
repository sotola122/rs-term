//! Properties of the file transfer protocols. A sender and a receiver are
//! wired together in memory with a fake clock; the wire cuts the stream into
//! arbitrary reads and, in the fault runs, drops, corrupts and duplicates
//! bytes. Whatever happens, a transfer ends, and a receiver that reports
//! `Done` has written exactly the files that were sent.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use proptest::prelude::*;

use super::block::{SOH, STX, SUB};
use super::{start, Protocol, Transfer, TransferJob, TransferStatus};
use crate::proptest_config::{config, TempDir};

const PROTOCOLS: [Protocol; 4] = [
    Protocol::Xmodem,
    Protocol::Xmodem1k,
    Protocol::Ymodem,
    Protocol::Zmodem,
];

/// Most bytes `drive` lets the wire carry before it calls the transfer stuck.
const ROUNDS: usize = 300_000;

/// One file's content, generated from a seed so a big file shrinks to a few
/// numbers. Style 0 is noise, 1 is dense with the bytes protocols treat
/// specially (CAN, SUB, EOT, XON, `C`, ZDLE, `@`, CR), 2 is all SUB padding.
#[derive(Debug, Clone)]
struct Content {
    len: usize,
    seed: u64,
    style: u8,
}

impl Content {
    fn bytes(&self) -> Vec<u8> {
        const AWKWARD: [u8; 17] = [
            0x18, 0x1A, 0x04, 0x11, 0x13, 0x91, 0x93, b'C', 0x15, 0x06, b'@', 0x0D, 0x8D, 0x10,
            0x7F, 0xFF, 0x00,
        ];
        let mut state = self.seed;
        let mut next = move || {
            // splitmix64
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        };
        (0..self.len)
            .map(|_| match self.style {
                0 => next() as u8,
                1 if next() % 3 == 0 => next() as u8,
                1 => AWKWARD[(next() % AWKWARD.len() as u64) as usize],
                _ => SUB,
            })
            .collect()
    }
}

/// File sizes: mostly small, often right at a block boundary, now and then big.
fn size(block: usize) -> impl Strategy<Value = usize> {
    prop_oneof![
        4 => 0usize..300,
        3 => 300usize..3000,
        4 => (0usize..8, -1isize..=1).prop_map(move |(k, d)| (k * block).saturating_add_signed(d)),
        1 => 0usize..=100 * 1024,
    ]
}

fn content(block: usize) -> impl Strategy<Value = Content> {
    (size(block), any::<u64>(), 0u8..3).prop_map(|(len, seed, style)| Content { len, seed, style })
}

/// What happens to the bytes at one place of a stream.
#[derive(Debug, Clone, Copy)]
enum Fault {
    /// This byte and the next `n - 1` never arrive.
    Drop(usize),
    /// This byte arrives xor `mask`.
    Flip(u8),
    /// The next `n` bytes arrive twice, one run after the other.
    Repeat(usize),
}

fn fault() -> impl Strategy<Value = Fault> {
    prop_oneof![
        (1usize..40).prop_map(Fault::Drop),
        (1u8..=255).prop_map(Fault::Flip),
        prop::sample::select(vec![1usize, 2, 7, 128, 133, 1024, 1029]).prop_map(Fault::Repeat),
    ]
}

/// Damage to a whole XMODEM / YMODEM block as the sender wrote it.
#[derive(Debug, Clone, Copy)]
enum BlockFault {
    /// One byte after the three header bytes arrives xor `mask`.
    Flip(usize, u8),
    Lose,
    Twice,
    /// The block ends this many bytes early.
    Cut(usize),
}

fn block_fault() -> impl Strategy<Value = BlockFault> {
    prop_oneof![
        (0usize..1100, 1u8..=255).prop_map(|(at, mask)| BlockFault::Flip(at, mask)),
        Just(BlockFault::Lose),
        Just(BlockFault::Twice),
        (1usize..1100).prop_map(BlockFault::Cut),
    ]
}

/// The damage a run plans. Places are numbers taken modulo the length of
/// the stream (in bytes, or in blocks) they apply to.
#[derive(Debug, Clone, Default)]
struct Faults {
    /// Bytes dropped, flipped or repeated on the way to the receiver.
    bytes_to_receiver: Vec<(usize, Fault)>,
    /// The same on the way back (the answers of the receiver).
    bytes_to_sender: Vec<(usize, Fault)>,
    /// Whole blocks damaged on the way to an XMODEM / YMODEM receiver.
    blocks: Vec<(usize, BlockFault)>,
}

fn faults() -> impl Strategy<Value = Faults> {
    let bytes = || prop::collection::vec((0usize..400_000, fault()), 0..=3);
    (
        bytes(),
        bytes(),
        prop::collection::vec((0usize..400_000, block_fault()), 0..=3),
    )
        .prop_map(|(bytes_to_receiver, bytes_to_sender, blocks)| Faults {
            bytes_to_receiver,
            bytes_to_sender,
            blocks,
        })
}

/// One direction of the wire: reads the bytes written, applies its faults
/// by stream position and keeps the result for delivery.
struct Lane {
    faults: Vec<(usize, Fault)>,
    blocks: Vec<(usize, BlockFault)>,
    /// Blocks written so far.
    blocks_seen: usize,
    position: usize,
    drop_left: usize,
    repeat_left: usize,
    repeated: Vec<u8>,
    queue: Vec<u8>,
}

impl Lane {
    fn new(mut faults: Vec<(usize, Fault)>, blocks: Vec<(usize, BlockFault)>) -> Self {
        faults.sort_by_key(|(at, _)| *at);
        faults.dedup_by_key(|(at, _)| *at);
        Self {
            faults,
            blocks,
            blocks_seen: 0,
            position: 0,
            drop_left: 0,
            repeat_left: 0,
            repeated: Vec::new(),
            queue: Vec::new(),
        }
    }

    /// One write of the sender: a block meets the block faults, anything
    /// else (and every block when there are none) the byte faults.
    fn write(&mut self, bytes: &[u8]) {
        let is_block = bytes.len() >= 132 && matches!(bytes[0], SOH | STX);
        if is_block && !self.blocks.is_empty() {
            let number = self.blocks_seen;
            self.blocks_seen += 1;
            if let Some((_, fault)) = self.blocks.iter().find(|(at, _)| *at == number) {
                match *fault {
                    BlockFault::Flip(at, mask) => {
                        let mut damaged = bytes.to_vec();
                        damaged[3 + at % (bytes.len() - 3)] ^= mask;
                        self.queue.extend_from_slice(&damaged);
                    }
                    BlockFault::Lose => {}
                    BlockFault::Twice => {
                        self.queue.extend_from_slice(bytes);
                        self.queue.extend_from_slice(bytes);
                    }
                    BlockFault::Cut(n) => {
                        let keep = bytes.len() - 1 - n % (bytes.len() - 1);
                        self.queue.extend_from_slice(&bytes[..keep]);
                    }
                }
                return;
            }
        }
        self.carry(bytes);
    }

    fn carry(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            let here = self.position;
            self.position += 1;
            let mut byte = byte;
            if let Ok(found) = self.faults.binary_search_by_key(&here, |(at, _)| *at) {
                match self.faults[found].1 {
                    Fault::Drop(n) => self.drop_left = n,
                    Fault::Flip(mask) => byte ^= mask,
                    Fault::Repeat(n) => {
                        self.repeat_left = n;
                        self.repeated.clear();
                    }
                }
            }
            if self.drop_left > 0 {
                self.drop_left -= 1;
                continue;
            }
            self.queue.push(byte);
            if self.repeat_left > 0 {
                self.repeated.push(byte);
                self.repeat_left -= 1;
                if self.repeat_left == 0 {
                    self.queue.append(&mut self.repeated);
                }
            }
        }
    }
}

/// A sender and a receiver with a wire between them and a clock that only
/// moves when asked.
struct Link {
    sender: Box<dyn Transfer>,
    receiver: Box<dyn Transfer>,
    now: Instant,
    to_receiver: Lane,
    to_sender: Lane,
    /// What the receiver took from the wire, and what each side handed back
    /// once it was done (the rest of the line, for the terminal).
    taken: Vec<u8>,
    /// What the sender wrote, one entry per write, as it left the sender.
    writes: Vec<Vec<u8>>,
    left_by_receiver: Vec<u8>,
    left_by_sender: Vec<u8>,
    sizes: Vec<usize>,
    size_at: usize,
}

/// Delivers `queue` to `side` in reads of the planned sizes, and checks the
/// contract of `feed`: bytes it hands back mean the transfer has ended.
fn deliver(
    side: &mut dyn Transfer,
    queue: &mut Vec<u8>,
    now: Instant,
    sizes: &[usize],
    size_at: &mut usize,
    taken: &mut Vec<u8>,
    left: &mut Vec<u8>,
) -> Result<(), TestCaseError> {
    while !queue.is_empty() {
        let size = sizes[*size_at % sizes.len()];
        *size_at += 1;
        let chunk: Vec<u8> = queue.drain(..size.min(queue.len())).collect();
        let used = side.feed(&chunk, now);
        prop_assert!(
            used <= chunk.len(),
            "feed took {used} of {} bytes",
            chunk.len()
        );
        taken.extend_from_slice(&chunk[..used]);
        if used < chunk.len() {
            prop_assert!(
                side.poll(now) != TransferStatus::Running,
                "bytes were handed back while the transfer still runs"
            );
            left.extend_from_slice(&chunk[used..]);
        }
    }
    Ok(())
}

impl Link {
    fn new(
        sender: Box<dyn Transfer>,
        receiver: Box<dyn Transfer>,
        now: Instant,
        faults: &Faults,
        data_len: usize,
        sizes: Vec<usize>,
    ) -> Self {
        let stream_len = data_len * 9 / 8 + 600;
        let place = |list: &[(usize, Fault)], from: usize| -> Vec<(usize, Fault)> {
            list.iter()
                .map(|(at, fault)| (from + at % stream_len, *fault))
                .collect()
        };
        // Blocks are numbered as written, headers and the closing one included.
        let count = data_len / 128 + 6;
        let blocks: Vec<(usize, BlockFault)> = faults
            .blocks
            .iter()
            .map(|(at, fault)| (at % count, *fault))
            .collect();
        Self {
            sender,
            receiver,
            now,
            to_receiver: Lane::new(place(&faults.bytes_to_receiver, 0), blocks),
            // The first bytes the receiver writes start the transfer. Damage
            // comes after them: a damaged start only repeats it, but an
            // XMODEM sender that is never answered with `C` falls back to
            // the 8-bit checksum, a weaker check than this test can excuse.
            to_sender: Lane::new(place(&faults.bytes_to_sender, 8), Vec::new()),
            taken: Vec::new(),
            writes: Vec::new(),
            left_by_receiver: Vec::new(),
            left_by_sender: Vec::new(),
            sizes,
            size_at: 0,
        }
    }

    fn round(&mut self) -> Result<bool, TestCaseError> {
        let mut moved = false;
        let out = self.sender.take_output();
        moved |= !out.is_empty();
        if !out.is_empty() {
            self.writes.push(out.clone());
        }
        self.to_receiver.write(&out);
        deliver(
            &mut *self.receiver,
            &mut self.to_receiver.queue,
            self.now,
            &self.sizes,
            &mut self.size_at,
            &mut self.taken,
            &mut self.left_by_receiver,
        )?;
        let out = self.receiver.take_output();
        moved |= !out.is_empty();
        self.to_sender.write(&out);
        let mut unused = Vec::new();
        deliver(
            &mut *self.sender,
            &mut self.to_sender.queue,
            self.now,
            &self.sizes,
            &mut self.size_at,
            &mut unused,
            &mut self.left_by_sender,
        )?;
        self.sender.poll(self.now);
        self.receiver.poll(self.now);
        Ok(moved)
    }

    /// Runs until both sides have ended; a quiet wire moves the clock on by a
    /// second. A transfer that goes on past `ROUNDS` is a bug.
    fn drive(&mut self) -> Result<(TransferStatus, TransferStatus), TestCaseError> {
        for _ in 0..ROUNDS {
            if !self.round()? {
                self.now += Duration::from_secs(1);
            }
            let sender = self.sender.poll(self.now);
            let receiver = self.receiver.poll(self.now);
            if sender != TransferStatus::Running && receiver != TransferStatus::Running {
                return Ok((sender, receiver));
            }
        }
        Err(TestCaseError::fail(format!(
            "the transfer never ended: sender {:?}, receiver {:?}",
            self.sender.poll(self.now),
            self.receiver.poll(self.now)
        )))
    }
}

/// A transfer set up in a scratch directory.
struct Setup {
    /// Keeps the scratch directory until the setup is dropped.
    _scratch: TempDir,
    protocol: Protocol,
    /// What the receiver should have written, by file name.
    expected: BTreeMap<String, Vec<u8>>,
    send: TransferJob,
    receive: TransferJob,
    target: PathBuf,
}

impl Setup {
    fn new(protocol: Protocol, contents: &[Content]) -> Self {
        let dir = TempDir::new();
        let source = dir.path().join("src");
        fs::create_dir(&source).unwrap();
        let single = matches!(protocol, Protocol::Xmodem | Protocol::Xmodem1k);
        let mut files = Vec::new();
        let mut expected = BTreeMap::new();
        for (index, content) in contents.iter().enumerate() {
            let data = content.bytes();
            let name = format!("f{index}.bin");
            let path = source.join(&name);
            fs::write(&path, &data).unwrap();
            files.push(path);
            // XMODEM cannot tell SUB padding from data: the last block loses
            // its trailing SUBs, the blocks before it keep theirs.
            let kept = if single {
                let block = if protocol == Protocol::Xmodem1k {
                    1024
                } else {
                    128
                };
                let end = data
                    .iter()
                    .rposition(|byte| *byte != SUB)
                    .map_or(0, |at| at + 1);
                let before_last = data.len().saturating_sub(1) / block * block;
                data[..end.max(before_last)].to_vec()
            } else {
                data
            };
            expected.insert(if single { "dst.bin".to_string() } else { name }, kept);
        }
        let target = if single {
            dir.path().join("dst.bin")
        } else {
            let out = dir.path().join("out");
            fs::create_dir(&out).unwrap();
            out
        };
        Self {
            send: TransferJob::Send { files },
            receive: TransferJob::Receive {
                target: target.clone(),
            },
            _scratch: dir,
            protocol,
            expected,
            target,
        }
    }

    fn link(&self, faults: &Faults, sizes: Vec<usize>) -> Link {
        let now = Instant::now();
        let sender = start(self.protocol, self.send.clone(), now).expect("sender starts");
        let receiver = start(self.protocol, self.receive.clone(), now).expect("receiver starts");
        let data_len = self.expected.values().map(Vec::len).sum();
        Link::new(sender, receiver, now, faults, data_len, sizes)
    }

    /// The files the receiver left behind, by name.
    fn written(&self) -> BTreeMap<String, Vec<u8>> {
        let mut found = BTreeMap::new();
        if self.target.is_file() {
            found.insert("dst.bin".to_string(), fs::read(&self.target).unwrap());
        } else if let Ok(entries) = fs::read_dir(&self.target) {
            for entry in entries {
                let entry = entry.unwrap();
                let name = entry.file_name().to_string_lossy().into_owned();
                found.insert(name, fs::read(entry.path()).unwrap());
            }
        }
        found
    }

    /// `Done` means exactly the files that were sent; anything else must not
    /// leave a wrong or cut-off file behind.
    fn check_written(&self, receiver: &TransferStatus) -> Result<(), TestCaseError> {
        let written = self.written();
        match receiver {
            TransferStatus::Done(_) => prop_assert!(
                written == self.expected,
                "receiver reported Done but wrote {:?}, expected {:?}",
                summary(&written),
                summary(&self.expected)
            ),
            TransferStatus::Failed(why) => {
                prop_assert!(!why.is_empty(), "a failure without a reason");
                for (name, data) in &written {
                    prop_assert!(
                        self.expected.get(name) == Some(data),
                        "failed receiver left {name} ({} bytes) that was not sent whole; wrote {:?}",
                        data.len(),
                        summary(&written)
                    );
                }
            }
            TransferStatus::Running => unreachable!("drive returns ended transfers"),
        }
        Ok(())
    }
}

fn summary(files: &BTreeMap<String, Vec<u8>>) -> Vec<(String, usize)> {
    files
        .iter()
        .map(|(name, data)| (name.clone(), data.len()))
        .collect()
}

fn protocol() -> impl Strategy<Value = Protocol> {
    prop::sample::select(&PROTOCOLS[..])
}

fn sizes() -> impl Strategy<Value = Vec<usize>> {
    prop::collection::vec(
        prop_oneof![
            3 => 1usize..16,
            3 => 1usize..300,
            1 => 1usize..5000,
        ],
        1..4,
    )
}

/// One to three files for a protocol that carries a batch, one otherwise.
fn files(protocol: Protocol) -> BoxedStrategy<Vec<Content>> {
    let block = if protocol == Protocol::Xmodem1k {
        1024
    } else {
        128
    };
    match protocol {
        Protocol::Xmodem | Protocol::Xmodem1k => content(block).prop_map(|c| vec![c]).boxed(),
        _ => prop::collection::vec(
            content(if protocol == Protocol::Zmodem {
                1024
            } else {
                128
            }),
            1..=3,
        )
        .boxed(),
    }
}

fn protocol_and_files() -> impl Strategy<Value = (Protocol, Vec<Content>)> {
    protocol().prop_flat_map(|protocol| (Just(protocol), files(protocol)))
}

proptest! {
    #![proptest_config(config())]

    /// A clean wire, any file sizes, any read sizes: both sides end `Done`
    /// and the files arrive intact.
    #[test]
    fn a_clean_transfer_delivers_every_file(
        (protocol, contents) in protocol_and_files(),
        sizes in sizes(),
    ) {
        let setup = Setup::new(protocol, &contents);
        let mut link = setup.link(&Faults::default(), sizes);
        let (sender, receiver) = link.drive()?;
        prop_assert!(matches!(sender, TransferStatus::Done(_)), "sender: {sender:?}");
        prop_assert!(matches!(receiver, TransferStatus::Done(_)), "receiver: {receiver:?}");
        setup.check_written(&receiver)?;
        // Nothing follows the last frame on a clean line, so nothing is handed back.
        prop_assert!(link.left_by_receiver.is_empty(), "receiver handed back {:?}", link.left_by_receiver);
        prop_assert!(link.left_by_sender.is_empty(), "sender handed back {:?}", link.left_by_sender);
    }

    /// Damaged transfers: the receiver either has every file whole or says it
    /// failed, and no file is left half written. ZMODEM takes dropped,
    /// flipped and repeated bytes (no repeats of whole frames); XMODEM and
    /// YMODEM bytes dropped, flipped and repeated, and whole blocks (headers
    /// included) lost, repeated, cut or damaged inside; every protocol takes
    /// dropped, flipped and repeated bytes in the answers.
    ///
    /// Not absolute: XMODEM and YMODEM carry a CRC-16 (or an 8-bit checksum
    /// after the fallback), so a damaged block whose check comes out right
    /// is taken for good. A repeated or shifted run of bytes does that about
    /// once in 65536 tries, and a long random search (`PROPTEST_CASES` in
    /// the tens of thousands) finds one now and then: a wrong file reported
    /// as done, with the data cut one or two bytes off, is that collision,
    /// not a receiver bug. Everything a receiver can check beyond the CRC
    /// (block numbers, repeats with other data, a damaged block that never
    /// came again, an EOT pair that cannot be an answer) is checked.
    #[test]
    fn a_damaged_transfer_never_reports_a_wrong_file(
        (protocol, contents) in protocol_and_files(),
        sizes in sizes(),
        mut faults in faults(),
    ) {
        if protocol == Protocol::Zmodem {
            faults.blocks.clear();
            // A valid frame sent twice is a second frame, a second file for
            // ZMODEM: not damage a receiver can know.
            faults.bytes_to_receiver.retain(|(_, fault)| !matches!(fault, Fault::Repeat(_)));
        }
        let setup = Setup::new(protocol, &contents);
        let mut link = setup.link(&faults, sizes);
        let (_, receiver) = link.drive()?;
        setup.check_written(&receiver)?;
    }

    /// While an XMODEM / YMODEM receiver starts up, a lost byte or block
    /// must not end in a wrong file reported as done: a byte lost from the
    /// start of a block leaves the receiver without the block's header, a
    /// lost first block makes it ask for the checksum while the sender
    /// stays with CRC. The same faults as above, within the first two blocks
    /// and the first 300 bytes. The CRC-16 / checksum collision limit of the
    /// property above applies here too.
    #[test]
    fn lost_bytes_never_make_xmodem_report_a_wrong_file(
        protocol in prop::sample::select(vec![Protocol::Xmodem, Protocol::Xmodem1k, Protocol::Ymodem]),
        contents in prop::collection::vec(content(128), 1..=2),
        sizes in sizes(),
        mut faults in faults(),
    ) {
        for (at, _) in &mut faults.blocks {
            *at %= 2;
        }
        for (at, _) in &mut faults.bytes_to_receiver {
            *at %= 300;
        }
        let contents = if protocol == Protocol::Ymodem { contents } else { contents[..1].to_vec() };
        let setup = Setup::new(protocol, &contents);
        let mut link = setup.link(&faults, sizes);
        let (_, receiver) = link.drive()?;
        setup.check_written(&receiver)?;
    }

    /// A cancel from either side ends both sides as failed and removes the
    /// file that was in flight; files finished before stay.
    #[test]
    fn a_cancel_ends_both_sides(
        (protocol, contents) in protocol_and_files(),
        sizes in sizes(),
        rounds in 0usize..60,
        sender_cancels in any::<bool>(),
    ) {
        let setup = Setup::new(protocol, &contents);
        let mut link = setup.link(&Faults::default(), sizes);
        let mut over = false;
        for _ in 0..rounds {
            if !link.round()? {
                link.now += Duration::from_secs(1);
            }
            if link.sender.poll(link.now) != TransferStatus::Running
                || link.receiver.poll(link.now) != TransferStatus::Running
            {
                over = true;
                break;
            }
        }
        if over {
            return Ok(());
        }
        if sender_cancels {
            link.sender.cancel();
            prop_assert!(matches!(link.sender.poll(link.now), TransferStatus::Failed(_)));
        } else {
            link.receiver.cancel();
            prop_assert!(matches!(link.receiver.poll(link.now), TransferStatus::Failed(_)));
        }
        let (sender, receiver) = link.drive()?;
        // The side that cancelled has failed. The other has too, unless the
        // last frame went out ahead of the cancel (an EOT already queued).
        let cancelled = if sender_cancels { &sender } else { &receiver };
        prop_assert!(matches!(cancelled, TransferStatus::Failed(_)), "{sender:?} / {receiver:?}");
        setup.check_written(&receiver)?;
    }

    /// What follows a transfer's last frame is not taken: replaying a clean
    /// transfer's stream to a fresh receiver with terminal text after it
    /// ends `Done` with all the text handed back.
    #[test]
    fn text_after_the_last_frame_is_handed_back(
        (protocol, contents) in protocol_and_files(),
        sizes in sizes(),
        text in "[a-z:$# \r\n]{1,24}",
    ) {
        let setup = Setup::new(protocol, &contents);
        let mut link = setup.link(&Faults::default(), sizes.clone());
        let (_, receiver) = link.drive()?;
        prop_assert!(matches!(receiver, TransferStatus::Done(_)));
        let stream = link.taken.clone();
        // Where the stream was read in the first run is not what matters:
        // the receiver of the replay gets it cut by `sizes` with `text` on the end.
        let replay = TempDir::new();
        let target = if setup.target.is_file() || matches!(protocol, Protocol::Xmodem | Protocol::Xmodem1k) {
            replay.path().join("dst.bin")
        } else {
            let out = replay.path().join("out");
            fs::create_dir(&out).unwrap();
            out
        };
        let now = Instant::now();
        let mut receiver = start(protocol, TransferJob::Receive { target: target.clone() }, now)
            .expect("receiver starts");
        receiver.take_output();
        let (mut taken, mut left, mut at) = (Vec::new(), Vec::new(), 0);
        // Write by write, the receiver's answers taken in between: a sender
        // sends its next frame (the second EOT of XMODEM) only after it has
        // got them.
        let last = link.writes.len() - 1;
        for (index, write) in link.writes.iter().enumerate() {
            let mut queue = write.clone();
            if index == last {
                queue.extend_from_slice(text.as_bytes());
            }
            deliver(&mut *receiver, &mut queue, now, &sizes, &mut at, &mut taken, &mut left)?;
            receiver.take_output();
        }
        prop_assert!(matches!(receiver.poll(now), TransferStatus::Done(_)), "replay: {:?}", receiver.poll(now));
        prop_assert!(
            left.ends_with(text.as_bytes()),
            "terminal text was taken by the transfer: handed back {left:?}"
        );
        // A receiver may leave the closing `OO` of ZMODEM to the terminal.
        prop_assert!(left.len() <= text.len() + 2, "{left:?}");
        prop_assert_eq!(taken.len() + left.len(), stream.len() + text.len());
        // After the end nothing is taken any more.
        prop_assert_eq!(receiver.feed(text.as_bytes(), now), 0);
    }
}

/// The YMODEM receiver that has files in and waits for the next header must
/// go on asking when the header was cut short on the wire, or when its ACK
/// of the last EOT was lost (so the sender repeats the EOT only after its
/// 10 s): only the closing header ends the batch.
#[test]
fn a_damaged_ymodem_batch_does_not_end_as_done() {
    let batch = |lens: &[usize]| -> Vec<Content> {
        lens.iter()
            .map(|&len| Content {
                len,
                seed: 0,
                style: 0,
            })
            .collect()
    };
    let cases = [
        (
            "the second file's header cut by a byte",
            batch(&[1250, 17, 141]),
            Faults {
                // Blocks in order: header 0, the two data blocks of the
                // first file, then the second file's header.
                blocks: vec![(3, BlockFault::Cut(1))],
                ..Faults::default()
            },
        ),
        (
            "the ACK of the second file's last EOT lost",
            batch(&[1, 24, 11]),
            Faults {
                bytes_to_sender: vec![(334_723, Fault::Drop(1))],
                ..Faults::default()
            },
        ),
    ];
    for (what, contents, faults) in cases {
        let setup = Setup::new(Protocol::Ymodem, &contents);
        let mut link = setup.link(&faults, vec![1]);
        let (_, receiver) = link
            .drive()
            .unwrap_or_else(|error| panic!("{what}: {error}"));
        setup
            .check_written(&receiver)
            .unwrap_or_else(|error| panic!("{what}: {error}"));
    }
}
