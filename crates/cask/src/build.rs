//! `cask build`: builds a Containerfile into an image and tags it (whitepaper section 4.5).
//!
//! The build runs in this process. No manager or daemon is needed. Each instruction prints
//! one progress line to stderr, and the tag is stored as a reference in the content store.
//! The new manifest digest goes to stdout. A failed build exits 1 and names the instruction.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::{env, fs};

use cask_build::{
    BuildError, Instruction, RECIPE_FILE_NAMES, Step, StepOutcome, build_observed, materialize,
    parse,
};
use cask_content::{BlobStore, RefStore, Reference};

const USAGE: &str = "usage: cask build [-f FILE] -t NAME[:TAG] [--store DIR] [CONTEXT]";

/// Runs `cask build` with the arguments after the verb.
pub fn run(args: &[String]) -> ExitCode {
    match build(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure::Usage(message)) => {
            eprintln!("cask build: {message}\n{USAGE}");
            ExitCode::from(2)
        }
        Err(Failure::Failed(message)) => {
            eprintln!("cask build: {message}");
            ExitCode::FAILURE
        }
    }
}

enum Failure {
    Usage(String),
    Failed(String),
}

fn value<'a>(it: &mut impl Iterator<Item = &'a String>, flag: &str) -> Result<String, Failure> {
    it.next()
        .cloned()
        .ok_or_else(|| Failure::Usage(format!("{flag} needs a value")))
}

fn build(args: &[String]) -> Result<(), Failure> {
    let mut file: Option<PathBuf> = None;
    let mut tag: Option<String> = None;
    let mut store_dir: Option<PathBuf> = None;
    let mut context: Option<PathBuf> = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-f" | "--file" => file = Some(value(&mut it, arg)?.into()),
            "-t" | "--tag" => tag = Some(value(&mut it, arg)?),
            "--store" => store_dir = Some(value(&mut it, arg)?.into()),
            flag if flag.starts_with('-') => {
                return Err(Failure::Usage(format!("unknown option {flag}")));
            }
            path => {
                if context.replace(PathBuf::from(path)).is_some() {
                    return Err(Failure::Usage("only one build context".into()));
                }
            }
        }
    }
    let tag = tag.ok_or_else(|| Failure::Usage("-t NAME[:TAG] is required".into()))?;
    let reference = Reference::parse(&tag).map_err(|e| Failure::Usage(e.to_string()))?;
    let context = context.unwrap_or_else(|| PathBuf::from("."));

    let recipe = match file {
        Some(path) => path,
        None => RECIPE_FILE_NAMES
            .iter()
            .map(|name| context.join(name))
            .find(|p| p.is_file())
            .ok_or_else(|| {
                Failure::Usage(format!(
                    "no {} in {}; pass -f",
                    RECIPE_FILE_NAMES.join(" or "),
                    context.display()
                ))
            })?,
    };
    let text = fs::read_to_string(&recipe)
        .map_err(|e| Failure::Failed(format!("read {}: {e}", recipe.display())))?;
    let steps = parse(&text).map_err(|e| Failure::Failed(format!("{}: {e}", recipe.display())))?;
    let total = steps.len();

    let store_root = store_root(store_dir);
    let store = BlobStore::open(&store_root).map_err(failed)?;
    let refs = RefStore::open(&store_root).map_err(failed)?;
    let state = store_root.join("build-state");
    fs::create_dir_all(&state)
        .map_err(|e| Failure::Failed(format!("create {}: {e}", state.display())))?;

    let base_name = match steps.first().map(|s| &s.instruction) {
        Some(Instruction::From(base)) => base.clone(),
        _ => {
            return Err(Failure::Failed(format!(
                "{}: the first instruction must be FROM",
                recipe.display()
            )));
        }
    };
    let base_dir = state.join("base");
    if base_dir.exists() {
        fs::remove_dir_all(&base_dir)
            .map_err(|e| Failure::Failed(format!("remove {}: {e}", base_dir.display())))?;
    }
    if base_name == "scratch" {
        fs::create_dir_all(&base_dir).map_err(|e| Failure::Failed(e.to_string()))?;
    } else {
        let base_ref = Reference::parse(&base_name).map_err(|e| Failure::Failed(e.to_string()))?;
        let digest = refs.get(&base_ref).map_err(failed)?.ok_or_else(|| {
            Failure::Failed(format!(
                "FROM {base_name}: no such image in the store; build it with `cask build -t {base_name}` first"
            ))
        })?;
        materialize(&store, &digest, &base_dir).map_err(|e| Failure::Failed(e.to_string()))?;
    }

    eprintln!("Step 1/{total} : FROM {base_name}");
    let shim = shim_path();
    let mut observe = |step: &Step, outcome: StepOutcome| {
        let index = steps
            .iter()
            .position(|s| s.line == step.line)
            .map_or(0, |i| i + 1);
        let suffix = if outcome == StepOutcome::Cached {
            " ---> Using cache"
        } else {
            ""
        };
        eprintln!("Step {index}/{total} : {}{suffix}", step.instruction);
    };
    let out = build_observed(
        &steps,
        &base_dir,
        &context,
        &store,
        &state,
        &shim,
        &mut observe,
    )
    .map_err(|e| Failure::Failed(explain(&e, &steps)))?;

    refs.set(&reference, &out.manifest_digest).map_err(failed)?;
    eprintln!(
        "Successfully tagged {reference} ({} layers, {} from cache, {} run)",
        out.layers.len(),
        out.cache_hits,
        out.runs
    );
    println!("{}", out.manifest_digest);
    Ok(())
}

fn failed(e: impl std::fmt::Display) -> Failure {
    Failure::Failed(e.to_string())
}

/// The message for a failed build. When the error names a line, the instruction is added.
fn explain(error: &BuildError, steps: &[Step]) -> String {
    let line = match error {
        BuildError::RunFailed { line, .. }
        | BuildError::MissingSource { line, .. }
        | BuildError::RunUnsupported { line } => Some(*line),
        _ => None,
    };
    match line.and_then(|l| steps.iter().find(|s| s.line == l)) {
        Some(step) => format!("{error}\n  failed instruction: {}", step.instruction),
        None => error.to_string(),
    }
}

/// The content store: `--store`, then `$CASK_STORE`, then `~/.cask/store`.
pub fn store_root(explicit: Option<PathBuf>) -> PathBuf {
    explicit
        .or_else(|| env::var_os("CASK_STORE").map(PathBuf::from))
        .unwrap_or_else(|| {
            env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default()
                .join(".cask/store")
        })
}

/// The shim binary: `$CASK_SHIM`, or `cask-shim` next to this executable.
fn shim_path() -> PathBuf {
    env::var_os("CASK_SHIM")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(Path::to_path_buf))
                .unwrap_or_default()
                .join("cask-shim")
        })
}
