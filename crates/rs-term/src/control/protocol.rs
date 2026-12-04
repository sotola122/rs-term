//! The line protocol of the control endpoint: requests, escapes, reply
//! frames and the matcher behind `expect`.

use std::io::{self, BufRead, Read, Write};
use std::time::Duration;

/// The longest request line a server reads.
pub const MAX_LINE: usize = 1 << 20;
/// The most text one reply carries; `read` ends and `expect` fails beyond it.
pub const MAX_PAYLOAD: usize = 4 << 20;
/// The longest wait `read` and `expect` accept, in milliseconds.
pub const MAX_WAIT_MS: u64 = 3_600_000;
/// The largest payload a client accepts from a server.
const MAX_REPLY: u64 = 64 << 20;

/// What the application thread does for a client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Text as typed: session encoding, transmit newline for line ends.
    Send(String),
    /// `Send` plus the transmit newline.
    SendLn(String),
    SendHex(Vec<u8>),
    Break,
    Status,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Act(Action),
    /// Everything received during the next `Duration`.
    Read(Duration),
    /// Everything received up to and including the first match.
    Expect(Duration, String),
    Subscribe,
}

/// Parses one request line (without its line end).
pub fn parse_request(line: &str) -> Result<Request, String> {
    let line = line.trim_end_matches(['\r', '\n']);
    let (word, rest) = match line.split_once(' ') {
        Some((word, rest)) => (word, Some(rest)),
        None => (line, None),
    };
    match word {
        "send" => match rest {
            Some(text) if !text.is_empty() => Ok(Request::Act(Action::Send(unescape(text)?))),
            _ => Err("send needs text".into()),
        },
        "sendln" => Ok(Request::Act(Action::SendLn(unescape(rest.unwrap_or(""))?))),
        "sendhex" => Ok(Request::Act(Action::SendHex(parse_hex(
            rest.unwrap_or(""),
        )?))),
        "break" => no_argument(word, rest, Request::Act(Action::Break)),
        "status" => no_argument(word, rest, Request::Act(Action::Status)),
        "subscribe" => no_argument(word, rest, Request::Subscribe),
        "read" => Ok(Request::Read(parse_wait(rest.unwrap_or(""))?)),
        "expect" => {
            let (wait, text) = rest
                .and_then(|rest| rest.split_once(' '))
                .filter(|(_, text)| !text.is_empty())
                .ok_or("expect needs a time in ms and text")?;
            Ok(Request::Expect(parse_wait(wait)?, unescape(text)?))
        }
        "" => Err("empty request".into()),
        other => Err(format!("unknown request `{}`", printable(other))),
    }
}

fn no_argument(word: &str, rest: Option<&str>, request: Request) -> Result<Request, String> {
    match rest {
        None => Ok(request),
        Some(_) => Err(format!("{word} takes no argument")),
    }
}

fn parse_wait(text: &str) -> Result<Duration, String> {
    match text.trim().parse::<u64>() {
        Ok(ms) if ms <= MAX_WAIT_MS => Ok(Duration::from_millis(ms)),
        _ => Err(format!("time must be 0 to {MAX_WAIT_MS} ms")),
    }
}

fn parse_hex(text: &str) -> Result<Vec<u8>, String> {
    let digits: Vec<u8> = text
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    if digits.is_empty() {
        return Err("sendhex needs hex digits".into());
    }
    if !digits.len().is_multiple_of(2) {
        return Err("sendhex needs an even number of hex digits".into());
    }
    digits
        .chunks(2)
        .map(|pair| match (hex_value(pair[0]), hex_value(pair[1])) {
            (Some(high), Some(low)) => Ok(high << 4 | low),
            _ => Err("sendhex takes only hex digits".to_string()),
        })
        .collect()
}

fn hex_value(byte: u8) -> Option<u8> {
    (byte as char).to_digit(16).map(|digit| digit as u8)
}

/// Resolves `\r \n \t \\ \xHH` (`HH` up to `7f`; use `sendhex` for bytes).
pub fn unescape(text: &str) -> Result<String, String> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('r') => out.push('\r'),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('\\') => out.push('\\'),
            Some('x') => out.push(hex_escape(&mut chars)?),
            Some(other) => return Err(format!("unknown escape `\\{other}`")),
            None => return Err("text ends with a lone backslash".into()),
        }
    }
    Ok(out)
}

fn hex_escape(chars: &mut std::str::Chars<'_>) -> Result<char, String> {
    let mut value = 0u8;
    for _ in 0..2 {
        let digit = chars
            .next()
            .and_then(|ch| ch.to_digit(16))
            .ok_or("`\\x` needs two hex digits")?;
        value = value << 4 | digit as u8;
    }
    if value > 0x7f {
        return Err("`\\x` above 7f is for sendhex".into());
    }
    Ok(value as char)
}

/// A name or word from a request, safe to show in an error line.
fn printable(text: &str) -> String {
    text.chars()
        .take(32)
        .filter(|ch| !ch.is_control())
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// An empty payload is sent as a bare `ok`.
    Ok(String),
    Err(String),
}

impl Reply {
    pub fn ok() -> Self {
        Self::Ok(String::new())
    }

    pub fn err(message: impl Into<String>) -> Self {
        Self::Err(message.into())
    }
}

/// The bytes of one reply: `ok\n`, `ok <len>\n<payload>\n` or
/// `err <message>\n` with the message on one line.
pub fn encode_reply(reply: &Reply) -> Vec<u8> {
    match reply {
        Reply::Ok(payload) if payload.is_empty() => b"ok\n".to_vec(),
        Reply::Ok(payload) => {
            let mut out = format!("ok {}\n", payload.len()).into_bytes();
            out.extend_from_slice(payload.as_bytes());
            out.push(b'\n');
            out
        }
        Reply::Err(message) => {
            let line: String = message
                .chars()
                .map(|ch| if ch.is_control() { ' ' } else { ch })
                .collect();
            format!("err {line}\n").into_bytes()
        }
    }
}

pub fn write_reply(out: &mut impl Write, reply: &Reply) -> io::Result<()> {
    out.write_all(&encode_reply(reply))?;
    out.flush()
}

/// Reads one reply; `None` at the end of the stream.
pub fn read_reply(input: &mut impl BufRead) -> io::Result<Option<Reply>> {
    let Some(header) = read_line(input, 4096)? else {
        return Ok(None);
    };
    let header = header.trim_end_matches(['\r', '\n']);
    if let Some(message) = header.strip_prefix("err ") {
        return Ok(Some(Reply::Err(message.to_string())));
    }
    let length = match header {
        "ok" => return Ok(Some(Reply::ok())),
        _ => header
            .strip_prefix("ok ")
            .and_then(|length| length.parse::<u64>().ok())
            .filter(|length| *length <= MAX_REPLY)
            .ok_or_else(|| invalid("unexpected reply"))?,
    };
    let mut payload = Vec::new();
    input.by_ref().take(length).read_to_end(&mut payload)?;
    let mut end = [0u8; 1];
    if payload.len() as u64 != length || input.read(&mut end)? != 1 || end[0] != b'\n' {
        return Err(invalid("reply payload is cut short"));
    }
    let payload = String::from_utf8(payload).map_err(|_| invalid("reply is not UTF-8"))?;
    Ok(Some(Reply::Ok(payload)))
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_string())
}

/// One line of at most `limit` bytes; `None` at the end of the stream.
pub fn read_line(input: &mut impl BufRead, limit: usize) -> io::Result<Option<String>> {
    let mut buf = Vec::new();
    let read = input
        .by_ref()
        .take(limit as u64 + 1)
        .read_until(b'\n', &mut buf)?;
    if read == 0 {
        return Ok(None);
    }
    if buf.len() > limit {
        return Err(invalid("line too long"));
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| invalid("line is not UTF-8"))
}

/// Finds `needle` in a stream of text that arrives in chunks.
#[derive(Debug)]
pub struct Matcher {
    needle: String,
    seen: String,
}

impl Matcher {
    pub fn new(needle: String) -> Self {
        Self {
            needle,
            seen: String::new(),
        }
    }

    /// Adds `chunk`. At the first match, returns all text seen up to and
    /// including it.
    pub fn push(&mut self, chunk: &str) -> Option<String> {
        // A match that ends in `chunk` starts at most `needle.len() - 1`
        // bytes before it.
        let back = self.needle.len().saturating_sub(1);
        let from = self
            .seen
            .floor_char_boundary(self.seen.len().saturating_sub(back));
        self.seen.push_str(chunk);
        let at = self.seen[from..].find(&self.needle)?;
        self.seen.truncate(from + at + self.needle.len());
        Some(std::mem::take(&mut self.seen))
    }

    /// Bytes held while waiting for a match.
    pub fn buffered(&self) -> usize {
        self.seen.len()
    }
}

#[cfg(test)]
mod proptests;

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(count: u64) -> Duration {
        Duration::from_millis(count)
    }

    #[test]
    fn parses_every_request() {
        assert_eq!(
            parse_request("send AT"),
            Ok(Request::Act(Action::Send("AT".into())))
        );
        assert_eq!(
            parse_request("sendln AT"),
            Ok(Request::Act(Action::SendLn("AT".into())))
        );
        assert_eq!(
            parse_request("sendln"),
            Ok(Request::Act(Action::SendLn(String::new())))
        );
        assert_eq!(
            parse_request("sendhex 41 54 0d"),
            Ok(Request::Act(Action::SendHex(vec![0x41, 0x54, 0x0d])))
        );
        assert_eq!(parse_request("break"), Ok(Request::Act(Action::Break)));
        assert_eq!(parse_request("status"), Ok(Request::Act(Action::Status)));
        assert_eq!(parse_request("subscribe"), Ok(Request::Subscribe));
        assert_eq!(parse_request("read 250"), Ok(Request::Read(ms(250))));
        assert_eq!(
            parse_request("expect 1500 login: "),
            Ok(Request::Expect(ms(1500), "login: ".into()))
        );
    }

    #[test]
    fn only_the_first_space_separates_the_text() {
        assert_eq!(
            parse_request("send  a  b "),
            Ok(Request::Act(Action::Send(" a  b ".into())))
        );
        assert_eq!(
            parse_request("send hi\r\n"),
            Ok(Request::Act(Action::Send("hi".into())))
        );
    }

    #[test]
    fn rejects_bad_requests() {
        for line in [
            "",
            "frob",
            "send",
            "send ",
            "break now",
            "status 1",
            "read",
            "read soon",
            "read -1",
            "read 3600001",
            "expect 100",
            "expect 100 ",
            "expect x ok",
            "sendhex",
            "sendhex 4",
            "sendhex zz",
            "send \\q",
            "send abc\\",
            "send \\x4",
            "send \\x80",
        ] {
            assert!(parse_request(line).is_err(), "{line:?}");
        }
    }

    #[test]
    fn escapes_resolve() {
        assert_eq!(unescape("a\\r\\n\\t\\\\b").unwrap(), "a\r\n\t\\b");
        assert_eq!(unescape("\\x1b[A\\x7F").unwrap(), "\u{1b}[A\u{7f}");
        assert_eq!(unescape("日本\\x41").unwrap(), "日本A");
        assert_eq!(unescape("\\\\n").unwrap(), "\\n");
    }

    #[test]
    fn replies_are_framed_by_length() {
        assert_eq!(encode_reply(&Reply::ok()), b"ok\n");
        assert_eq!(encode_reply(&Reply::Ok("hi".into())), b"ok 2\nhi\n");
        // The length counts bytes, and a payload may hold line ends.
        assert_eq!(
            encode_reply(&Reply::Ok("日\nx".into())),
            "ok 5\n日\nx\n".as_bytes()
        );
        assert_eq!(encode_reply(&Reply::err("nope")), b"err nope\n");
        assert_eq!(encode_reply(&Reply::err("a\nb")), b"err a b\n");
    }

    #[test]
    fn replies_read_back_one_after_another() {
        let mut wire = Vec::new();
        for reply in [
            Reply::Ok("日本\nline\n".into()),
            Reply::ok(),
            Reply::err("boom"),
            Reply::Ok("last".into()),
        ] {
            write_reply(&mut wire, &reply).unwrap();
        }
        let mut input = io::Cursor::new(wire);
        assert_eq!(
            read_reply(&mut input).unwrap(),
            Some(Reply::Ok("日本\nline\n".into()))
        );
        assert_eq!(read_reply(&mut input).unwrap(), Some(Reply::ok()));
        assert_eq!(read_reply(&mut input).unwrap(), Some(Reply::err("boom")));
        assert_eq!(
            read_reply(&mut input).unwrap(),
            Some(Reply::Ok("last".into()))
        );
        assert_eq!(read_reply(&mut input).unwrap(), None);
    }

    #[test]
    fn a_cut_or_wrong_reply_is_an_error() {
        for wire in ["ok 5\nab", "ok 2\nabc", "ok 2\nab", "hello\n", "ok x\n"] {
            let mut input = io::Cursor::new(wire.as_bytes().to_vec());
            assert!(read_reply(&mut input).is_err(), "{wire:?}");
        }
    }

    #[test]
    fn reads_bounded_lines() {
        let mut input = io::Cursor::new(b"one\ntwo".to_vec());
        assert_eq!(read_line(&mut input, 16).unwrap(), Some("one\n".into()));
        assert_eq!(read_line(&mut input, 16).unwrap(), Some("two".into()));
        assert_eq!(read_line(&mut input, 16).unwrap(), None);
        let mut long = io::Cursor::new(b"0123456789\n".to_vec());
        assert!(read_line(&mut long, 5).is_err());
        let mut exact = io::Cursor::new(b"0123\n".to_vec());
        assert_eq!(read_line(&mut exact, 5).unwrap(), Some("0123\n".into()));
        let mut binary = io::Cursor::new(vec![0xff, b'\n']);
        assert!(read_line(&mut binary, 5).is_err());
    }

    #[test]
    fn expect_matches_across_chunk_boundaries() {
        let mut matcher = Matcher::new("login: ".into());
        assert_eq!(matcher.push("boot ok\r\nlo"), None);
        assert_eq!(matcher.push("gin"), None);
        assert_eq!(matcher.push(": "), Some("boot ok\r\nlogin: ".into()));
        // The text after the match is not part of the answer.
        let mut matcher = Matcher::new("ab".into());
        assert_eq!(matcher.push("xa"), None);
        assert_eq!(matcher.push("bcd"), Some("xab".into()));
    }

    #[test]
    fn expect_handles_one_byte_chunks_and_multibyte_text() {
        let mut matcher = Matcher::new("日本".into());
        let mut found = None;
        for ch in "ab日本c".chars() {
            found = found.or(matcher.push(&ch.to_string()));
        }
        assert_eq!(found, Some("ab日本".into()));
        let mut matcher = Matcher::new("aa".into());
        assert_eq!(matcher.push("a"), None);
        assert_eq!(matcher.push("b"), None);
        assert_eq!(matcher.push("aa"), Some("abaa".into()));
    }

    #[test]
    fn expect_forgets_the_text_it_returned() {
        let mut matcher = Matcher::new("ab".into());
        assert_eq!(matcher.push("a"), None);
        assert_eq!(matcher.buffered(), 1);
        assert_eq!(matcher.push("b"), Some("ab".into()));
        assert_eq!(matcher.buffered(), 0);
    }
}
