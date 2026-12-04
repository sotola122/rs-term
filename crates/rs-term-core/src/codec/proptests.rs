//! Properties of the codec: decoding does not depend on how the stream is
//! cut, encoded text decodes back, newline conversion is chunking-invariant.

use std::sync::LazyLock;

use proptest::prelude::*;

use super::*;
use crate::proptest_config::{config, split};

const ENCODINGS: [SessionEncoding; 2] = [SessionEncoding::Utf8, SessionEncoding::ShiftJis];
const NEWLINES: [ReceiveNewline; 4] = [
    ReceiveNewline::Cr,
    ReceiveNewline::CrLf,
    ReceiveNewline::Lf,
    ReceiveNewline::Auto,
];

/// Bytes with the values that matter to the decoders and the newline rules.
fn stream() -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(
        prop_oneof![
            4 => any::<u8>(),
            2 => prop::sample::select(vec![b'\r', b'\n', 0x1B, b'[', 0x81, 0x82, 0xA0, 0xE0, 0xEF, 0xFC, 0xFD, 0xFF]),
            2 => 0x20u8..0x7F,
        ],
        0..256,
    )
}

fn cuts() -> impl Strategy<Value = Vec<usize>> {
    prop::collection::vec(any::<usize>(), 0..8)
}

fn decode_chunks(encoding: SessionEncoding, chunks: &[&[u8]]) -> Vec<u8> {
    let mut codec = Codec::new(encoding);
    let mut out = Vec::new();
    for chunk in chunks {
        out.extend(codec.push(chunk));
    }
    out.extend(codec.reset());
    out
}

/// Characters Shift_JIS can encode: ASCII, kana, half- and full-width forms
/// and the CJK ideographs of JIS X 0208.
static SJIS_REPERTOIRE: LazyLock<Vec<char>> = LazyLock::new(|| {
    let ranges = [
        0x00..=0x7F,
        0x3000..=0x30FF,
        0x4E00..=0x9FFF,
        0xFF01..=0xFF9F,
    ];
    ranges
        .into_iter()
        .flatten()
        .filter_map(char::from_u32)
        .filter(|ch| encode(SessionEncoding::ShiftJis, &ch.to_string()).is_ok())
        .collect()
});

/// Encoders fold these to a different code than the decoder gives back
/// (yen sign and overline to ASCII 0x5C / 0x7E, minus sign to the fullwidth
/// one), so they are the only characters that do not round-trip.
fn folded(ch: char) -> bool {
    matches!(ch, '\u{A5}' | '\u{203E}' | '\u{2212}')
}

fn sjis_text() -> impl Strategy<Value = String> {
    prop::collection::vec(prop::sample::select(&SJIS_REPERTOIRE[..]), 0..64)
        .prop_map(|chars| chars.into_iter().collect())
}

proptest! {
    #![proptest_config(config())]

    /// The stream may be cut anywhere, inside a multi-byte character too.
    #[test]
    fn decoding_does_not_depend_on_the_chunking(
        bytes in stream(),
        cuts in cuts(),
        encoding in prop::sample::select(&ENCODINGS[..]),
    ) {
        let whole = decode_chunks(encoding, &[&bytes]);
        let pieces = decode_chunks(encoding, &split(&bytes, &cuts));
        prop_assert_eq!(&pieces, &whole);
        prop_assert!(String::from_utf8(pieces).is_ok());
    }

    #[test]
    fn shift_jis_output_is_always_valid_utf8(bytes in stream(), cuts in cuts()) {
        let out = decode_chunks(SessionEncoding::ShiftJis, &split(&bytes, &cuts));
        prop_assert!(String::from_utf8(out).is_ok());
    }

    #[test]
    fn encoded_text_decodes_back(text in sjis_text(), cuts in cuts()) {
        let bytes = encode(SessionEncoding::ShiftJis, &text).expect("in the repertoire");
        let decoded = decode_chunks(SessionEncoding::ShiftJis, &split(&bytes, &cuts));
        let decoded = String::from_utf8(decoded).expect("UTF-8");
        if text.chars().any(folded) {
            // Not the same text, but encoding it again gives the same bytes.
            prop_assert_eq!(encode(SessionEncoding::ShiftJis, &decoded), Ok(bytes));
        } else {
            prop_assert_eq!(decoded, text);
        }
    }

    #[test]
    fn utf8_text_round_trips(text in any::<String>(), cuts in cuts()) {
        let bytes = encode(SessionEncoding::Utf8, &text).expect("UTF-8 holds every char");
        prop_assert_eq!(&bytes, text.as_bytes());
        let decoded = decode_chunks(SessionEncoding::Utf8, &split(&bytes, &cuts));
        prop_assert_eq!(decoded, bytes);
    }

    /// The first unencodable character is the one reported.
    #[test]
    fn an_unmappable_character_fails_the_whole_input(
        prefix in sjis_text(),
        suffix in sjis_text(),
    ) {
        // U+1F600 has no Shift_JIS code.
        let text = format!("{prefix}\u{1F600}{suffix}");
        prop_assert_eq!(encode(SessionEncoding::ShiftJis, &text), Err('\u{1F600}'));
    }

    #[test]
    fn newline_conversion_does_not_depend_on_the_chunking(
        bytes in stream(),
        cuts in cuts(),
        mode in prop::sample::select(&NEWLINES[..]),
    ) {
        let whole = NewlineConverter::new(mode).push(&bytes);
        let mut converter = NewlineConverter::new(mode);
        let pieces: Vec<u8> = split(&bytes, &cuts)
            .into_iter()
            .flat_map(|chunk| converter.push(chunk))
            .collect();
        prop_assert_eq!(pieces, whole);
    }

    #[test]
    fn newline_conversion_leaves_no_bare_line_end(bytes in stream()) {
        let cr = NewlineConverter::new(ReceiveNewline::Cr).push(&bytes);
        prop_assert_eq!(&cr, &bytes);
        for mode in [ReceiveNewline::Lf, ReceiveNewline::Auto] {
            let out = NewlineConverter::new(mode).push(&bytes);
            for (at, byte) in out.iter().enumerate() {
                prop_assert!(*byte != b'\n' || (at > 0 && out[at - 1] == b'\r'), "{mode:?}");
            }
        }
        let out = NewlineConverter::new(ReceiveNewline::CrLf).push(&bytes);
        for (at, byte) in out.iter().enumerate() {
            prop_assert!(*byte != b'\r' || out.get(at + 1) == Some(&b'\n'));
        }
    }

    /// Auto adds one CR before each LF that does not follow a CR, nothing else.
    #[test]
    fn auto_newline_only_inserts_cr_before_a_bare_lf(bytes in stream()) {
        let out = NewlineConverter::new(ReceiveNewline::Auto).push(&bytes);
        let bare_lfs = bytes
            .iter()
            .enumerate()
            .filter(|(at, byte)| **byte == b'\n' && (*at == 0 || bytes[*at - 1] != b'\r'))
            .count();
        prop_assert_eq!(out.len(), bytes.len() + bare_lfs);
    }

    #[test]
    fn paste_pieces_rebuild_the_text_with_one_line_end_each(text in "[a-z\r\n é日]{0,40}") {
        let pieces = split_paste(&text);
        let mut rebuilt = String::new();
        for (at, piece) in pieces.iter().enumerate() {
            match piece {
                PastePiece::Text(part) => {
                    prop_assert!(!part.is_empty(), "empty text piece");
                    prop_assert!(
                        !matches!(pieces.get(at + 1), Some(PastePiece::Text(_))),
                        "two text pieces in a row"
                    );
                    rebuilt.push_str(part);
                }
                PastePiece::Newline => rebuilt.push('\n'),
            }
        }
        prop_assert_eq!(rebuilt, text.replace("\r\n", "\n").replace('\r', "\n"));
    }
}
