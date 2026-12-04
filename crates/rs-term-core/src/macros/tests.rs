use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::{MacroAction, MacroEngine};

fn engine(source: &str) -> MacroEngine {
    MacroEngine::parse(source).expect("the script parses")
}

fn error(source: &str) -> (usize, String) {
    let error = MacroEngine::parse(source).expect_err("the script does not parse");
    (error.line, error.message)
}

/// Runs `source` to its end at one instant with nothing received.
fn run(source: &str) -> Vec<MacroAction> {
    engine(source).step(Instant::now(), "")
}

fn send(text: &str) -> MacroAction {
    MacroAction::Send(text.into())
}

fn line(text: &str) -> MacroAction {
    MacroAction::SendLine(text.into())
}

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

#[test]
fn strings_and_character_codes_are_joined() {
    let actions = run("send 'AT' #13\nsend \"it's\" #$0D #$41 'x'\nsend 'a;b' ; a comment");
    assert_eq!(
        actions,
        [
            send("AT\r"),
            send("it's\rAx"),
            send("a;b"),
            MacroAction::Finished
        ]
    );
}

#[test]
fn codes_from_128_are_raw_bytes_in_order() {
    let actions = run("send 'a' #200 #$FF 'b'\nsendln #233");
    assert_eq!(
        actions,
        [
            send("a"),
            MacroAction::SendBytes(vec![200, 255]),
            send("b"),
            MacroAction::SendBytes(vec![233]),
            line(""),
            MacroAction::Finished,
        ]
    );
}

#[test]
fn commands_and_names_ignore_case() {
    let actions = run("SendLn 'x'\nN = 1\nIF n = 1 THEN\nSENDBREAK\nEndIf\nEND\nsend 'never'");
    assert_eq!(
        actions,
        [line("x"), MacroAction::Break, MacroAction::Finished]
    );
}

#[test]
fn variables_send_as_character_codes_and_show_as_numbers() {
    let actions = run("c = 65\nsend c 'B'\ndispstr 'c=' c #33");
    assert_eq!(
        actions,
        [
            send("AB"),
            MacroAction::Message("c=65!".into()),
            MacroAction::Finished
        ]
    );
}

#[test]
fn log_and_message_actions() {
    let actions = run("logopen 'a' '.log'\nlogclose\nmessagebox 'hi'");
    assert_eq!(
        actions,
        [
            MacroAction::LogOpen(PathBuf::from("a.log")),
            MacroAction::LogClose,
            MacroAction::Message("hi".into()),
            MacroAction::Finished,
        ]
    );
}

#[test]
fn parse_errors_name_the_line() {
    assert_eq!(
        error("send 'a'\nfoo 1"),
        (2, "unknown command 'foo'".into())
    );
    assert_eq!(error("\n\nsend 'abc"), (3, "a string is not closed".into()));
    assert_eq!(error("goto nowhere"), (1, "unknown label 'nowhere'".into()));
    assert_eq!(
        error(":a\nsend 'x'\n:A"),
        (3, "label 'a' is defined twice".into())
    );
    assert_eq!(error("send"), (1, "a text is missing".into()));
    assert_eq!(error("x = "), (1, "a value is missing".into()));
    assert_eq!(
        error("x = 1 2"),
        (1, "unexpected text after the value".into())
    );
    assert_eq!(error("x = (1"), (1, "')' is missing".into()));
    assert_eq!(error("x = 12ab"), (1, "a number is not valid".into()));
    assert_eq!(
        error("send #256"),
        (1, "character code 256 is out of range 0 to 255".into())
    );
    assert_eq!(
        error("wait ''"),
        (1, "expected a string that is not empty".into())
    );
    assert_eq!(
        error("wait 5"),
        (1, "expected a string or a character code".into())
    );
    assert_eq!(
        error("send = 1"),
        (1, "'send' is a command, not a variable".into())
    );
    assert_eq!(error("timeout 5"), (1, "write 'timeout = <number>'".into()));
    assert_eq!(
        error("sendbreak 1"),
        (1, "'sendbreak' takes no arguments".into())
    );
    assert_eq!(error("send 'a' @"), (1, "unexpected character '@'".into()));
}

#[test]
fn deep_or_long_expressions_are_parse_errors() {
    let parens = format!("send 'a'\nx = {}1{}", "(".repeat(100), ")".repeat(100));
    let (line, message) = error(&parens);
    assert_eq!(line, 2);
    assert!(message.contains("nested too deeply"), "{message}");

    let minus = format!("x = {}1", "-".repeat(100));
    assert_eq!(error(&minus).0, 1);
    assert!(error(&minus).1.contains("nested too deeply"));

    // Far past anything a stack could take: still an error, not a crash.
    let huge = format!("x = {}1{}", "(".repeat(1_000_000), ")".repeat(1_000_000));
    assert!(error(&huge).1.contains("too long"));
    let huge = format!("x = {}1", "-".repeat(1_000_000));
    assert!(error(&huge).1.contains("too long"));

    let chain = format!("\nx = 1{}", "+1".repeat(100_000));
    let (line, message) = error(&chain);
    assert_eq!(line, 2);
    assert!(message.contains("too long"), "{message}");

    let cond = format!("if 1{} = 1 then\nendif", "+1".repeat(100_000));
    assert_eq!(error(&cond).0, 1);
    assert!(error(&cond).1.contains("too long"));

    // Moderate nesting is still fine.
    let ok = format!("x = {}7{}\nsend 'a'", "(".repeat(60), ")".repeat(60));
    assert_eq!(run(&ok).len(), 2);
}

#[test]
fn block_errors_name_the_line() {
    assert_eq!(error("else"), (1, "'else' without 'if'".into()));
    assert_eq!(error("endif"), (1, "'endif' without 'if'".into()));
    assert_eq!(
        error("send 'a'\nif 1 = 1 then\nsend 'b'"),
        (2, "'if' has no 'endif'".into())
    );
    assert_eq!(
        error("if 1 then\nelse\nelse\nendif"),
        (3, "'if' has two 'else'".into())
    );
    assert_eq!(
        error("if 1 = 1"),
        (1, "expected 'then' or 'goto' after the condition".into())
    );
}

#[test]
fn wait_gives_the_index_of_the_first_match() {
    let t0 = Instant::now();
    let mut e = engine("wait 'login:' 'Username:'\ndispstr result");
    assert_eq!(e.step(t0, "boot..."), []);
    assert_eq!(
        e.step(t0, "\r\nUsername: "),
        [MacroAction::Message("2".into()), MacroAction::Finished]
    );
}

#[test]
fn wait_takes_the_pattern_that_ends_first() {
    let t0 = Instant::now();
    let mut e = engine("wait 'abc' 'b'\ndispstr result");
    assert_eq!(
        e.step(t0, "xabc"),
        [MacroAction::Message("2".into()), MacroAction::Finished]
    );
    // Both end at the same place: the lower number wins.
    let mut e = engine("wait 'b' 'ab'\ndispstr result");
    assert_eq!(
        e.step(t0, "xab"),
        [MacroAction::Message("1".into()), MacroAction::Finished]
    );
}

#[test]
fn a_wait_uses_the_text_it_matched_only_once() {
    let t0 = Instant::now();
    let mut e = engine("wait 'ok'\nsend '1'\nwait 'ok'\nsend '2'");
    assert_eq!(e.step(t0, "ok"), [send("1")]);
    assert_eq!(e.step(t0, " ok"), [send("2"), MacroAction::Finished]);
}

#[test]
fn text_received_between_waits_is_kept() {
    let t0 = Instant::now();
    let mut e = engine("wait 'a'\nwait 'b'\nsend 'done'");
    assert_eq!(e.step(t0, "a b"), [send("done"), MacroAction::Finished]);
}

#[test]
fn flushrecv_drops_the_unused_text() {
    let t0 = Instant::now();
    let mut e = engine("wait 'a'\nflushrecv\nwait 'b'\nsend 'done'");
    assert_eq!(e.step(t0, "a b"), []);
    assert_eq!(e.step(t0, "b"), [send("done"), MacroAction::Finished]);
}

#[test]
fn wait_times_out_with_result_zero() {
    let t0 = Instant::now();
    let mut e = engine("timeout = 3\nwait 'x'\nif result = 0 then\nsend 'late'\nendif");
    assert_eq!(e.step(t0, ""), []);
    assert_eq!(e.step(t0 + secs(2), ""), []);
    assert_eq!(
        e.step(t0 + secs(3), ""),
        [send("late"), MacroAction::Finished]
    );
}

#[test]
fn a_match_beats_the_timeout() {
    let t0 = Instant::now();
    let mut e = engine("timeout = 1\nwait 'x'\nsend result");
    assert_eq!(e.step(t0, ""), []);
    // Both text and time arrive in one call: the text counts.
    assert_eq!(
        e.step(t0 + secs(5), "x"),
        [send("\u{1}"), MacroAction::Finished]
    );
}

#[test]
fn mtimeout_is_in_milliseconds_and_zero_waits_forever() {
    let t0 = Instant::now();
    let mut e = engine("mtimeout = 250\nwait 'x'\nsend 't'");
    assert_eq!(e.step(t0, ""), []);
    assert_eq!(e.step(t0 + Duration::from_millis(249), ""), []);
    assert_eq!(
        e.step(t0 + Duration::from_millis(250), ""),
        [send("t"), MacroAction::Finished]
    );

    let mut e = engine("timeout = 0\nwait 'x'\nsend 't'");
    assert_eq!(e.step(t0, ""), []);
    assert_eq!(e.step(t0 + secs(100_000), ""), []);
    assert_eq!(
        e.step(t0 + secs(100_001), "x"),
        [send("t"), MacroAction::Finished]
    );
}

#[test]
fn the_wait_limit_starts_when_the_wait_does() {
    let t0 = Instant::now();
    let mut e = engine("timeout = 2\npause 5\nwait 'x'\nsend 'go'");
    assert_eq!(e.step(t0, ""), []);
    // The pause ends at +5; the wait starts then and lasts until +7.
    assert_eq!(e.step(t0 + secs(5), ""), []);
    assert_eq!(e.step(t0 + secs(6), ""), []);
    assert_eq!(
        e.step(t0 + secs(7), ""),
        [send("go"), MacroAction::Finished]
    );
}

#[test]
fn waitln_needs_a_finished_line() {
    let t0 = Instant::now();
    let mut e = engine("waitln 'ready' 'error'\nsend '!'");
    assert_eq!(e.step(t0, "noise\r\nsystem ready"), []);
    assert_eq!(e.step(t0, "\r\n"), [send("!"), MacroAction::Finished]);
}

#[test]
fn waitln_reports_the_matching_pattern() {
    let t0 = Instant::now();
    let mut e = engine("waitln 'ok' 'fail'\nif result = 2 then\nsend 'failed'\nendif");
    assert_eq!(
        e.step(t0, "step fail\n"),
        [send("failed"), MacroAction::Finished]
    );
}

#[test]
fn a_long_receive_is_bounded_and_still_matches_the_end() {
    let t0 = Instant::now();
    let mut e = engine("wait 'é!'\nsend 'hit'");
    let noise = "é".repeat(100_000);
    assert_eq!(e.step(t0, &noise), []);
    assert_eq!(e.step(t0, "é!"), [send("hit"), MacroAction::Finished]);
}

#[test]
fn pause_follows_the_clock() {
    let t0 = Instant::now();
    let mut e = engine("send 'a'\npause 2\nsend 'b'\nmpause 500\nsend 'c'");
    assert_eq!(e.step(t0, ""), [send("a")]);
    assert_eq!(e.step(t0 + secs(1), ""), []);
    assert_eq!(e.step(t0 + secs(2), ""), [send("b")]);
    assert_eq!(e.step(t0 + secs(2) + Duration::from_millis(499), ""), []);
    assert_eq!(
        e.step(t0 + secs(2) + Duration::from_millis(500), ""),
        [send("c"), MacroAction::Finished]
    );
}

#[test]
fn text_arriving_during_a_pause_is_kept_for_the_next_wait() {
    let t0 = Instant::now();
    let mut e = engine("pause 1\nwait 'x'\nsend 'y'");
    assert_eq!(e.step(t0, "x"), []);
    assert_eq!(e.step(t0 + secs(1), ""), [send("y"), MacroAction::Finished]);
}

#[test]
fn goto_and_if_goto_jump_to_labels() {
    let actions = run(
        "x = 0\n:top\nsend 'x'\nx = x + 1\nif x < 3 goto top\ngoto done\nsend 'skipped'\n:done\nsend 'end'",
    );
    assert_eq!(
        actions,
        [
            send("x"),
            send("x"),
            send("x"),
            send("end"),
            MacroAction::Finished
        ]
    );
}

#[test]
fn every_comparison_operator_works() {
    for (cond, expected) in [
        ("3 = 3", true),
        ("3 == 4", false),
        ("3 <> 4", true),
        ("3 < 4", true),
        ("4 < 4", false),
        ("5 > 4", true),
        ("4 <= 4", true),
        ("5 <= 4", false),
        ("4 >= 5", false),
        ("5 >= 5", true),
        ("2 + 2 = 4", true),
        ("7", true),
        ("0", false),
    ] {
        let actions = run(&format!(
            "if {cond} goto yes\nsend 'no'\nend\n:yes\nsend 'yes'"
        ));
        let want = if expected { "yes" } else { "no" };
        assert_eq!(actions, [send(want), MacroAction::Finished], "{cond}");
    }
}

#[test]
fn if_blocks_with_else_and_nesting() {
    let script = "
n = 2
if n = 1 then
  send 'one'
else
  if n = 2 then
    send 'two'
  else
    send 'other'
  endif
  send 'after'
endif
send 'tail'
";
    assert_eq!(
        run(script),
        [
            send("two"),
            send("after"),
            send("tail"),
            MacroAction::Finished
        ]
    );
    assert_eq!(
        run(&script.replacen("n = 2", "n = 1", 1)),
        [send("one"), send("tail"), MacroAction::Finished]
    );
    assert_eq!(
        run(&script.replacen("n = 2", "n = 9", 1)),
        [
            send("other"),
            send("after"),
            send("tail"),
            MacroAction::Finished
        ]
    );
}

#[test]
fn a_block_without_else_is_skipped_when_false() {
    assert_eq!(
        run("if 1 = 2 then\nsend 'a'\nendif\nsend 'b'"),
        [send("b"), MacroAction::Finished]
    );
}

#[test]
fn arithmetic_has_precedence_parentheses_and_negation() {
    let actions = run("a = 2 + 3 * 4\nb = (2 + 3) * 4\nc = -a + 20 / 3\nd = 7 - 2 - 1\ndispstr a ' ' b ' ' c ' ' d");
    assert_eq!(
        actions,
        [
            MacroAction::Message("14 20 -8 4".into()),
            MacroAction::Finished
        ]
    );
}

#[test]
fn a_counting_loop_runs_its_times() {
    let actions = run("i = 0\n:again\nsendln 'ping'\ni = i + 1\nif i < 3 goto again");
    assert_eq!(
        actions,
        [
            line("ping"),
            line("ping"),
            line("ping"),
            MacroAction::Finished
        ]
    );
}

#[test]
fn runtime_errors_fail_the_script_with_the_line() {
    let mut e = engine("send 'a'\nx = 1 / 0\nsend 'b'");
    assert_eq!(
        e.step(Instant::now(), ""),
        [
            send("a"),
            MacroAction::Failed("line 2: division by zero".into())
        ]
    );
    assert!(e.is_finished());
    assert_eq!(e.step(Instant::now(), "more"), []);

    assert_eq!(
        run("\nsend y"),
        [MacroAction::Failed(
            "line 2: variable 'y' has no value".into()
        )]
    );
    assert_eq!(
        run("c = 300\nsend c"),
        [MacroAction::Failed(
            "line 2: character code 300 is out of range 0 to 255".into()
        )]
    );
    assert_eq!(
        run("pause 0 - 1"),
        [MacroAction::Failed("line 1: the time is negative".into())]
    );
    assert_eq!(
        run("n = 9223372036854775807\nn = n + 1"),
        [MacroAction::Failed(
            "line 2: the number is too large".into()
        )]
    );
}

#[test]
fn a_loop_without_waits_yields_and_resumes() {
    let t0 = Instant::now();
    let mut e = engine(":a\ngoto a");
    assert_eq!(e.step(t0, ""), []);
    assert!(!e.is_finished());
    assert_eq!(e.step(t0, ""), []);

    // A long but finite loop still gets to its end over several calls.
    let mut e = engine("i = 0\n:a\ni = i + 1\nif i < 5000 goto a\nsend 'done'");
    let mut seen = Vec::new();
    for _ in 0..20 {
        seen.extend(e.step(t0, ""));
        if e.is_finished() {
            break;
        }
    }
    assert_eq!(seen, [send("done"), MacroAction::Finished]);
}

#[test]
fn end_stops_the_script() {
    let mut e = engine("send 'a'\nend\nsend 'b'");
    assert_eq!(
        e.step(Instant::now(), ""),
        [send("a"), MacroAction::Finished]
    );
    assert!(e.is_finished());
    assert_eq!(e.step(Instant::now(), ""), []);
}

#[test]
fn an_empty_script_finishes() {
    assert_eq!(run("; nothing\n\n"), [MacroAction::Finished]);
}

const LOGIN: &str = "
; log in to a router
timeout = 10
wait 'login:' 'Username:'
if result = 0 goto failed
sendln 'admin'
wait 'Password:'
if result = 0 goto failed
sendln 'secret'
waitln '#' '>'
if result = 0 goto failed
logopen 'session.log'
sendln 'show version'
waitln 'uptime'
logclose
dispstr 'logged in'
end

:failed
messagebox 'login failed'
";

#[test]
fn a_login_script_runs_in_order() {
    let t0 = Instant::now();
    let mut e = engine(LOGIN);
    assert_eq!(e.step(t0, ""), []);
    assert_eq!(e.step(t0 + secs(1), "\r\nUsername: "), [line("admin")]);
    assert_eq!(e.step(t0 + secs(2), "admin\r\nPass"), []);
    assert_eq!(e.step(t0 + secs(2), "word: "), [line("secret")]);
    assert_eq!(e.step(t0 + secs(3), "\r\nrouter#"), []);
    assert_eq!(
        e.step(t0 + secs(3), " \r\n"),
        [
            MacroAction::LogOpen(PathBuf::from("session.log")),
            line("show version"),
        ]
    );
    assert_eq!(
        e.step(t0 + secs(4), "router uptime is 3 days\r\nrouter#"),
        [
            MacroAction::LogClose,
            MacroAction::Message("logged in".into()),
            MacroAction::Finished,
        ]
    );
}

#[test]
fn a_login_script_gives_up_on_the_first_timeout() {
    let t0 = Instant::now();
    let mut e = engine(LOGIN);
    assert_eq!(e.step(t0, ""), []);
    assert_eq!(e.step(t0 + secs(9), "noise"), []);
    assert_eq!(
        e.step(t0 + secs(10), ""),
        [
            MacroAction::Message("login failed".into()),
            MacroAction::Finished
        ]
    );
}
