//! Reads the conformance vectors that the Lean models in `formal/` write to
//! `formal/vectors/*.json` (`lake exe vectors`). The files use a small part
//! of JSON: objects, arrays, integers, booleans, null and strings without
//! escapes.

use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Json {
    Null,
    Bool(bool),
    Num(i64),
    Str(String),
    Arr(Vec<Json>),
    Obj(BTreeMap<String, Json>),
}

impl Json {
    pub(crate) fn get(&self, key: &str) -> &Json {
        match self {
            Json::Obj(map) => map
                .get(key)
                .unwrap_or_else(|| panic!("no key {key:?} in {self:?}")),
            _ => panic!("not an object: {self:?}"),
        }
    }

    pub(crate) fn arr(&self) -> &[Json] {
        match self {
            Json::Arr(items) => items,
            _ => panic!("not an array: {self:?}"),
        }
    }

    pub(crate) fn num(&self) -> i64 {
        match self {
            Json::Num(n) => *n,
            _ => panic!("not a number: {self:?}"),
        }
    }

    pub(crate) fn byte(&self) -> u8 {
        u8::try_from(self.num()).unwrap_or_else(|_| panic!("not a byte: {self:?}"))
    }

    pub(crate) fn bytes(&self) -> Vec<u8> {
        self.arr().iter().map(Json::byte).collect()
    }

    pub(crate) fn str(&self) -> &str {
        match self {
            Json::Str(s) => s,
            _ => panic!("not a string: {self:?}"),
        }
    }

    pub(crate) fn bool(&self) -> bool {
        match self {
            Json::Bool(b) => *b,
            _ => panic!("not a boolean: {self:?}"),
        }
    }

    pub(crate) fn opt(&self) -> Option<&Json> {
        match self {
            Json::Null => None,
            other => Some(other),
        }
    }
}

/// Parses `formal/vectors/<name>`.
pub(crate) fn load(name: &str) -> Json {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../formal/vectors")
        .join(name);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let mut parser = Parser {
        text: text.as_bytes(),
        at: 0,
    };
    let value = parser.value();
    parser.space();
    assert_eq!(
        parser.at,
        parser.text.len(),
        "{}: trailing data",
        path.display()
    );
    value
}

struct Parser<'a> {
    text: &'a [u8],
    at: usize,
}

impl Parser<'_> {
    fn space(&mut self) {
        while self.text.get(self.at).is_some_and(u8::is_ascii_whitespace) {
            self.at += 1;
        }
    }

    fn peek(&mut self) -> u8 {
        self.space();
        *self
            .text
            .get(self.at)
            .unwrap_or_else(|| panic!("unexpected end at {}", self.at))
    }

    fn expect(&mut self, byte: u8) {
        assert_eq!(self.peek(), byte, "at {}", self.at);
        self.at += 1;
    }

    fn literal(&mut self, word: &str, value: Json) -> Json {
        assert!(
            self.text[self.at..].starts_with(word.as_bytes()),
            "expected {word} at {}",
            self.at
        );
        self.at += word.len();
        value
    }

    fn value(&mut self) -> Json {
        match self.peek() {
            b'{' => {
                self.at += 1;
                let mut map = BTreeMap::new();
                if self.peek() == b'}' {
                    self.at += 1;
                    return Json::Obj(map);
                }
                loop {
                    let Json::Str(key) = self.value() else {
                        panic!("object key expected at {}", self.at);
                    };
                    self.expect(b':');
                    let value = self.value();
                    map.insert(key, value);
                    match self.peek() {
                        b',' => self.at += 1,
                        b'}' => {
                            self.at += 1;
                            return Json::Obj(map);
                        }
                        other => panic!("unexpected {:?} at {}", other as char, self.at),
                    }
                }
            }
            b'[' => {
                self.at += 1;
                let mut items = Vec::new();
                if self.peek() == b']' {
                    self.at += 1;
                    return Json::Arr(items);
                }
                loop {
                    items.push(self.value());
                    match self.peek() {
                        b',' => self.at += 1,
                        b']' => {
                            self.at += 1;
                            return Json::Arr(items);
                        }
                        other => panic!("unexpected {:?} at {}", other as char, self.at),
                    }
                }
            }
            b'"' => {
                self.at += 1;
                let start = self.at;
                while self.text[self.at] != b'"' {
                    assert_ne!(self.text[self.at], b'\\', "escapes are not used");
                    self.at += 1;
                }
                let text = std::str::from_utf8(&self.text[start..self.at]).expect("UTF-8");
                self.at += 1;
                Json::Str(text.to_owned())
            }
            b't' => self.literal("true", Json::Bool(true)),
            b'f' => self.literal("false", Json::Bool(false)),
            b'n' => self.literal("null", Json::Null),
            _ => {
                let start = self.at;
                if self.text[self.at] == b'-' {
                    self.at += 1;
                }
                while self.text.get(self.at).is_some_and(u8::is_ascii_digit) {
                    self.at += 1;
                }
                let digits = std::str::from_utf8(&self.text[start..self.at]).expect("UTF-8");
                Json::Num(
                    digits
                        .parse()
                        .unwrap_or_else(|_| panic!("number expected at {start}")),
                )
            }
        }
    }
}
