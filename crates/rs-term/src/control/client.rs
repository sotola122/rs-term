//! `rs-term ctl`: one request to a control endpoint from the command line.

use std::ffi::OsString;
use std::io::{self, BufReader, Write};

use interprocess::local_socket::Stream;

use super::endpoint::{self, Endpoint};
use super::protocol::{parse_request, read_reply, Reply, Request};
use crate::cli::{parse_ctl, Ctl, CTL_HELP};

/// Exit codes of `rs-term ctl`.
const OK: i32 = 0;
const FAILED: i32 = 1;
const USAGE: i32 = 2;

/// Runs `rs-term ctl ARGS` and returns the exit code: 0 on `ok`, 1 on `err`,
/// 2 on a usage or connect error.
pub fn run(args: &[OsString]) -> i32 {
    let args: Option<Vec<&str>> = args.iter().map(|arg| arg.to_str()).collect();
    let parsed = match args {
        Some(args) => parse_ctl(&args),
        None => Err("Argument is not valid UTF-8".to_string()),
    };
    match parsed {
        Ok(Ctl::Help) => {
            print!("{CTL_HELP}");
            OK
        }
        Ok(Ctl::List) => list(),
        Ok(Ctl::Request { name, line }) => request(&name, &line),
        Err(message) => fail(USAGE, &message),
    }
}

fn fail(code: i32, message: &str) -> i32 {
    // Stderr may be gone; the exit code still tells.
    let _ = writeln!(io::stderr(), "rs-term ctl: {message}");
    code
}

fn list() -> i32 {
    match endpoint::list() {
        Ok(names) => {
            let mut out = io::stdout().lock();
            for name in names {
                if writeln!(out, "{name}").is_err() {
                    break;
                }
            }
            OK
        }
        Err(error) => fail(FAILED, &format!("Cannot list endpoints (OS: {error})")),
    }
}

fn request(name: &str, line: &str) -> i32 {
    let stream = match Endpoint::named(name).and_then(|endpoint| {
        endpoint.connect().map_err(|error| match error.kind() {
            io::ErrorKind::TimedOut => format!("Endpoint {name} is busy"),
            _ => format!("Cannot connect to {name} (OS: {error})"),
        })
    }) {
        Ok(stream) => stream,
        Err(message) => return fail(USAGE, &message),
    };
    let streaming = matches!(parse_request(line), Ok(Request::Subscribe));
    match print_replies(&stream, line, streaming) {
        Ok(code) => code,
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => OK,
        Err(error) => fail(FAILED, &format!("Connection failed (OS: {error})")),
    }
}

/// Sends `line` and prints the payloads: one reply, or all of a `subscribe`.
fn print_replies(stream: &Stream, line: &str, streaming: bool) -> io::Result<i32> {
    send_line(stream, line)?;
    let mut reader = BufReader::new(stream);
    loop {
        match read_reply(&mut reader)? {
            Some(Reply::Ok(payload)) => {
                let mut out = io::stdout().lock();
                out.write_all(payload.as_bytes())?;
                out.flush()?;
            }
            Some(Reply::Err(message)) => return Ok(fail(FAILED, &message)),
            None if streaming => return Ok(OK),
            None => return Ok(fail(FAILED, "The endpoint closed without a reply")),
        }
        if !streaming {
            return Ok(OK);
        }
    }
}

fn send_line(stream: &Stream, line: &str) -> io::Result<()> {
    let mut out = stream;
    out.write_all(format!("{line}\n").as_bytes())?;
    out.flush()
}

/// Sends `line` and reads its single reply.
#[cfg(test)]
pub fn request_once(stream: &Stream, line: &str) -> io::Result<Reply> {
    send_line(stream, line)?;
    read_reply(&mut BufReader::new(stream))?
        .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))
}
