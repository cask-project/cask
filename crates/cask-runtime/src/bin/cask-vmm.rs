//! `cask-vmm`: the VM monitor for one container (V1.5-5). The macOS VM backend starts it, so it
//! is not run by hand.
//!
//! ```text
//! cask-vmm --dir DIR --id ID --bundle DIR
//! ```
//!
//! It must be signed with the Hypervisor entitlement (see `docs/macos-vm.md`), and it needs the
//! `libkrun` feature.

use std::path::PathBuf;
use std::process::ExitCode;

fn parse(args: &[String]) -> Option<(PathBuf, String, PathBuf)> {
    let mut dir = None;
    let mut id = None;
    let mut bundle = None;
    let mut rest = args.iter();
    while let Some(flag) = rest.next() {
        let value = rest.next()?;
        match flag.as_str() {
            "--dir" => dir = Some(PathBuf::from(value)),
            "--id" => id = Some(value.clone()),
            "--bundle" => bundle = Some(PathBuf::from(value)),
            _ => return None,
        }
    }
    Some((dir?, id?, bundle?))
}

#[cfg(all(target_os = "macos", feature = "libkrun"))]
fn main() -> ExitCode {
    use cask_runtime::vm::monitor::{Args, run};

    let argv: Vec<String> = std::env::args().skip(1).collect();
    let Some((dir, id, bundle)) = parse(&argv) else {
        eprintln!("usage: cask-vmm --dir DIR --id ID --bundle DIR");
        return ExitCode::from(2);
    };
    match run(Args { dir, id, bundle }) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("cask-vmm: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(all(target_os = "macos", feature = "libkrun")))]
fn main() -> ExitCode {
    let _ = parse;
    eprintln!("cask-vmm needs macOS and the libkrun feature");
    ExitCode::FAILURE
}
