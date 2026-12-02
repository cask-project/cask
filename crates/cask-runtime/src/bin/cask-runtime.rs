//! The `cask-runtime` command: the OCI runtime verbs for one container.
//!
//! ```text
//! cask-runtime [--root DIR] [--backend NAME] create <id> --bundle <dir>
//! cask-runtime [--root DIR] [--backend NAME] start <id>
//! cask-runtime [--root DIR] [--backend NAME] state <id>
//! cask-runtime [--root DIR] [--backend NAME] kill <id> [SIGNAL]
//! cask-runtime [--root DIR] [--backend NAME] delete <id>
//! ```
//!
//! The state root defaults to `$CASK_ROOT`, or `$HOME/.cask/runtime`. The backend is `vm` on
//! macOS (one VM per container) and `linux` on Linux (namespaces); `--backend` overrides it.
//! Exit codes: 0 on success, 1 on error (the message goes to stderr), 2 on usage errors.

use std::process::ExitCode;

#[cfg(unix)]
use cask_runtime::backend::{RuntimeBackend, parse_signal};
#[cfg(unix)]
use cask_runtime::state::Status;
#[cfg(unix)]
use cask_runtime::vm::backend::MacosVm;

/// The backend a command uses when `--backend` is not given.
#[cfg(unix)]
fn default_backend() -> &'static str {
    if cfg!(target_os = "macos") {
        "vm"
    } else {
        "linux"
    }
}

/// Opens the named backend over the state root.
#[cfg(unix)]
fn open_backend(
    name: &str,
    root: &std::path::Path,
) -> Result<Box<dyn RuntimeBackend>, Box<dyn std::error::Error>> {
    match name {
        #[cfg(target_os = "linux")]
        "linux" => Ok(Box::new(cask_runtime::container::Runtime::new(root)?)),
        #[cfg(not(target_os = "linux"))]
        "linux" => Err("the linux backend needs Linux".into()),
        "vm" => Ok(Box::new(MacosVm::new(root)?)),
        other => Err(format!("unknown backend {other:?}; use linux or vm").into()),
    }
}

#[cfg(unix)]
fn main() -> ExitCode {
    use nix::sys::signal::Signal;
    use std::env;
    use std::path::PathBuf;

    fn usage() -> ExitCode {
        eprintln!(
            "usage: cask-runtime [--root DIR] [--backend linux|vm] (create <id> --bundle DIR | start <id> | state <id> | kill <id> [SIGNAL] | delete <id>)"
        );
        ExitCode::from(2)
    }

    let mut args: Vec<String> = env::args().skip(1).collect();
    let mut root: PathBuf = env::var_os("CASK_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default()
                .join(".cask/runtime")
        });
    let mut backend = default_backend().to_owned();
    while let Some(flag @ ("--root" | "--backend")) = args.first().map(String::as_str) {
        let Some(value) = args.get(1).cloned() else {
            return usage();
        };
        if flag == "--root" {
            root = PathBuf::from(value);
        } else {
            backend = value;
        }
        args.drain(0..2);
    }
    let Some(verb) = args.first().cloned() else {
        return usage();
    };
    let rest: Vec<String> = args[1..].to_vec();

    let result: Result<Option<String>, Box<dyn std::error::Error>> = (|| {
        let rt = open_backend(&backend, &root)?;
        match verb.as_str() {
            "create" => {
                let id = rest.first().ok_or("create needs an id")?;
                let pos = rest
                    .iter()
                    .position(|a| a == "--bundle")
                    .ok_or("create needs --bundle DIR")?;
                let bundle = rest.get(pos + 1).ok_or("--bundle needs a directory")?;
                rt.create(id, bundle.as_ref())?;
                Ok(None)
            }
            "start" => {
                rt.start(rest.first().ok_or("start needs an id")?)?;
                Ok(None)
            }
            "state" => {
                let record = rt.state(rest.first().ok_or("state needs an id")?)?;
                let pid = record
                    .container_pid
                    .filter(|_| record.status != Status::Created);
                let json = serde_json::json!({
                    "ociVersion": "1.0.2",
                    "id": record.id,
                    "status": record.status.as_str(),
                    "pid": pid,
                    "bundle": record.bundle,
                });
                Ok(Some(serde_json::to_string_pretty(&json)?))
            }
            "kill" => {
                let id = rest.first().ok_or("kill needs an id")?;
                let signal: Signal = match rest.get(1) {
                    Some(s) => parse_signal(s)?,
                    None => Signal::SIGTERM,
                };
                rt.kill(id, signal)?;
                Ok(None)
            }
            "delete" => {
                rt.delete(rest.first().ok_or("delete needs an id")?)?;
                Ok(None)
            }
            _ => Err("unknown verb".into()),
        }
    })();

    match result {
        Ok(Some(out)) => {
            println!("{out}");
            ExitCode::SUCCESS
        }
        Ok(None) => ExitCode::SUCCESS,
        Err(e) if e.to_string() == "unknown verb" => usage(),
        Err(e) => {
            eprintln!("cask-runtime: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(unix))]
fn main() -> ExitCode {
    eprintln!("cask-runtime: this platform has no OCI runtime backend");
    ExitCode::FAILURE
}
