#![forbid(unsafe_code)]
//! The `cask` command line (whitepaper section 4.8). Each subcommand is a thin
//! translation into runtime calls.
//!
//! ```text
//! cask run --bundle DIR [--detach]   run a bundle; print its output; exit with its exit code
//! cask wait ID                       wait for a detached container; exit with its exit code
//! cask build [-f FILE] -t NAME[:TAG] [CONTEXT]   build a Containerfile into a tagged image
//! ```
//!
//! The state root defaults to `$CASK_ROOT`, or `$HOME/.cask/runtime`.
//! Exit codes: the container's exit code (128 + signal when killed by a signal),
//! 1 on a cask error, 2 on usage errors.

mod build;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod image_run;
mod pull;

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("build") => return build::run(&args[1..]),
        Some("pull") => return pull::run(&args[1..]),
        _ => {}
    }
    container_main()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn container_main() -> ExitCode {
    use cask_core::ContainerId;
    use cask_runtime::state::{self, Status};
    use std::path::{Path, PathBuf};
    use std::{env, fs, io::Write, thread, time::Duration};

    fn usage() -> ExitCode {
        eprintln!("usage: cask run --bundle DIR [--detach] | cask wait ID");
        ExitCode::from(2)
    }

    /// Waits until the container has stopped, and returns its exit code.
    fn wait_stopped(root: &Path, id: &str) -> Result<i32, String> {
        loop {
            let record = state::read(root, id).map_err(|e| format!("read state for {id}: {e}"))?;
            if record.status == Status::Stopped {
                return Ok(record
                    .exit_code
                    .or(record.exit_signal.map(|s| 128 + s))
                    .unwrap_or(1));
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Copies a container log to this process's stdout or stderr.
    fn copy_log(root: &Path, id: &str, stream: &str) -> std::io::Result<()> {
        let text = fs::read(state::log_path(root, id, stream)).unwrap_or_default();
        if stream == "stderr" {
            std::io::stderr().write_all(&text)
        } else {
            std::io::stdout().write_all(&text)
        }
    }

    let args: Vec<String> = env::args().skip(1).collect();
    let mut root: PathBuf = env::var_os("CASK_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default()
                .join(".cask/runtime")
        });
    let mut rest: Vec<String> = Vec::new();
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        if a == "--root" {
            match it.next() {
                Some(r) => root = PathBuf::from(r),
                None => return usage(),
            }
        } else {
            rest.push(a);
        }
    }

    let Some(verb) = rest.first().cloned() else {
        return usage();
    };
    let tail = &rest[1..];

    let outcome: Result<ExitCode, String> = match verb.as_str() {
        "run" => (|| {
            let detach = tail.iter().any(|a| a == "--detach");
            let id = ContainerId::new_random()
                .map_err(|e| e.to_string())?
                .to_string();
            // --image runs a snapshot over an image; --bundle runs a bundle as it is.
            let image = tail
                .iter()
                .position(|a| a == "--image")
                .and_then(|p| tail.get(p + 1));
            #[cfg(target_os = "linux")]
            let mut mounted = None;
            let bundle_dir: PathBuf = match image {
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                Some(image) => {
                    let extra: Vec<String> = tail
                        .iter()
                        .position(|a| a == "--")
                        .map(|p| tail[p + 1..].to_vec())
                        .unwrap_or_default();
                    let prepared =
                        image_run::prepare(&root, &build::store_root(None), image, &extra, &id)?;
                    let dir = prepared.bundle.clone();
                    #[cfg(target_os = "linux")]
                    {
                        mounted = Some(prepared);
                    }
                    dir
                }
                None => PathBuf::from(
                    tail.iter()
                        .position(|a| a == "--bundle")
                        .and_then(|p| tail.get(p + 1))
                        .ok_or("run needs --bundle DIR or --image REF")?,
                ),
            };
            let rt = open_runtime(&root)?;
            rt.create(&id, &bundle_dir).map_err(|e| e.to_string())?;
            rt.start(&id).map_err(|e| e.to_string())?;

            if detach {
                println!("{id}");
                #[cfg(target_os = "linux")]
                {
                    if let Some(prepared) = mounted {
                        prepared.keep_mounted();
                    }
                }
                return Ok(ExitCode::SUCCESS);
            }
            let code = wait_stopped(&root, &id)?;
            copy_log(&root, &id, "stdout").map_err(|e| e.to_string())?;
            copy_log(&root, &id, "stderr").map_err(|e| e.to_string())?;
            rt.delete(&id).map_err(|e| e.to_string())?;
            Ok(exit_code(code))
        })(),
        "wait" => (|| {
            let id = tail.first().ok_or("wait needs an ID")?;
            let code = wait_stopped(&root, id)?;
            Ok(exit_code(code))
        })(),
        _ => return usage(),
    };

    match outcome {
        Ok(code) => code,
        Err(e) => {
            eprintln!("cask: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Converts a container exit code to a process exit code.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn exit_code(code: i32) -> ExitCode {
    ExitCode::from(u8::try_from(code.clamp(0, 255)).unwrap_or(1))
}

/// The runtime for this platform: namespaces on Linux, one VM per container on macOS.
#[cfg(target_os = "linux")]
fn open_runtime(
    root: &std::path::Path,
) -> Result<Box<dyn cask_runtime::backend::RuntimeBackend>, String> {
    let rt = cask_runtime::container::Runtime::new(root).map_err(|e| e.to_string())?;
    Ok(Box::new(rt))
}

/// The runtime for this platform: namespaces on Linux, one VM per container on macOS.
#[cfg(target_os = "macos")]
fn open_runtime(
    root: &std::path::Path,
) -> Result<Box<dyn cask_runtime::backend::RuntimeBackend>, String> {
    let rt = cask_runtime::vm::backend::MacosVm::new(root).map_err(|e| e.to_string())?;
    Ok(Box::new(rt))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn container_main() -> ExitCode {
    eprintln!("cask: running containers requires Linux or macOS");
    ExitCode::FAILURE
}
