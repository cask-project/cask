# Contributing to cask

## Required checks

Every pull request runs these checks on ubuntu-26.04, ubuntu-26.04-arm and xcode-27:

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --locked -- -D warnings`
- `bash scripts/check-unsafe.sh`
- `cargo build --workspace --locked` and `cargo test --workspace --locked`

The toolchain is pinned in `rust-toolchain.toml` (Rust 1.100.1).

## Where `unsafe` may appear

Whitepaper section 8 confines `unsafe` code to two crates:

- `cask-runtime` (syscall wrappers under `cask-runtime::sys`)
- `cask-snapshot` (syscall wrappers under `cask-snapshot::sys`)

Every `unsafe` block in those crates needs a `// SAFETY:` comment that states the invariant it relies on.

All other crates declare `#![forbid(unsafe_code)]` in their crate root, and `scripts/check-unsafe.sh` fails if they contain the `unsafe` keyword.
