//! Properties of the macro language: no text makes the parser or the engine
//! panic, integer arithmetic agrees with checked `i64` arithmetic, waits
//! find what a naive search finds however the text is cut, and one `step`
//! stays within its bound.

use std::time::{Duration, Instant};

use proptest::prelude::*;

use super::*;
use crate::proptest_config::{config, split};

const VARS: [&str; 4] = ["a", "b", "c", "result"];

/// An integer expression with the overflow cases in reach.
#[derive(Debug, Clone)]
enum Ex {
    Lit(i64),
    Hex(i64),
    Var(&'static str),
    Neg(Box<Ex>),
    Bin(Box<Ex>, char, Box<Ex>),
}

impl Ex {
    fn text(&self) -> String {
        match self {
            Ex::Lit(value) => value.to_string(),
            Ex::Hex(value) => format!("${value:X}"),
            Ex::Var(name) => (*name).to_string(),
            Ex::Neg(inner) => format!("(-{})", inner.text()),
            Ex::Bin(left, op, right) => format!("({} {op} {})", left.text(), right.text()),
        }
    }

    /// The value with checked arithmetic; `Err` is an overflow or a division
    /// by zero. Every variable holds `var`.
    fn eval(&self, var: i64) -> Result<i64, ()> {
        match self {
            Ex::Lit(value) | Ex::Hex(value) => Ok(*value),
            Ex::Var(_) => Ok(var),
            Ex::Neg(inner) => inner.eval(var)?.checked_neg().ok_or(()),
            Ex::Bin(left, op, right) => {
                let (a, b) = (left.eval(var)?, right.eval(var)?);
                match op {
                    '+' => a.checked_add(b),
                    '-' => a.checked_sub(b),
                    '*' => a.checked_mul(b),
                    _ => a.checked_div(b),
                }
                .ok_or(())
            }
        }
    }
}

fn literal() -> impl Strategy<Value = i64> {
    prop_oneof![
        4 => 0i64..100,
        1 => Just(i64::MAX),
        1 => Just(i64::MAX - 1),
        1 => Just(i64::MAX / 2 + 1),
        1 => Just(3_037_000_500),
        1 => 0i64..=i64::MAX,
    ]
}

fn expr() -> impl Strategy<Value = Ex> {
    let leaf = prop_oneof![
        literal().prop_map(Ex::Lit),
        literal().prop_map(Ex::Hex),
        prop::sample::select(&VARS[..3]).prop_map(Ex::Var),
    ];
    leaf.prop_recursive(5, 40, 2, |inner| {
        prop_oneof![
            inner.clone().prop_map(|e| Ex::Neg(Box::new(e))),
            (
                inner.clone(),
                prop::sample::select(vec!['+', '-', '*', '/']),
                inner
            )
                .prop_map(|(l, op, r)| Ex::Bin(Box::new(l), op, Box::new(r))),
        ]
    })
}

fn ascii_text() -> impl Strategy<Value = String> {
    "[ -!#-&(-~]{0,12}"
}

/// A condition: two expressions and a comparison.
fn cond() -> impl Strategy<Value = String> {
    (
        expr(),
        prop::sample::select(vec!["=", "<>", "<", ">", "<=", ">="]),
        expr(),
    )
        .prop_map(|(l, cmp, r)| format!("{} {cmp} {}", l.text(), r.text()))
}

/// One line that does not open or close a block.
fn simple_line() -> impl Strategy<Value = String> {
    let var = prop::sample::select(&VARS[..3]);
    prop_oneof![
        3 => (var.clone(), expr()).prop_map(|(v, e)| format!("{v} = {}", e.text())),
        2 => ascii_text().prop_map(|t| format!("send \"{t}\"")),
        2 => ascii_text().prop_map(|t| format!("sendln '{t}'")),
        1 => Just("sendln".to_string()),
        1 => (0u16..256, var.clone(), ascii_text())
            .prop_map(|(code, v, t)| format!("send #{code} {v} \"{t}\" #{}", code / 2)),
        2 => (ascii_text(), ascii_text()).prop_map(|(a, b)| format!("wait \"{a}x\" '{b}y'")),
        1 => ascii_text().prop_map(|t| format!("waitln \"{t}z\"")),
        1 => expr().prop_map(|e| format!("timeout = {}", e.text())),
        1 => expr().prop_map(|e| format!("mtimeout = {}", e.text())),
        1 => expr().prop_map(|e| format!("pause {}", e.text())),
        1 => expr().prop_map(|e| format!("mpause {}", e.text())),
        1 => Just("flushrecv".to_string()),
        1 => Just("sendbreak".to_string()),
        1 => Just("logclose".to_string()),
        1 => (ascii_text(), var.clone()).prop_map(|(t, v)| format!("dispstr \"{t}\" {v}")),
        1 => ascii_text().prop_map(|t| format!("messagebox \"{t}\"")),
        1 => ascii_text().prop_map(|t| format!("logopen \"{t}\"")),
        1 => (0..3).prop_map(|n| format!("goto l{n}")),
        1 => (cond(), 0..3).prop_map(|(c, n)| format!("if {c} goto l{n}")),
        1 => Just("; just a comment".to_string()),
        1 => Just("end".to_string()),
    ]
}

/// A statement list with `if ... then / else / endif` blocks nested a few
/// levels deep, flattened to lines.
fn block() -> impl Strategy<Value = Vec<String>> {
    let lines = prop::collection::vec(simple_line(), 0..4);
    lines.prop_recursive(3, 30, 4, |inner| {
        (
            prop::collection::vec(simple_line(), 0..3),
            cond(),
            inner.clone(),
            prop::option::of(inner),
        )
            .prop_map(|(mut before, c, then, otherwise)| {
                before.push(format!("if {c} then"));
                before.extend(then);
                if let Some(otherwise) = otherwise {
                    before.push("else".to_string());
                    before.extend(otherwise);
                }
                before.push("endif".to_string());
                before
            })
    })
}

/// A script that parses: the variables start with a value and the three
/// labels exist.
fn script() -> impl Strategy<Value = String> {
    (
        block(),
        prop::array::uniform3(any::<prop::sample::Index>()),
        0i64..5,
    )
        .prop_map(|(body, label_at, seed)| {
            let mut lines = vec![
                format!("a = {seed}"),
                "b = 9223372036854775807".to_string(),
                "c = $7FFFFFFFFFFFFFFE".to_string(),
            ];
            lines.extend(body);
            for (n, at) in label_at.iter().enumerate() {
                lines.insert(3 + at.index(lines.len() - 2), format!(":l{n}"));
            }
            let mut text = lines.join("\n");
            text.push('\n');
            text
        })
}

fn line_count(script: &str) -> usize {
    script.lines().count()
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn the_parser_never_panics_on_any_text(text in "\\PC{0,300}") {
        if let Ok(mut engine) = MacroEngine::parse(&text) {
            engine.step(Instant::now(), "x");
        }
    }

    #[test]
    fn the_parser_never_panics_on_script_like_text(
        text in "[a-z_#$0-9 \"'()+*/<>=:;\n-]{0,300}",
    ) {
        if let Ok(mut engine) = MacroEngine::parse(&text) {
            engine.step(Instant::now(), "x");
        }
    }

    /// Deeply nested and very long expressions are refused or evaluated, not
    /// a stack overflow or a panic.
    #[test]
    fn deep_and_long_expressions_never_panic(
        open in prop::sample::select(vec!["(", "-", "(-", "- ("]),
        depth in 0usize..700,
        closes in 0usize..700,
        op in prop::sample::select(vec!["+", "*", "/", "-"]),
        chain in 0usize..700,
    ) {
        let text = format!(
            "a = {}1{}{}\ndispstr a\n",
            open.repeat(depth),
            ")".repeat(closes),
            format!(" {op} 1").repeat(chain)
        );
        if let Ok(mut engine) = MacroEngine::parse(&text) {
            engine.step(Instant::now(), "");
        }
    }

    #[test]
    fn a_parse_error_names_a_line_of_the_script(
        mut lines in prop::collection::vec(simple_line(), 1..6),
        junk in "[a-z]{1,8} [^a-z\n]{0,8}",
        at in any::<prop::sample::Index>(),
    ) {
        let at = at.index(lines.len() + 1);
        lines.insert(at, junk);
        let text = lines.join("\n");
        if let Err(error) = MacroEngine::parse(&text) {
            prop_assert!((1..=line_count(&text)).contains(&error.line), "{error}");
        }
    }

    /// A generated script parses, and running it follows the rules of the
    /// engine: one `Finished` or `Failed` ends it for good, nothing comes
    /// after, and every action is well formed.
    #[test]
    fn running_a_script_never_panics_and_ends_once(
        script in script(),
        steps in prop::collection::vec(("[a-z ]{0,12}", 0u64..5_000), 1..12),
    ) {
        let mut engine = MacroEngine::parse(&script).expect("the generator makes valid scripts");
        let start = Instant::now();
        let lines = line_count(&script);
        let mut now = start;
        let mut ended = false;
        for (received, advance) in steps {
            now += Duration::from_millis(advance);
            let actions = engine.step(now, &received);
            if ended {
                prop_assert!(actions.is_empty(), "actions after the end: {actions:?}");
            }
            for (at, action) in actions.iter().enumerate() {
                let last = at + 1 == actions.len();
                match action {
                    MacroAction::Finished => prop_assert!(last && !ended),
                    MacroAction::Failed(message) => {
                        prop_assert!(last && !ended);
                        let number = message
                            .strip_prefix("line ")
                            .and_then(|rest| rest.split(':').next())
                            .and_then(|number| number.parse::<usize>().ok());
                        prop_assert!(
                            number.is_some_and(|n| (1..=lines).contains(&n)),
                            "{message:?} in {lines} lines"
                        );
                    }
                    MacroAction::SendBytes(bytes) => {
                        prop_assert!(!bytes.is_empty() && bytes.iter().all(|b| *b >= 0x80));
                    }
                    MacroAction::Send(text) => prop_assert!(!text.is_empty()),
                    MacroAction::LogOpen(path) => prop_assert!(!path.as_os_str().is_empty()),
                    _ => {}
                }
            }
            ended |= actions
                .iter()
                .any(|a| matches!(a, MacroAction::Finished | MacroAction::Failed(_)));
            prop_assert_eq!(engine.is_finished(), ended);
        }
    }

    /// Integer arithmetic is `i64` with checked operations: the value, or a
    /// failure on overflow and on division by zero, never a panic or a wrap.
    #[test]
    fn arithmetic_agrees_with_checked_i64(
        e in expr(),
        value in prop_oneof![literal(), Just(0), Just(1), Just(-1), Just(i64::MIN + 1)],
    ) {
        // Every variable holds `value`; `c` is then set to the expression.
        let script = format!("a = {value}\nb = a\nc = a\nc = {}\ndispstr c\n", e.text());
        let mut engine = MacroEngine::parse(&script).expect("valid script");
        let actions = engine.step(Instant::now(), "");
        match e.eval(value) {
            Ok(expected) => prop_assert_eq!(
                actions,
                vec![MacroAction::Message(expected.to_string()), MacroAction::Finished],
                "{}", script
            ),
            Err(()) => {
                prop_assert!(
                    matches!(actions.as_slice(), [MacroAction::Failed(m)] if m.starts_with("line 4:")),
                    "{actions:?} for {script}"
                );
            }
        }
    }

    /// `wait` finds the pattern whose text ends first (the lower number on a
    /// tie) in the received text, however that text is cut into chunks.
    #[test]
    fn wait_agrees_with_a_naive_search(
        patterns in prop::collection::vec("[ab]{1,3}", 1..4),
        text in "[ab]{0,24}",
        cuts in prop::collection::vec(any::<usize>(), 0..6),
    ) {
        let list: Vec<String> = patterns.iter().map(|p| format!("\"{p}\"")).collect();
        let script = format!("wait {}\ndispstr result\n", list.join(" "));
        let mut engine = MacroEngine::parse(&script).unwrap();
        let bytes = text.as_bytes();
        let mut actions = Vec::new();
        let now = Instant::now();
        for chunk in split(bytes, &cuts) {
            actions.extend(engine.step(now, std::str::from_utf8(chunk).unwrap()));
        }
        actions.extend(engine.step(now, ""));
        let expected = (1..=text.len()).find_map(|end| {
            patterns
                .iter()
                .position(|p| text[..end].ends_with(p.as_str()))
                .map(|index| index + 1)
        });
        match expected {
            Some(index) => prop_assert_eq!(
                actions,
                vec![MacroAction::Message(index.to_string()), MacroAction::Finished]
            ),
            None => prop_assert!(actions.is_empty(), "{actions:?}"),
        }
    }

    /// A wait with a limit gives up exactly when the limit has passed.
    #[test]
    fn a_wait_times_out_at_its_limit(limit in 1u64..5_000, early in 0u64..5_000) {
        let script = format!("mtimeout = {limit}\nwait \"never\"\ndispstr result\n");
        let mut engine = MacroEngine::parse(&script).unwrap();
        let start = Instant::now();
        prop_assert!(engine.step(start, "").is_empty());
        let before = Duration::from_millis(early % limit);
        prop_assert!(engine.step(start + before, "nev").is_empty());
        prop_assert!(!engine.is_finished());
        let actions = engine.step(start + Duration::from_millis(limit), "");
        prop_assert_eq!(
            actions,
            vec![MacroAction::Message("0".into()), MacroAction::Finished]
        );
    }

    /// A script that never waits runs `MAX_STEPS` operations per call and
    /// carries on at the next call.
    #[test]
    fn one_step_runs_at_most_max_steps_operations(shown in 0usize..6, calls in 1usize..4) {
        let mut script = String::from(":top\n");
        for _ in 0..shown {
            script.push_str("dispstr \"x\"\n");
        }
        script.push_str("goto top\n");
        let mut engine = MacroEngine::parse(&script).unwrap();
        let now = Instant::now();
        let cycle = shown + 1;
        let mut ran = 0;
        for _ in 0..calls {
            let actions = engine.step(now, "");
            // The shown messages among the next MAX_STEPS operations.
            let expected = (ran..ran + MAX_STEPS).filter(|op| op % cycle < shown).count();
            prop_assert_eq!(actions.len(), expected);
            prop_assert!(actions.iter().all(|a| matches!(a, MacroAction::Message(_))));
            prop_assert!(!engine.is_finished());
            ran += MAX_STEPS;
        }
    }
}
