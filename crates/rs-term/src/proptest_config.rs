//! Settings shared by the property tests (`proptests.rs` files).
//!
//! Every property runs 64 cases by default so `cargo test` stays fast; set
//! `PROPTEST_CASES` to run more (and see `rng_seed` for the seed). Failure persistence is off instead of
//! committing `proptest-regressions/` files: CI checkouts are fresh, a failing
//! case is printed shrunk in the log, and a bug worth keeping becomes a plain
//! unit test next to the fix. (`rs-term-core` has the same file.)

use proptest::test_runner::{Config, RngSeed};

/// The seed of the random number generator. A fixed one by default, so a
/// test run is the same every time and a collision that no check can catch
/// (a damaged XMODEM block whose CRC-16 comes out right, about 1 in 65536)
/// cannot fail a build by luck. `PROPTEST_RNG_SEED` takes an integer, or
/// `random` for a new seed on every run (the scheduled deep run).
fn rng_seed() -> RngSeed {
    match std::env::var("PROPTEST_RNG_SEED").ok().as_deref() {
        Some("random") => RngSeed::Random,
        Some(text) => text
            .parse()
            .map(RngSeed::Fixed)
            .unwrap_or_else(|_| panic!("PROPTEST_RNG_SEED must be an integer or `random`: {text}")),
        None => RngSeed::Fixed(DEFAULT_RNG_SEED),
    }
}

const DEFAULT_RNG_SEED: u64 = 0x5EED_5EED;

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
        rng_seed: rng_seed(),
        max_shrink_iters: number("PROPTEST_MAX_SHRINK_ITERS", 2048),
        ..Config::default()
    }
}
