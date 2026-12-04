//! Settings shared by the property tests (`proptests.rs` files).
//!
//! Every property runs 64 cases by default so `cargo test` stays fast; set
//! `PROPTEST_CASES` to run more. Failure persistence is off instead of
//! committing `proptest-regressions/` files: CI checkouts are fresh, a failing
//! case is printed shrunk in the log, and a bug worth keeping becomes a plain
//! unit test next to the fix. (`rs-term-core` has the same file.)

use proptest::test_runner::Config;

pub(crate) fn config() -> Config {
    let number = |name: &str, default: u32| {
        std::env::var(name)
            .ok()
            .and_then(|text| text.parse().ok())
            .unwrap_or(default)
    };
    Config {
        cases: number("PROPTEST_CASES", 64),
        failure_persistence: None,
        max_shrink_iters: number("PROPTEST_MAX_SHRINK_ITERS", 2048),
        ..Config::default()
    }
}
