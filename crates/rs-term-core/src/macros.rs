//! Macro scripts: a subset of the Tera Term macro language (TTL), run as a
//! state machine without any I/O. The caller feeds the engine the text
//! received since the last call and the current time, and carries out the
//! actions it returns.

mod parse;
#[cfg(test)]
mod proptests;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Most operations run in one `step`; a script that loops without a wait
/// resumes on the next call.
const MAX_STEPS: usize = 1000;
/// Received text kept for waits; older text is dropped.
const MAX_BUFFER: usize = 64 * 1024;
const RESULT: &str = "result";

/// A script that does not parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacroError {
    /// 1-based line of the script.
    pub line: usize,
    pub message: String,
}

impl fmt::Display for MacroError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for MacroError {}

/// What the caller has to do for the script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacroAction {
    /// Text as written; the session encodes it.
    Send(String),
    /// Bytes for the wire as they are (character codes 128 to 255).
    SendBytes(Vec<u8>),
    /// Text followed by the transmit newline, which the session adds.
    SendLine(String),
    Break,
    LogOpen(PathBuf),
    LogClose,
    /// A note for the status line.
    Message(String),
    /// The script ended.
    Finished,
    /// The script stopped on an error.
    Failed(String),
}

/// A part of a text argument.
#[derive(Debug)]
enum Piece {
    Text(String),
    /// A character code from 128 to 255: one byte on the wire, whatever the
    /// session encoding is.
    Raw(u8),
    /// An integer variable: a character code when sent, decimal when shown.
    Var(String),
}

#[derive(Debug)]
enum Expr {
    Lit(i64),
    Var(String),
    Neg(Box<Expr>),
    Bin(Box<Expr>, Arith, Box<Expr>),
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Arith {
    Add,
    Sub,
    Mul,
    Div,
}

#[derive(Debug, Clone, Copy)]
enum Cmp {
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
}

#[derive(Debug)]
struct Cond {
    left: Expr,
    cmp: Cmp,
    right: Expr,
}

#[derive(Debug)]
enum Kind {
    Send {
        pieces: Vec<Piece>,
        line: bool,
    },
    Break,
    Wait {
        patterns: Vec<String>,
        line: bool,
    },
    /// Wait limit: the value times the factor in milliseconds.
    Timeout(Expr, u64),
    /// Pause: the value times the factor in milliseconds.
    Pause(Expr, u64),
    LogOpen(Vec<Piece>),
    LogClose,
    Message(Vec<Piece>),
    FlushRecv,
    Set(String, Expr),
    Jump(usize),
    JumpIf(Cond, usize),
    JumpUnless(Cond, usize),
    End,
}

#[derive(Debug)]
struct Op {
    kind: Kind,
    /// Line of the script, for error messages.
    line: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Ready,
    /// In a wait; the time it gives up, if it has a limit.
    Waiting(Option<Instant>),
    /// In a pause; the time it ends.
    Pausing(Instant),
    Done,
}

#[derive(Debug)]
pub struct MacroEngine {
    program: Arc<[Op]>,
    pc: usize,
    vars: HashMap<String, i64>,
    /// Wait limit; zero waits forever.
    timeout: Duration,
    state: State,
    /// Received text no wait has used yet.
    buffer: String,
}

impl MacroEngine {
    /// Parses a script. Commands and names are case-insensitive; `;` starts a
    /// comment.
    pub fn parse(source: &str) -> Result<Self, MacroError> {
        let program = parse::program(source)?;
        Ok(Self {
            program: program.into(),
            pc: 0,
            vars: HashMap::from([(RESULT.to_string(), 0)]),
            timeout: Duration::ZERO,
            state: State::Ready,
            buffer: String::new(),
        })
    }

    /// True once the script has ended or failed.
    pub fn is_finished(&self) -> bool {
        self.state == State::Done
    }

    /// Runs the script as far as it can go at `now` with `received`, the text
    /// received since the last call, and returns what to do.
    pub fn step(&mut self, now: Instant, received: &str) -> Vec<MacroAction> {
        let mut actions = Vec::new();
        if self.state == State::Done {
            return actions;
        }
        self.push_received(received);
        let program = Arc::clone(&self.program);
        for _ in 0..MAX_STEPS {
            if !self.run_op(&program, now, &mut actions) {
                break;
            }
        }
        actions
    }

    fn push_received(&mut self, received: &str) {
        self.buffer.push_str(received);
        if self.buffer.len() > MAX_BUFFER {
            let mut cut = self.buffer.len() - MAX_BUFFER;
            while !self.buffer.is_char_boundary(cut) {
                cut += 1;
            }
            self.buffer.drain(..cut);
        }
    }

    /// Runs the operation at `pc`. False when the script has to wait for
    /// time or text, or has ended.
    fn run_op(&mut self, program: &[Op], now: Instant, actions: &mut Vec<MacroAction>) -> bool {
        let Some(op) = program.get(self.pc) else {
            self.finish(actions);
            return false;
        };
        match self.exec(op, now, actions) {
            Ok(go_on) => go_on,
            Err(message) => {
                self.state = State::Done;
                actions.push(MacroAction::Failed(format!("line {}: {message}", op.line)));
                false
            }
        }
    }

    fn finish(&mut self, actions: &mut Vec<MacroAction>) {
        self.state = State::Done;
        actions.push(MacroAction::Finished);
    }

    fn exec(
        &mut self,
        op: &Op,
        now: Instant,
        actions: &mut Vec<MacroAction>,
    ) -> Result<bool, String> {
        match &op.kind {
            Kind::Wait { patterns, line } => return Ok(self.wait(patterns, *line, now)),
            Kind::Pause(value, factor) => return self.pause(value, *factor, now),
            Kind::Send { pieces, line } => self.emit_send(pieces, *line, actions)?,
            Kind::Break => actions.push(MacroAction::Break),
            Kind::LogOpen(pieces) => {
                let path = self.shown(pieces)?;
                if path.is_empty() {
                    return Err("the log file name is empty".into());
                }
                actions.push(MacroAction::LogOpen(PathBuf::from(path)));
            }
            Kind::LogClose => actions.push(MacroAction::LogClose),
            Kind::Message(pieces) => actions.push(MacroAction::Message(self.shown(pieces)?)),
            Kind::FlushRecv => self.buffer.clear(),
            Kind::Timeout(value, factor) => self.timeout = self.duration(value, *factor)?,
            Kind::Set(name, value) => {
                let value = self.eval(value)?;
                match self.vars.get_mut(name) {
                    Some(slot) => *slot = value,
                    None => {
                        self.vars.insert(name.clone(), value);
                    }
                }
            }
            Kind::Jump(target) => {
                self.pc = *target;
                return Ok(true);
            }
            Kind::JumpIf(cond, target) => {
                if self.test(cond)? {
                    self.pc = *target;
                    return Ok(true);
                }
            }
            Kind::JumpUnless(cond, target) => {
                if !self.test(cond)? {
                    self.pc = *target;
                    return Ok(true);
                }
            }
            Kind::End => {
                self.finish(actions);
                return Ok(false);
            }
        }
        self.pc += 1;
        Ok(true)
    }

    /// One visit of a wait. The first visit starts the limit; the wait stays
    /// at `pc` until a pattern is found or the limit passes.
    fn wait(&mut self, patterns: &[String], line: bool, now: Instant) -> bool {
        let deadline = match self.state {
            State::Waiting(deadline) => deadline,
            _ => (!self.timeout.is_zero()).then(|| now + self.timeout),
        };
        if let Some((index, end)) = find_wait(&self.buffer, patterns, line) {
            self.buffer.drain(..end);
            self.end_wait(index as i64 + 1);
            return true;
        }
        if deadline.is_some_and(|limit| now >= limit) {
            self.end_wait(0);
            return true;
        }
        self.state = State::Waiting(deadline);
        false
    }

    fn end_wait(&mut self, result: i64) {
        self.vars.insert(RESULT.to_string(), result);
        self.state = State::Ready;
        self.pc += 1;
    }

    fn pause(&mut self, value: &Expr, factor: u64, now: Instant) -> Result<bool, String> {
        let until = match self.state {
            State::Pausing(until) => until,
            _ => now + self.duration(value, factor)?,
        };
        if now >= until {
            self.state = State::Ready;
            self.pc += 1;
            return Ok(true);
        }
        self.state = State::Pausing(until);
        Ok(false)
    }

    fn duration(&self, value: &Expr, factor: u64) -> Result<Duration, String> {
        let value = u64::try_from(self.eval(value)?).map_err(|_| "the time is negative")?;
        let millis = value.checked_mul(factor).ok_or("the time is too long")?;
        Ok(Duration::from_millis(millis))
    }

    fn eval(&self, expr: &Expr) -> Result<i64, String> {
        match expr {
            Expr::Lit(value) => Ok(*value),
            Expr::Var(name) => self.var(name),
            Expr::Neg(inner) => self
                .eval(inner)?
                .checked_neg()
                .ok_or_else(|| OVERFLOW.to_string()),
            Expr::Bin(left, op, right) => arith(*op, self.eval(left)?, self.eval(right)?),
        }
    }

    fn var(&self, name: &str) -> Result<i64, String> {
        self.vars
            .get(name)
            .copied()
            .ok_or_else(|| format!("variable '{name}' has no value"))
    }

    fn test(&self, cond: &Cond) -> Result<bool, String> {
        let (a, b) = (self.eval(&cond.left)?, self.eval(&cond.right)?);
        Ok(match cond.cmp {
            Cmp::Eq => a == b,
            Cmp::Ne => a != b,
            Cmp::Lt => a < b,
            Cmp::Gt => a > b,
            Cmp::Le => a <= b,
            Cmp::Ge => a >= b,
        })
    }

    /// The text of `pieces` for the status line or a file name.
    fn shown(&self, pieces: &[Piece]) -> Result<String, String> {
        let mut text = String::new();
        for piece in pieces {
            match piece {
                Piece::Text(part) => text.push_str(part),
                Piece::Raw(byte) => text.push(char::from(*byte)),
                Piece::Var(name) => text.push_str(&self.var(name)?.to_string()),
            }
        }
        Ok(text)
    }

    fn emit_send(
        &self,
        pieces: &[Piece],
        line: bool,
        actions: &mut Vec<MacroAction>,
    ) -> Result<(), String> {
        let mut text = String::new();
        let mut raw = Vec::new();
        for piece in pieces {
            match piece {
                Piece::Text(part) => {
                    flush_raw(&mut raw, actions);
                    text.push_str(part);
                }
                Piece::Raw(byte) => {
                    flush_text(&mut text, actions);
                    raw.push(*byte);
                }
                Piece::Var(name) => {
                    let code = self.var(name)?;
                    let byte = u8::try_from(code)
                        .map_err(|_| format!("character code {code} is out of range 0 to 255"))?;
                    if byte < 0x80 {
                        flush_raw(&mut raw, actions);
                        text.push(char::from(byte));
                    } else {
                        flush_text(&mut text, actions);
                        raw.push(byte);
                    }
                }
            }
        }
        flush_raw(&mut raw, actions);
        if line {
            actions.push(MacroAction::SendLine(text));
        } else {
            flush_text(&mut text, actions);
        }
        Ok(())
    }
}

const OVERFLOW: &str = "the number is too large";

/// `a op b` in 64 bits: an error for an overflow or a division by zero,
/// never a panic.
pub(crate) fn arith(op: Arith, a: i64, b: i64) -> Result<i64, String> {
    match op {
        Arith::Add => a.checked_add(b),
        Arith::Sub => a.checked_sub(b),
        Arith::Mul => a.checked_mul(b),
        Arith::Div if b == 0 => return Err("division by zero".into()),
        Arith::Div => a.checked_div(b),
    }
    .ok_or_else(|| OVERFLOW.to_string())
}

fn flush_text(text: &mut String, actions: &mut Vec<MacroAction>) {
    if !text.is_empty() {
        actions.push(MacroAction::Send(std::mem::take(text)));
    }
}

fn flush_raw(raw: &mut Vec<u8>, actions: &mut Vec<MacroAction>) {
    if !raw.is_empty() {
        actions.push(MacroAction::SendBytes(std::mem::take(raw)));
    }
}

/// The pattern a wait found and where its text ends in `buffer`: the one
/// whose text ends first (the lower number on a tie), or for a line wait the
/// first finished line that contains one.
fn find_wait(buffer: &str, patterns: &[String], line: bool) -> Option<(usize, usize)> {
    if line {
        return find_line(buffer, patterns);
    }
    patterns
        .iter()
        .enumerate()
        .filter_map(|(index, pattern)| {
            buffer
                .find(pattern.as_str())
                .map(|at| (at + pattern.len(), index))
        })
        .min()
        .map(|(end, index)| (index, end))
}

fn find_line(buffer: &str, patterns: &[String]) -> Option<(usize, usize)> {
    let mut start = 0;
    for (end, _) in buffer.match_indices(['\r', '\n']) {
        let text = &buffer[start..end];
        if let Some(index) = patterns.iter().position(|p| text.contains(p.as_str())) {
            return Some((index, end + 1));
        }
        start = end + 1;
    }
    None
}
