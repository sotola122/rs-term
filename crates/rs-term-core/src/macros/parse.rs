//! The script text as operations: tokens, expressions and the jumps that
//! labels, `goto` and `if` blocks become.

use std::collections::HashMap;

use super::{Arith, Cmp, Cond, Expr, Kind, MacroError, Op, Piece};

/// Names that are commands and cannot be variables.
const RESERVED: &[&str] = &[
    "send",
    "sendln",
    "sendbreak",
    "wait",
    "waitln",
    "pause",
    "mpause",
    "logopen",
    "logclose",
    "dispstr",
    "messagebox",
    "flushrecv",
    "goto",
    "if",
    "else",
    "endif",
    "end",
];

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Str(String),
    /// `#13`, `#$0D`.
    Char(i64),
    Int(i64),
    /// A name, lowercased.
    Word(String),
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
    Plus,
    Minus,
    Star,
    Slash,
    Open,
    Close,
}

#[derive(Debug, Clone, PartialEq)]
struct Tok {
    token: Token,
    /// No white space between this token and the one before it.
    glued: bool,
}

pub(super) fn program(source: &str) -> Result<Vec<Op>, MacroError> {
    let mut parser = Parser::default();
    for (index, text) in source.lines().enumerate() {
        let line = index + 1;
        parser
            .line(text, line)
            .map_err(|message| MacroError { line, message })?;
    }
    parser.finish()
}

#[derive(Default)]
struct Parser {
    ops: Vec<Op>,
    labels: HashMap<String, usize>,
    /// `goto`s and `if ... goto`s waiting for their label: the operation, the
    /// label and the line.
    gotos: Vec<(usize, String, usize)>,
    blocks: Vec<Block>,
}

/// An open `if ... then`.
struct Block {
    line: usize,
    /// The jump that skips the block when the condition is false, or after
    /// `else` the jump that skips the `else` part: its target is set at the
    /// next `else` or `endif`.
    pending: usize,
    has_else: bool,
}

impl Parser {
    fn push(&mut self, kind: Kind, line: usize) -> usize {
        self.ops.push(Op { kind, line });
        self.ops.len() - 1
    }

    fn set_target(&mut self, index: usize, target: usize) {
        if let Kind::Jump(slot) | Kind::JumpIf(_, slot) | Kind::JumpUnless(_, slot) =
            &mut self.ops[index].kind
        {
            *slot = target;
        }
    }

    fn line(&mut self, text: &str, line: usize) -> Result<(), String> {
        if let Some(rest) = text.trim_start().strip_prefix(':') {
            return self.label(rest);
        }
        let tokens = tokenize(text)?;
        let Some(first) = tokens.first() else {
            return Ok(());
        };
        let Token::Word(name) = &first.token else {
            return Err("a line must start with a command or a variable".into());
        };
        let rest = &tokens[1..];
        if rest.first().is_some_and(|tok| tok.token == Token::Eq) {
            return self.assign(name, &rest[1..], line);
        }
        self.command(name, rest, line)
    }

    fn label(&mut self, text: &str) -> Result<(), String> {
        let tokens = tokenize(text)?;
        let [Tok {
            token: Token::Word(name),
            ..
        }] = tokens.as_slice()
        else {
            return Err("a label is a name after ':'".into());
        };
        if self.labels.insert(name.clone(), self.ops.len()).is_some() {
            return Err(format!("label '{name}' is defined twice"));
        }
        Ok(())
    }

    fn assign(&mut self, name: &str, value: &[Tok], line: usize) -> Result<(), String> {
        let value = expression(value)?;
        let kind = match name {
            "timeout" => Kind::Timeout(value, 1000),
            "mtimeout" => Kind::Timeout(value, 1),
            _ if RESERVED.contains(&name) => {
                return Err(format!("'{name}' is a command, not a variable"))
            }
            _ => Kind::Set(name.to_string(), value),
        };
        self.push(kind, line);
        Ok(())
    }

    fn command(&mut self, name: &str, args: &[Tok], line: usize) -> Result<(), String> {
        let kind = match name {
            "send" => Kind::Send {
                pieces: pieces(args, true)?,
                line: false,
            },
            "sendln" => Kind::Send {
                pieces: pieces(args, false)?,
                line: true,
            },
            "sendbreak" => no_args(name, args, Kind::Break)?,
            "wait" | "waitln" => Kind::Wait {
                patterns: patterns(args)?,
                line: name == "waitln",
            },
            "pause" => Kind::Pause(expression(args)?, 1000),
            "mpause" => Kind::Pause(expression(args)?, 1),
            "logopen" => Kind::LogOpen(pieces(args, true)?),
            "logclose" => no_args(name, args, Kind::LogClose)?,
            "dispstr" | "messagebox" => Kind::Message(pieces(args, true)?),
            "flushrecv" => no_args(name, args, Kind::FlushRecv)?,
            "end" => no_args(name, args, Kind::End)?,
            "goto" => {
                let label = label_name(args)?;
                let index = self.push(Kind::Jump(0), line);
                self.gotos.push((index, label, line));
                return Ok(());
            }
            "if" => return self.start_if(args, line),
            "else" => return self.start_else(args, line),
            "endif" => return self.end_if(args),
            "timeout" | "mtimeout" => return Err(format!("write '{name} = <number>'")),
            _ => return Err(format!("unknown command '{name}'")),
        };
        self.push(kind, line);
        Ok(())
    }

    fn start_if(&mut self, args: &[Tok], line: usize) -> Result<(), String> {
        if args.last().is_some_and(|tok| tok.token == word("then")) {
            let cond = condition(&args[..args.len() - 1])?;
            let index = self.push(Kind::JumpUnless(cond, 0), line);
            self.blocks.push(Block {
                line,
                pending: index,
                has_else: false,
            });
            return Ok(());
        }
        let Some(at) = args.iter().position(|tok| tok.token == word("goto")) else {
            return Err("expected 'then' or 'goto' after the condition".into());
        };
        let cond = condition(&args[..at])?;
        let label = label_name(&args[at + 1..])?;
        let index = self.push(Kind::JumpIf(cond, 0), line);
        self.gotos.push((index, label, line));
        Ok(())
    }

    fn start_else(&mut self, args: &[Tok], line: usize) -> Result<(), String> {
        no_args("else", args, Kind::End)?;
        let index = self.ops.len();
        let Some(block) = self.blocks.last_mut() else {
            return Err("'else' without 'if'".into());
        };
        if block.has_else {
            return Err("'if' has two 'else'".into());
        }
        let skipped = std::mem::replace(&mut block.pending, index);
        block.has_else = true;
        self.push(Kind::Jump(0), line);
        self.set_target(skipped, index + 1);
        Ok(())
    }

    fn end_if(&mut self, args: &[Tok]) -> Result<(), String> {
        no_args("endif", args, Kind::End)?;
        let Some(block) = self.blocks.pop() else {
            return Err("'endif' without 'if'".into());
        };
        self.set_target(block.pending, self.ops.len());
        Ok(())
    }

    fn finish(mut self) -> Result<Vec<Op>, MacroError> {
        if let Some(block) = self.blocks.last() {
            return Err(MacroError {
                line: block.line,
                message: "'if' has no 'endif'".into(),
            });
        }
        for (index, label, line) in std::mem::take(&mut self.gotos) {
            let Some(&target) = self.labels.get(&label) else {
                return Err(MacroError {
                    line,
                    message: format!("unknown label '{label}'"),
                });
            };
            self.set_target(index, target);
        }
        Ok(self.ops)
    }
}

fn word(name: &str) -> Token {
    Token::Word(name.to_string())
}

/// `kind` when the command takes no arguments.
fn no_args(name: &str, args: &[Tok], kind: Kind) -> Result<Kind, String> {
    if args.is_empty() {
        Ok(kind)
    } else {
        Err(format!("'{name}' takes no arguments"))
    }
}

fn label_name(args: &[Tok]) -> Result<String, String> {
    match args {
        [Tok {
            token: Token::Word(name),
            ..
        }] => Ok(name.clone()),
        _ => Err("expected one label name".into()),
    }
}

/// The text arguments of `send` and the like. Strings, character codes and
/// integer variables are joined in order. `required` is false for `sendln`,
/// which may send just the newline.
fn pieces(args: &[Tok], required: bool) -> Result<Vec<Piece>, String> {
    if required && args.is_empty() {
        return Err("a text is missing".into());
    }
    let mut out: Vec<Piece> = Vec::new();
    for tok in args {
        match &tok.token {
            Token::Str(text) => push_text(&mut out, text),
            Token::Char(code) | Token::Int(code) => match char_code(*code)? {
                byte @ 0x80..=0xFF => out.push(Piece::Raw(byte)),
                byte => push_text(&mut out, &char::from(byte).to_string()),
            },
            Token::Word(name) => out.push(Piece::Var(name.clone())),
            _ => return Err("expected a string, a character code or a variable".into()),
        }
    }
    Ok(out)
}

fn push_text(out: &mut Vec<Piece>, text: &str) {
    match out.last_mut() {
        Some(Piece::Text(last)) => last.push_str(text),
        _ => out.push(Piece::Text(text.to_string())),
    }
}

fn char_code(code: i64) -> Result<u8, String> {
    u8::try_from(code).map_err(|_| format!("character code {code} is out of range 0 to 255"))
}

/// The strings of `wait`. Strings and character codes written without a
/// space between them are one string; a space starts the next one.
fn patterns(args: &[Tok]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for tok in args {
        let text = match &tok.token {
            Token::Str(text) => text.clone(),
            Token::Char(code) => char::from(char_code(*code)?).to_string(),
            _ => return Err("expected a string or a character code".into()),
        };
        match out.last_mut() {
            Some(last) if tok.glued => last.push_str(&text),
            _ => out.push(text),
        }
    }
    if out.is_empty() || out.iter().any(String::is_empty) {
        return Err("expected a string that is not empty".into());
    }
    Ok(out)
}

/// `a`, or `a <op> b` with `=`, `<>`, `<`, `>`, `<=`, `>=`; a bare value is
/// true when it is not zero.
fn condition(tokens: &[Tok]) -> Result<Cond, String> {
    let mut depth = 0usize;
    for (at, tok) in tokens.iter().enumerate() {
        let cmp = match tok.token {
            Token::Open => {
                depth += 1;
                continue;
            }
            Token::Close => {
                depth = depth.saturating_sub(1);
                continue;
            }
            Token::Eq => Cmp::Eq,
            Token::Ne => Cmp::Ne,
            Token::Lt => Cmp::Lt,
            Token::Gt => Cmp::Gt,
            Token::Le => Cmp::Le,
            Token::Ge => Cmp::Ge,
            _ => continue,
        };
        if depth == 0 {
            return Ok(Cond {
                left: expression(&tokens[..at])?,
                cmp,
                right: expression(&tokens[at + 1..])?,
            });
        }
    }
    Ok(Cond {
        left: expression(tokens)?,
        cmp: Cmp::Ne,
        right: Expr::Lit(0),
    })
}

/// Deepest nesting of parentheses and unary minus in one expression.
const MAX_EXPR_DEPTH: usize = 64;
/// Most tokens in one expression. The tree it becomes is no deeper than this,
/// so evaluating and dropping it stay within the stack.
const MAX_EXPR_TOKENS: usize = 512;

fn expression(tokens: &[Tok]) -> Result<Expr, String> {
    if tokens.is_empty() {
        return Err("a value is missing".into());
    }
    if tokens.len() > MAX_EXPR_TOKENS {
        return Err(format!(
            "a value is too long (more than {MAX_EXPR_TOKENS} tokens)"
        ));
    }
    let mut parser = ExprParser {
        tokens,
        at: 0,
        depth: 0,
    };
    let expr = parser.sum()?;
    match tokens.get(parser.at) {
        None => Ok(expr),
        Some(_) => Err("unexpected text after the value".into()),
    }
}

struct ExprParser<'a> {
    tokens: &'a [Tok],
    at: usize,
    depth: usize,
}

impl ExprParser<'_> {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at).map(|tok| &tok.token)
    }

    fn sum(&mut self) -> Result<Expr, String> {
        let mut left = self.product()?;
        loop {
            let op = match self.peek() {
                Some(Token::Plus) => Arith::Add,
                Some(Token::Minus) => Arith::Sub,
                _ => return Ok(left),
            };
            self.at += 1;
            left = Expr::Bin(Box::new(left), op, Box::new(self.product()?));
        }
    }

    fn product(&mut self) -> Result<Expr, String> {
        let mut left = self.factor()?;
        loop {
            let op = match self.peek() {
                Some(Token::Star) => Arith::Mul,
                Some(Token::Slash) => Arith::Div,
                _ => return Ok(left),
            };
            self.at += 1;
            left = Expr::Bin(Box::new(left), op, Box::new(self.factor()?));
        }
    }

    fn factor(&mut self) -> Result<Expr, String> {
        let token = self.peek().cloned();
        self.at += 1;
        match token {
            Some(Token::Int(value) | Token::Char(value)) => Ok(Expr::Lit(value)),
            Some(Token::Word(name)) => Ok(Expr::Var(name)),
            Some(Token::Minus) => {
                self.descend()?;
                let inner = self.factor()?;
                self.depth -= 1;
                Ok(Expr::Neg(Box::new(inner)))
            }
            Some(Token::Open) => {
                self.descend()?;
                let inner = self.sum()?;
                if self.peek() != Some(&Token::Close) {
                    return Err("')' is missing".into());
                }
                self.at += 1;
                self.depth -= 1;
                Ok(inner)
            }
            _ => Err("expected a number or a variable".into()),
        }
    }

    fn descend(&mut self) -> Result<(), String> {
        if self.depth >= MAX_EXPR_DEPTH {
            return Err(format!(
                "a value is nested too deeply (more than {MAX_EXPR_DEPTH} levels)"
            ));
        }
        self.depth += 1;
        Ok(())
    }
}

fn tokenize(text: &str) -> Result<Vec<Tok>, String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut at = 0;
    let mut glued = false;
    while at < chars.len() {
        let ch = chars[at];
        if ch.is_whitespace() {
            at += 1;
            glued = false;
            continue;
        }
        if ch == ';' {
            break;
        }
        let (token, next) = match ch {
            '\'' | '"' => string(&chars, at)?,
            '#' => char_code_token(&chars, at)?,
            '$' | '0'..='9' => {
                let (value, next) = number(&chars, at)?;
                (Token::Int(value), next)
            }
            _ if ch.is_alphabetic() || ch == '_' => name(&chars, at),
            _ => symbol(&chars, at)?,
        };
        out.push(Tok { token, glued });
        at = next;
        glued = true;
    }
    Ok(out)
}

fn string(chars: &[char], at: usize) -> Result<(Token, usize), String> {
    let quote = chars[at];
    let body = &chars[at + 1..];
    match body.iter().position(|&ch| ch == quote) {
        Some(len) => Ok((Token::Str(body[..len].iter().collect()), at + len + 2)),
        None => Err("a string is not closed".into()),
    }
}

fn char_code_token(chars: &[char], at: usize) -> Result<(Token, usize), String> {
    match chars.get(at + 1) {
        Some('$' | '0'..='9') => {
            let (value, next) = number(chars, at + 1)?;
            Ok((Token::Char(value), next))
        }
        _ => Err("'#' needs a character code".into()),
    }
}

/// A decimal number, or `$` and hexadecimal digits.
fn number(chars: &[char], at: usize) -> Result<(i64, usize), String> {
    let hex = chars[at] == '$';
    let start = if hex { at + 1 } else { at };
    let radix = if hex { 16 } else { 10 };
    let len = chars[start..]
        .iter()
        .take_while(|ch| ch.is_digit(radix))
        .count();
    let end = start + len;
    if len == 0
        || chars
            .get(end)
            .is_some_and(|ch| ch.is_alphanumeric() || *ch == '_')
    {
        return Err("a number is not valid".into());
    }
    let digits: String = chars[start..end].iter().collect();
    let value = i64::from_str_radix(&digits, radix).map_err(|_| "a number is too large")?;
    Ok((value, end))
}

fn name(chars: &[char], at: usize) -> (Token, usize) {
    let len = chars[at..]
        .iter()
        .take_while(|ch| ch.is_alphanumeric() || **ch == '_')
        .count();
    let text: String = chars[at..at + len].iter().collect();
    (Token::Word(text.to_lowercase()), at + len)
}

fn symbol(chars: &[char], at: usize) -> Result<(Token, usize), String> {
    let next = chars.get(at + 1).copied();
    let (token, len) = match (chars[at], next) {
        ('=', Some('=')) => (Token::Eq, 2),
        ('=', _) => (Token::Eq, 1),
        ('<', Some('>')) => (Token::Ne, 2),
        ('<', Some('=')) => (Token::Le, 2),
        ('<', _) => (Token::Lt, 1),
        ('>', Some('=')) => (Token::Ge, 2),
        ('>', _) => (Token::Gt, 1),
        ('+', _) => (Token::Plus, 1),
        ('-', _) => (Token::Minus, 1),
        ('*', _) => (Token::Star, 1),
        ('/', _) => (Token::Slash, 1),
        ('(', _) => (Token::Open, 1),
        (')', _) => (Token::Close, 1),
        (ch, _) => return Err(format!("unexpected character '{ch}'")),
    };
    Ok((token, at + len))
}
