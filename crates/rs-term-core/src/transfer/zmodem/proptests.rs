//! Properties of the ZMODEM wire format: what the encoder writes the decoder
//! reads back whatever the escape options, the CRC width and the way the
//! bytes are cut, and the decoder takes any bytes without panicking.

use proptest::prelude::*;

use super::frame::*;
use crate::proptest_config::{config, split};

fn decode(chunks: &[&[u8]]) -> Vec<Event> {
    let mut events = Vec::new();
    let mut decoder = Decoder::new();
    for chunk in chunks {
        let mut at = 0;
        while at < chunk.len() {
            at += decoder.push(&chunk[at..], &mut events);
        }
    }
    events
}

fn header() -> impl Strategy<Value = Header> {
    (
        prop_oneof![3 => 0u8..=ZCOMMAND, 1 => any::<u8>()],
        any::<[u8; 4]>(),
    )
        .prop_map(|(kind, data)| Header { kind, data })
}

/// A header kind that is not followed by data subpackets.
fn plain_header() -> impl Strategy<Value = Header> {
    header().prop_filter("carries data", |h| {
        !matches!(h.kind, ZFILE | ZSINIT | ZDATA | ZCOMMAND)
    })
}

/// Data with the bytes the escaping is about, or anything.
fn payload() -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(
        prop_oneof![
            3 => any::<u8>(),
            2 => prop::sample::select(vec![
                ZDLE, 0x10, 0x11, 0x13, 0x90, 0x91, 0x93, 0x0D, 0x8D, b'@', 0x7F, 0xFF, 0x00,
                0x1F, 0x20,
            ]),
        ],
        0..300,
    )
}

fn cuts() -> impl Strategy<Value = Vec<usize>> {
    prop::collection::vec(any::<usize>(), 0..8)
}

/// How a header is written.
#[derive(Debug, Clone, Copy)]
enum Form {
    Hex,
    Bin16,
    Bin32,
}

fn form() -> impl Strategy<Value = Form> {
    prop::sample::select(vec![Form::Hex, Form::Bin16, Form::Bin32])
}

fn write_header(encoder: &mut Encoder, out: &mut Vec<u8>, header: Header, form: Form) {
    match form {
        Form::Hex => encoder.hex_header(out, header),
        Form::Bin16 => encoder.bin_header(out, header, false),
        Form::Bin32 => encoder.bin_header(out, header, true),
    }
}

/// A frame: a header that carries data and its subpackets, the last of which
/// ends the frame.
#[derive(Debug, Clone)]
struct Frame {
    header: Header,
    form: Form,
    packets: Vec<(Vec<u8>, u8)>,
    wide: bool,
}

fn frame() -> impl Strategy<Value = Frame> {
    (
        prop::sample::select(vec![ZFILE, ZSINIT, ZDATA, ZCOMMAND]),
        any::<[u8; 4]>(),
        prop::sample::select(vec![Form::Bin16, Form::Bin32]),
        prop::collection::vec((payload(), prop::sample::select(vec![ZCRCG, ZCRCQ])), 0..3),
        (payload(), prop::sample::select(vec![ZCRCE, ZCRCW])),
    )
        .prop_map(|(kind, data, form, mut packets, last)| {
            packets.push(last);
            Frame {
                header: Header { kind, data },
                // Subpackets use the CRC width of the binary header; a hex
                // header is always followed by 16-bit subpackets.
                wide: matches!(form, Form::Bin32),
                form,
                packets,
            }
        })
}

fn write_frame(encoder: &mut Encoder, out: &mut Vec<u8>, frame: &Frame) {
    write_header(encoder, out, frame.header, frame.form);
    for (data, end) in &frame.packets {
        encoder.subpacket(out, data, *end, frame.wide);
    }
}

fn expected_events(frame: &Frame) -> Vec<Event> {
    let mut events = vec![Event::Header(frame.header)];
    events.extend(frame.packets.iter().map(|(data, end)| Event::Data {
        data: data.clone(),
        end: *end,
    }));
    events
}

/// Noise that cannot start a frame or a cancel: no `*`, no CAN.
fn noise() -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(
        any::<u8>().prop_filter("frame byte", |b| *b != ZPAD && *b != CAN),
        0..20,
    )
}

/// Bytes biased to the ones the decoder acts on.
fn wire_noise() -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(
        prop_oneof![
            3 => any::<u8>(),
            4 => prop::sample::select(vec![
                ZPAD, ZDLE, ZBIN, ZHEX, ZBIN32, ZCRCE, ZCRCG, ZCRCQ, ZCRCW, b'l', b'm', 0x0D,
                0x8A, 0x11, 0x13, b'0', b'a', b'F',
            ]),
        ],
        0..400,
    )
}

proptest! {
    #![proptest_config(config())]

    /// Every header, in every form and escape mode, arrives as it was sent,
    /// after noise and however the bytes are cut.
    #[test]
    fn headers_round_trip(
        header in plain_header(),
        form in form(),
        escctl in any::<bool>(),
        before in noise(),
        cuts in cuts(),
    ) {
        let mut wire = before;
        write_header(&mut Encoder::new(escctl), &mut wire, header, form);
        prop_assert_eq!(decode(&[&wire]), vec![Event::Header(header)]);
        prop_assert_eq!(decode(&split(&wire, &cuts)), vec![Event::Header(header)]);
    }

    /// Frames follow one another: header, subpackets, the next header, and
    /// every subpacket keeps its data and its end whatever bytes it holds.
    #[test]
    fn frames_with_data_round_trip(
        frames in prop::collection::vec(frame(), 1..4),
        escctl in any::<bool>(),
        cuts in cuts(),
    ) {
        let mut encoder = Encoder::new(escctl);
        let mut wire = Vec::new();
        let mut expected = Vec::new();
        for frame in &frames {
            write_frame(&mut encoder, &mut wire, frame);
            expected.extend(expected_events(frame));
        }
        prop_assert_eq!(decode(&[&wire]), expected.clone());
        prop_assert_eq!(decode(&split(&wire, &cuts)), expected);
    }

    /// Escaping leaves nothing the line could swallow: no raw XON, XOFF, DLE
    /// or their high-bit forms, a ZDLE only as an escape (always with a
    /// byte after it), no CR after `@`, and with ESCCTL no control
    /// character at all.
    #[test]
    fn escaped_bytes_are_safe_on_the_line(
        data in payload(),
        escctl in any::<bool>(),
        wide in any::<bool>(),
    ) {
        let mut wire = Vec::new();
        Encoder::new(escctl).subpacket(&mut wire, &data, ZCRCW, wide);
        let mut at = 0;
        let mut previous = 0u8;
        // The trailing XON of ZCRCW is the one raw XON.
        let end = wire.len() - 1;
        prop_assert_eq!(wire[end], 0x11);
        while at < end {
            let byte = wire[at];
            if byte == ZDLE {
                prop_assert!(at + 1 < end, "a ZDLE at the end");
                previous = wire[at + 1];
                at += 2;
                continue;
            }
            prop_assert!(![0x10, 0x11, 0x13, 0x90, 0x91, 0x93].contains(&byte), "raw {byte:#x}");
            prop_assert!(!(escctl && byte & 0x60 == 0), "raw control {byte:#x} under ESCCTL");
            prop_assert!(!(matches!(byte, 0x0D | 0x8D) && previous & 0x7F == b'@'), "CR after @");
            previous = byte;
            at += 1;
        }
    }

    /// A CRC changes with every single-bit error in the data.
    #[test]
    fn crcs_detect_a_flipped_bit(
        data in prop::collection::vec(any::<u8>(), 1..200),
        at in any::<prop::sample::Index>(),
        bit in 0u8..8,
    ) {
        let mut damaged = data.clone();
        damaged[at.index(data.len())] ^= 1 << bit;
        prop_assert_ne!(crc16(&data), crc16(&damaged));
        let crc32_of = |bytes: &[u8]| !bytes.iter().fold(!0u32, |crc, &b| crc32_update(crc, b));
        prop_assert_ne!(crc32_of(&data), crc32_of(&damaged));
    }

    /// The decoder takes any bytes, and where they are cut changes nothing.
    #[test]
    fn the_decoder_is_total_and_ignores_the_chunking(
        wire in wire_noise(),
        cuts in cuts(),
    ) {
        let whole = decode(&[&wire]);
        prop_assert_eq!(decode(&split(&wire, &cuts)), whole);
    }

    /// A frame damaged by one flipped byte is never delivered as another
    /// frame: the decoder reports it bad or delivers the original.
    #[test]
    fn a_damaged_frame_is_never_taken_for_another(
        frame in frame(),
        escctl in any::<bool>(),
        at in any::<prop::sample::Index>(),
        mask in 1u8..=255,
    ) {
        let mut wire = Vec::new();
        write_frame(&mut Encoder::new(escctl), &mut wire, &frame);
        let at = at.index(wire.len());
        wire[at] ^= mask;
        let original = expected_events(&frame);
        let delivered: Vec<Event> = decode(&[&wire])
            .into_iter()
            .filter(|event| matches!(event, Event::Header(_) | Event::Data { .. }))
            .collect();
        // Whatever arrives is a prefix of the original events: the header and
        // the subpackets before the damage, never altered data.
        prop_assert!(
            original.starts_with(&delivered),
            "damaged byte {at} (xor {mask:#x}): delivered {delivered:?}, sent {original:?}"
        );
    }
}
