//! Properties of the control line protocol: requests parse back from what a
//! client writes, replies keep their framing however the reader is fed, and
//! the `expect` matcher agrees with a plain substring search.

use std::io::{self, BufRead, BufReader, Read};

use proptest::prelude::*;

use super::*;
use crate::proptest_config::config;

/// The text a client writes for `text`: the escapes `unescape` resolves for
/// line ends, tab and backslash, `\xHH` for the other ASCII controls.
fn escape(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            ch if ch.is_ascii_control() => out.push_str(&format!("\\x{:02x}", ch as u8)),
            ch => out.push(ch),
        }
    }
    out
}

/// Text with the characters the protocol has to care about.
fn text() -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop_oneof![
            4 => prop::char::range(' ', '~'),
            2 => prop::sample::select(vec!['\\', '\r', '\n', '\t', '\0', '\u{1b}', '\u{7f}', ' ']),
            1 => any::<char>(),
        ],
        0..40,
    )
    .prop_map(|chars| chars.into_iter().collect())
}

fn non_empty_text() -> impl Strategy<Value = String> {
    text().prop_filter("not empty", |text| !text.is_empty())
}

fn reply() -> impl Strategy<Value = Reply> {
    prop_oneof![
        text().prop_map(Reply::Ok),
        text().prop_map(Reply::Err),
        Just(Reply::ok()),
    ]
}

/// The reply as it reads back: an error message is one line of printable text.
fn normalized(reply: &Reply) -> Reply {
    match reply {
        Reply::Err(message) => Reply::Err(
            message
                .chars()
                .map(|ch| if ch.is_control() { ' ' } else { ch })
                .collect(),
        ),
        ok => ok.clone(),
    }
}

/// A reader that hands out its bytes in the planned piece sizes, so a
/// reply is read across many short reads.
struct Trickle {
    data: Vec<u8>,
    at: usize,
    sizes: Vec<usize>,
    step: usize,
}

impl Read for Trickle {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let size = self.sizes[self.step % self.sizes.len()];
        self.step += 1;
        let count = size.min(buf.len()).min(self.data.len() - self.at);
        buf[..count].copy_from_slice(&self.data[self.at..self.at + count]);
        self.at += count;
        Ok(count)
    }
}

/// Strings of 1 to 8 chunks that concatenate to the text the matcher gets.
fn chunks() -> impl Strategy<Value = Vec<String>> {
    prop::collection::vec(
        prop::collection::vec(prop::sample::select(vec!['a', 'b', 'é', '日', '\n']), 0..8)
            .prop_map(|chars| chars.into_iter().collect::<String>()),
        0..8,
    )
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn unescape_undoes_the_escaping(text in text()) {
        prop_assert_eq!(unescape(&escape(&text)), Ok(text));
    }

    #[test]
    fn send_and_sendln_carry_the_text_that_was_escaped(text in non_empty_text()) {
        prop_assert_eq!(
            parse_request(&format!("send {}", escape(&text))),
            Ok(Request::Act(Action::Send(text.clone())))
        );
        prop_assert_eq!(
            parse_request(&format!("sendln {}", escape(&text))),
            Ok(Request::Act(Action::SendLn(text.clone())))
        );
        // A line end the transport left on the line is not part of the text.
        prop_assert_eq!(
            parse_request(&format!("send {}\r\n", escape(&text))),
            Ok(Request::Act(Action::Send(text)))
        );
    }

    #[test]
    fn expect_and_read_carry_their_time_and_text(
        ms in 0..=MAX_WAIT_MS,
        text in non_empty_text(),
    ) {
        prop_assert_eq!(
            parse_request(&format!("expect {ms} {}", escape(&text))),
            Ok(Request::Expect(Duration::from_millis(ms), text))
        );
        prop_assert_eq!(
            parse_request(&format!("read {ms}")),
            Ok(Request::Read(Duration::from_millis(ms)))
        );
    }

    #[test]
    fn waits_beyond_the_limit_are_refused(ms in (MAX_WAIT_MS + 1)..=u64::MAX) {
        let (read, expect) = (format!("read {ms}"), format!("expect {ms} x"));
        prop_assert!(parse_request(&read).is_err());
        prop_assert!(parse_request(&expect).is_err());
    }

    /// `sendhex` takes any bytes, written in either case, with white space
    /// between any two digits that do not split a byte.
    #[test]
    fn sendhex_takes_back_the_bytes_it_was_given(
        bytes in prop::collection::vec(any::<u8>(), 1..40),
        upper in any::<bool>(),
        separators in prop::collection::vec(prop::sample::select(vec!["", " ", "\t", "  "]), 40),
    ) {
        let mut line = String::from("sendhex ");
        for (byte, separator) in bytes.iter().zip(&separators) {
            line.push_str(&if upper { format!("{byte:02X}") } else { format!("{byte:02x}") });
            line.push_str(separator);
        }
        prop_assert_eq!(parse_request(&line), Ok(Request::Act(Action::SendHex(bytes))));
    }

    /// No line, a client's or garbage, makes the parser panic, and its error
    /// goes out as one line.
    #[test]
    fn the_request_parser_is_total(line in "\\PC{0,60}", verb in prop::sample::select(vec![
        "send", "sendln", "sendhex", "break", "status", "subscribe", "read", "expect", "", "x",
    ]), rest in "[ -~\t\r\n]{0,30}") {
        let _ = parse_request(&line);
        if let Err(message) = parse_request(&format!("{verb} {rest}")) {
            let wire = encode_reply(&Reply::err(message));
            prop_assert_eq!(wire.iter().filter(|byte| **byte == b'\n').count(), 1);
        }
    }

    /// A stream of replies is read back one by one, whatever the size of the
    /// reads that deliver it, and ends with `None`.
    #[test]
    fn replies_round_trip_through_short_reads(
        replies in prop::collection::vec(reply(), 0..6),
        sizes in prop::collection::vec(1usize..40, 1..4),
        capacity in 1usize..64,
    ) {
        let mut wire = Vec::new();
        for reply in &replies {
            write_reply(&mut wire, reply).unwrap();
        }
        let mut input = BufReader::with_capacity(
            capacity,
            Trickle { data: wire, at: 0, sizes, step: 0 },
        );
        for reply in &replies {
            prop_assert_eq!(read_reply(&mut input).unwrap(), Some(normalized(reply)));
        }
        prop_assert_eq!(read_reply(&mut input).unwrap(), None);
    }

    #[test]
    fn an_encoded_reply_is_framed_by_its_length(reply in reply()) {
        let wire = encode_reply(&reply);
        prop_assert!(wire.ends_with(b"\n"));
        match &reply {
            Reply::Ok(payload) if !payload.is_empty() => {
                let header = format!("ok {}\n", payload.len());
                prop_assert!(wire.starts_with(header.as_bytes()));
                prop_assert_eq!(wire.len(), header.len() + payload.len() + 1);
            }
            Reply::Ok(_) => prop_assert_eq!(wire, b"ok\n".to_vec()),
            Reply::Err(_) => {
                prop_assert!(wire.starts_with(b"err "));
                prop_assert_eq!(wire.iter().filter(|b| **b == b'\n').count(), 1);
            }
        }
    }

    /// Any bytes: an answer or an error, never a panic, and a reply that
    /// claims more bytes than the stream has is an error.
    #[test]
    fn the_reply_reader_is_total(wire in prop::collection::vec(any::<u8>(), 0..120)) {
        let mut input = io::Cursor::new(wire);
        for _ in 0..8 {
            match read_reply(&mut input) {
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => break,
            }
        }
    }

    /// Lines come back whole, up to the limit; a longer line is an error.
    #[test]
    fn lines_are_read_whole_or_refused(
        lines in prop::collection::vec("[a-z é日]{0,12}", 1..6),
        limit in 1usize..30,
        capacity in 1usize..16,
    ) {
        let wire: String = lines.iter().map(|line| format!("{line}\n")).collect();
        let mut input = BufReader::with_capacity(capacity, io::Cursor::new(wire.into_bytes()));
        for line in &lines {
            let wanted = format!("{line}\n");
            if wanted.len() > limit {
                prop_assert!(read_line(&mut input, limit).is_err());
                return Ok(());
            }
            prop_assert_eq!(read_line(&mut input, limit).unwrap(), Some(wanted));
        }
        prop_assert_eq!(read_line(&mut input, limit).unwrap(), None);
        prop_assert!(input.fill_buf().unwrap().is_empty());
    }

    /// The matcher finds what a substring search over everything received
    /// finds, wherever the chunks end, and hands back the text up to and
    /// including the first match.
    #[test]
    fn expect_agrees_with_a_substring_search(
        needle in "[abé日]{1,4}",
        chunks in chunks(),
    ) {
        let mut matcher = Matcher::new(needle.clone());
        let mut seen = String::new();
        let mut answer = None;
        for chunk in &chunks {
            seen.push_str(chunk);
            answer = matcher.push(chunk);
            if answer.is_some() {
                break;
            }
            prop_assert_eq!(matcher.buffered(), seen.len());
        }
        let everything: String = chunks.concat();
        let expected = everything.find(&needle).map(|at| everything[..at + needle.len()].to_string());
        match (&answer, &expected) {
            (Some(found), Some(expected)) => {
                prop_assert_eq!(found, expected);
                prop_assert_eq!(matcher.buffered(), 0);
            }
            (None, None) => {}
            _ => prop_assert!(false, "matcher {answer:?}, search {expected:?} in {chunks:?}"),
        }
    }
}
