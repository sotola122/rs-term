# AGENTS.md

`rs-term` is a full-screen serial terminal TUI (ratatui + crossterm) for Linux and Windows, one process per serial port.

## Build prerequisites

- Rust toolchain is pinned in `rust-toolchain.toml` (`1.95.0`, with `rustfmt` and `clippy`; workspace `rust-version = "1.95"`).
- Linux builds require `pkg-config` and `libudev-dev`.

## Required checks

Run all the CI checks (`.github/workflows/test.yml` runs them on `windows-latest` and `ubuntu-latest`; `cargo test --locked --workspace` still works locally in place of nextest):

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo nextest run --locked --workspace --profile ci
cargo test --doc --locked --workspace
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --workspace --locked
```

CI also runs `cargo llvm-cov nextest --workspace --locked` (line coverage must stay at or above the number in `.config/coverage-floor`; raise it when coverage grows) and `cargo deny --locked check` (policy in `deny.toml`; add a new dependency license there only on purpose). Install the tools with `cargo install --locked cargo-nextest cargo-llvm-cov cargo-deny`.

Kani proof harnesses live in `crates/rs-term-core/src/proofs.rs` (`#[cfg(kani)]`, bounded inputs, each harness under about 2 minutes; keep it that way: avoid `format!`, `assert_eq!` on `Debug` types and vectors of unknown length, which make the solver intractable). `.github/workflows/kani.yml` runs `cargo kani -p rs-term-core`; run it locally when you change a function a harness calls (CRCs, `transfer::block`, ZDLE escaping in `transfer::zmodem::frame`, `encode_key`, `NewlineConverter`, `macros::arith`, `paced_step_len`). The items they call are `pub(crate)` for that reason: keep them so.

Lean 4 models live in `formal/` (`.github/workflows/lean.yml`). When you change ZDLE escaping (`transfer/zmodem/frame.rs`), the XMODEM sender or receiver rules (`transfer/sender.rs`, `transfer/receiver.rs`) or link transitions (`session.rs`, `session/link.rs`), the `lean_vectors` tests fail until the matching model in `formal/Formal/` says the same: update the model and its proofs (`cd formal && lake build`; no `sorry`, `native_decide` or new axioms, `Formal/Axioms.lean` rejects them), run `lake exe vectors`, and commit the changed `formal/vectors/*.json` with the code. A vector that disagrees means the Rust or the model is wrong: find out which before regenerating.

Windows-specific code must also pass clippy for `x86_64-pc-windows-msvc`. From Linux, install the target once (`rustup target add x86_64-pc-windows-msvc`) and run:

```sh
cargo clippy --locked --workspace --all-targets --target x86_64-pc-windows-msvc -- -D warnings
```

## Workspace layout and conventions

- `crates/rs-term-core`: serial I/O, session, terminal screen, codecs, logging, macros, transfers, and settings. No UI code.
- `crates/rs-term`: ratatui/crossterm frontend (CLI, keys, status line, view, modals, control endpoint).
- Multi-file modules use `foo.rs` plus `foo/<child>.rs` (not `foo/mod.rs`), with unit tests in `foo/tests.rs`.
- Prefix commands are defined once in `COMMANDS` in `crates/rs-term/src/keys.rs`; key handling, the status line, the help overlay, and `--help` all read from this table.

## Settings schema

- `settings.toml` is schema `1` (`crates/rs-term-core/src/config.rs`).
- Keep changes additive: every table and key is optional and falls back to its built-in default.
- Validation is strict (`#[serde(deny_unknown_fields)]`, schema must be `1`, out-of-range numbers and unknown `terminal.palette` reject the file; only explicit legacy GUI-era keys are ignored).
- Update the `toml` example in `README.md` to list every key with its built-in default (`the_readme_settings_example_loads` tests that it parses and equals `Settings::default()`).

## Releases and MSI

- Release tags must be `v<version>` matching `version` in `crates/rs-term/Cargo.toml`; `.github/workflows/release.yml` checks this before building.
- The release workflow gates on `fmt`, `clippy`, and `test` on Windows and Linux, then creates a draft GitHub release (never publishes automatically).
- Never change `UpgradeCode` in `installer/rs-term.wxs`.

## Commits and pull requests

- Commit messages: English full sentences ending with a period, describing the behavior change.
- Pull requests: title and description in Japanese.
