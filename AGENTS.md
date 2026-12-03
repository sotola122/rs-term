# AGENTS.md

`rs-term` is a full-screen serial terminal TUI (ratatui + crossterm) for Linux and Windows, one process per serial port.

## Build prerequisites

- Rust toolchain is pinned in `rust-toolchain.toml` (`1.95.0`, with `rustfmt` and `clippy`; workspace `rust-version = "1.95"`).
- Linux builds require `pkg-config` and `libudev-dev`.

## Required checks

Run all three CI checks (`.github/workflows/test.yml` runs them on `windows-latest` and `ubuntu-latest`):

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```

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
