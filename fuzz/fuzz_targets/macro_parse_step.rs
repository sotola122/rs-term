//! A macro script of any text, run for a few steps with arbitrary received
//! text and a clock that moves between steps.
//!
//! Input: the script, then `0x00` and the received text of each step, also
//! separated by `0x00`.

#![no_main]

use std::time::{Duration, Instant};

use libfuzzer_sys::fuzz_target;
use rs_term_core::{MacroAction, MacroEngine};

fuzz_target!(|data: &[u8]| {
    let mut parts = data.split(|&byte| byte == 0);
    let script = String::from_utf8_lossy(parts.next().unwrap_or_default());
    let Ok(mut engine) = MacroEngine::parse(&script) else {
        return;
    };
    let mut now = Instant::now();
    let mut steps: Vec<&[u8]> = parts.take(16).collect();
    if steps.is_empty() {
        steps.push(b"");
    }
    for (index, received) in steps.into_iter().enumerate() {
        // Short hops, and every fourth step a jump past any wait limit.
        now += if index % 4 == 3 {
            Duration::from_secs(3600)
        } else {
            Duration::from_millis(300)
        };
        let received = String::from_utf8_lossy(received);
        let was_finished = engine.is_finished();
        let actions = engine.step(now, &received);
        if was_finished {
            assert!(actions.is_empty(), "a finished script acted again");
        }
        let ended = actions
            .iter()
            .any(|action| matches!(action, MacroAction::Finished | MacroAction::Failed(_)));
        if ended {
            assert!(
                engine.is_finished(),
                "script reported its end but is not finished"
            );
        }
    }
});
