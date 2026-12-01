//! The build executor (whitepaper section 4.5).
//!
//! The base rootfs is copied into a working directory. Each instruction then runs against
//! it: COPY copies files from the build context, RUN runs a throwaway container whose
//! rootfs is the working directory, and ENV, CMD and ENTRYPOINT change the image config.
//! After each step that changes files, the changes are written as one layer tar into the
//! blob store, and deletions become OCI whiteouts. A failed RUN stops the build and reports
//! its line. Layers written before the failure stay in the store.
//!
//! Note: this executor diffs the working tree. The whitepaper's overlayfs snapshots are a
//! later refinement, so the mount machinery is not used here yet.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use cask_content::{BlobStore, LayerRecord};
use cask_core::Sha256Digest;
use sha2::{Digest, Sha256};

use crate::containerfile::{Form, Instruction, Step};

/// Image config collected during the build.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImageConfig {
    /// Environment, as KEY=VALUE pairs.
    pub env: Vec<String>,
    /// The default command.
    pub cmd: Vec<String>,
    /// The entrypoint.
    pub entrypoint: Vec<String>,
}

/// What a successful build produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildOutput {
    /// Digest of the base rootfs contents: the pinned base for this build.
    pub base_digest: Sha256Digest,
    /// One layer per step that changed files, in order.
    pub layers: Vec<LayerRecord>,
    /// The image config.
    pub config: ImageConfig,
}

/// Errors from a build.
#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    /// A RUN step exited non-zero, so the build stopped there.
    #[error("line {line}: RUN exited with status {code}{}", if detail.is_empty() { String::new() } else { format!(": {detail}") })]
    RunFailed {
        /// The failing instruction's line.
        line: usize,
        /// The exit status.
        code: i32,
        /// The container's stderr and shim log, for diagnosis.
        detail: String,
    },
    /// A COPY source does not exist in the build context.
    #[error("line {line}: COPY source {path} is not in the build context")]
    MissingSource {
        /// The instruction's line.
        line: usize,
        /// The source path.
        path: String,
    },
    /// RUN needs Linux containers.
    #[error("line {line}: RUN needs Linux")]
    RunUnsupported {
        /// The instruction's line.
        line: usize,
    },
    /// The first instruction must be FROM.
    #[error("the first instruction must be FROM")]
    MissingFrom,
    /// A file operation failed.
    #[error("{op} {path}: {source}")]
    Io {
        /// The operation that failed.
        op: &'static str,
        /// The path involved.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: io::Error,
    },
    /// A container could not be run.
    #[error("container: {0}")]
    Container(String),
    /// Storing a layer failed.
    #[error("store layer: {0}")]
    Store(String),
}

fn io_err(op: &'static str, path: &Path, source: io::Error) -> BuildError {
    BuildError::Io {
        op,
        path: path.to_path_buf(),
        source,
    }
}

/// The state of one file or directory in the working tree.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Entry {
    File { mode: u32, digest: [u8; 32] },
    Dir { mode: u32 },
    Link(PathBuf),
}

type Manifest = BTreeMap<PathBuf, Entry>;

/// Walks a tree and records every entry, without following symlinks.
fn manifest(root: &Path) -> Result<Manifest, BuildError> {
    use std::os::unix::fs::PermissionsExt;
    let mut out = BTreeMap::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let dir = root.join(&rel);
        let entries = fs::read_dir(&dir).map_err(|e| io_err("read", &dir, e))?;
        for entry in entries {
            let entry = entry.map_err(|e| io_err("read", &dir, e))?;
            let rel_path = rel.join(entry.file_name());
            let path = root.join(&rel_path);
            let meta = fs::symlink_metadata(&path).map_err(|e| io_err("stat", &path, e))?;
            let mode = meta.permissions().mode() & 0o7777;
            let item = if meta.file_type().is_symlink() {
                Entry::Link(fs::read_link(&path).map_err(|e| io_err("readlink", &path, e))?)
            } else if meta.is_dir() {
                stack.push(rel_path.clone());
                Entry::Dir { mode }
            } else {
                let mut f = fs::File::open(&path).map_err(|e| io_err("open", &path, e))?;
                let mut hasher = Sha256::new();
                let mut buf = [0u8; 64 * 1024];
                loop {
                    let n = f.read(&mut buf).map_err(|e| io_err("read", &path, e))?;
                    if n == 0 {
                        break;
                    }
                    hasher.update(&buf[..n]);
                }
                Entry::File {
                    mode,
                    digest: hasher.finalize().into(),
                }
            };
            out.insert(rel_path, item);
        }
    }
    Ok(out)
}

/// Copies a tree, preserving symlinks and permissions.
fn copy_tree(src: &Path, dst: &Path) -> Result<(), BuildError> {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(dst).map_err(|e| io_err("create", dst, e))?;
    for entry in fs::read_dir(src).map_err(|e| io_err("read", src, e))? {
        let entry = entry.map_err(|e| io_err("read", src, e))?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let meta = fs::symlink_metadata(&from).map_err(|e| io_err("stat", &from, e))?;
        if meta.file_type().is_symlink() {
            let target = fs::read_link(&from).map_err(|e| io_err("readlink", &from, e))?;
            std::os::unix::fs::symlink(&target, &to).map_err(|e| io_err("symlink", &to, e))?;
        } else if meta.is_dir() {
            copy_tree(&from, &to)?;
            fs::set_permissions(
                &to,
                fs::Permissions::from_mode(meta.permissions().mode() & 0o7777),
            )
            .map_err(|e| io_err("chmod", &to, e))?;
        } else {
            fs::copy(&from, &to).map_err(|e| io_err("copy", &from, e))?;
        }
    }
    Ok(())
}

/// The mtime for every layer entry: SOURCE_DATE_EPOCH when it is set, otherwise 0.
fn source_date_epoch() -> u64 {
    std::env::var("SOURCE_DATE_EPOCH")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

/// The layer tar for the changes between two manifests. Entries are sorted, with mtime 0
/// and root ownership, so the same changes give the same bytes.
fn layer_tar(before: &Manifest, after: &Manifest, root: &Path) -> Result<Vec<u8>, BuildError> {
    let mut builder = tar::Builder::new(Vec::new());
    builder.mode(tar::HeaderMode::Deterministic);
    let mut records: Vec<(PathBuf, Option<Entry>)> = Vec::new();
    for (path, entry) in after {
        if before.get(path) != Some(entry) {
            records.push((path.clone(), Some(entry.clone())));
        }
    }
    for path in before.keys() {
        if !after.contains_key(path) {
            // An OCI whiteout hides the removed entry in the layer below.
            let name = path
                .file_name()
                .map(|n| format!(".wh.{}", n.to_string_lossy()))
                .unwrap_or_default();
            let wh = path.parent().unwrap_or(Path::new("")).join(name);
            records.push((wh, None));
        }
    }
    records.sort_by(|a, b| a.0.cmp(&b.0));
    for (path, entry) in records {
        let mut header = tar::Header::new_gnu();
        header.set_mtime(source_date_epoch());
        header.set_uid(0);
        header.set_gid(0);
        match entry {
            None => {
                header.set_entry_type(tar::EntryType::Regular);
                header.set_mode(0o644);
                header.set_size(0);
                builder
                    .append_data(&mut header, &path, io::empty())
                    .map_err(|e| io_err("tar", &path, e))?;
            }
            Some(Entry::Dir { mode }) => {
                header.set_entry_type(tar::EntryType::Directory);
                header.set_mode(mode);
                header.set_size(0);
                builder
                    .append_data(&mut header, &path, io::empty())
                    .map_err(|e| io_err("tar", &path, e))?;
            }
            Some(Entry::Link(target)) => {
                header.set_entry_type(tar::EntryType::Symlink);
                header.set_mode(0o777);
                header.set_size(0);
                builder
                    .append_link(&mut header, &path, &target)
                    .map_err(|e| io_err("tar", &path, e))?;
            }
            Some(Entry::File { mode, .. }) => {
                let full = root.join(&path);
                let data = fs::read(&full).map_err(|e| io_err("read", &full, e))?;
                header.set_entry_type(tar::EntryType::Regular);
                header.set_mode(mode);
                header.set_size(data.len() as u64);
                builder
                    .append_data(&mut header, &path, &data[..])
                    .map_err(|e| io_err("tar", &path, e))?;
            }
        }
    }
    builder.into_inner().map_err(|e| io_err("tar", root, e))
}

/// Writes one layer for the changes from `before` to `after`, unless nothing changed.
fn commit(
    store: &BlobStore,
    before: &Manifest,
    after: &Manifest,
    root: &Path,
) -> Result<Option<LayerRecord>, BuildError> {
    if before == after {
        return Ok(None);
    }
    let tar = layer_tar(before, after, root)?;
    let digest = store
        .write_verified(&tar[..], None)
        .map_err(|e| BuildError::Store(e.to_string()))?;
    Ok(Some(LayerRecord {
        digest,
        size: tar.len() as u64,
        // The stored layer is uncompressed, so its diff ID is its digest.
        diff_id: digest,
    }))
}

/// Runs the steps of a parsed recipe.
///
/// `base` is a directory holding the base image's rootfs. `context` holds the COPY
/// sources. `state` is a scratch directory for the working tree and the runtime's state.
/// `shim` is the cask-shim binary, which RUN steps need.
pub fn build(
    steps: &[Step],
    base: &Path,
    context: &Path,
    store: &BlobStore,
    state: &Path,
    shim: &Path,
) -> Result<BuildOutput, BuildError> {
    let mut steps = steps.iter();
    match steps.next().map(|s| &s.instruction) {
        Some(Instruction::From(_)) => {}
        _ => return Err(BuildError::MissingFrom),
    }

    let work = state.join("work");
    if work.exists() {
        fs::remove_dir_all(&work).map_err(|e| io_err("remove", &work, e))?;
    }
    // Pin the base by content: the digest of its tree, as a single layer.
    let base_manifest = manifest(base)?;
    let base_tar = layer_tar(&Manifest::new(), &base_manifest, base)?;
    let base_digest = Sha256Digest::from_bytes(Sha256::digest(&base_tar).into());
    copy_tree(base, &work)?;

    let mut config = ImageConfig::default();
    let mut layers = Vec::new();
    for step in steps {
        let before = manifest(&work)?;
        match &step.instruction {
            Instruction::From(_) => return Err(BuildError::MissingFrom),
            Instruction::Env(pairs) => {
                for (k, v) in pairs {
                    config.env.retain(|e| !e.starts_with(&format!("{k}=")));
                    config.env.push(format!("{k}={v}"));
                }
            }
            Instruction::Cmd(form) => config.cmd = form_args(form),
            Instruction::Entrypoint(form) => config.entrypoint = form_args(form),
            Instruction::Copy { sources, dest } => {
                let dest_dir = work.join(dest.trim_start_matches('/'));
                fs::create_dir_all(&dest_dir).map_err(|e| io_err("create", &dest_dir, e))?;
                for src in sources {
                    let from = context.join(src);
                    if !from.exists() {
                        return Err(BuildError::MissingSource {
                            line: step.line,
                            path: src.clone(),
                        });
                    }
                    let name = from.file_name().map(PathBuf::from).unwrap_or_default();
                    let to = dest_dir.join(&name);
                    if from.is_dir() {
                        copy_tree(&from, &to)?;
                    } else {
                        fs::copy(&from, &to).map_err(|e| io_err("copy", &from, e))?;
                    }
                }
            }
            Instruction::Run(form) => {
                run_step(&work, state, form, &config.env, step.line, shim)?;
            }
        }
        let after = manifest(&work)?;
        if let Some(layer) = commit(store, &before, &after, &work)? {
            layers.push(layer);
        }
    }
    let _ = fs::remove_dir_all(&work);
    Ok(BuildOutput {
        base_digest,
        layers,
        config,
    })
}

fn form_args(form: &Form) -> Vec<String> {
    match form {
        Form::Shell(cmd) => vec!["/bin/sh".into(), "-c".into(), cmd.clone()],
        Form::Exec(args) => args.clone(),
    }
}

/// Runs one RUN step in a throwaway container whose rootfs is `work`.
#[cfg(target_os = "linux")]
fn run_step(
    work: &Path,
    state: &Path,
    form: &Form,
    env: &[String],
    line: usize,
    shim: &Path,
) -> Result<(), BuildError> {
    use cask_runtime::container::{Runtime, RuntimeBackend};
    use cask_runtime::state::{self as rstate, Status};
    use std::time::{Duration, Instant};

    let bundle = state.join("bundle");
    if bundle.exists() {
        fs::remove_dir_all(&bundle).map_err(|e| io_err("remove", &bundle, e))?;
    }
    fs::create_dir_all(&bundle).map_err(|e| io_err("create", &bundle, e))?;

    let mut process_env =
        vec!["PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_string()];
    process_env.extend(env.iter().cloned());
    let mut mounts = Vec::new();
    if Path::new("/usr").is_dir() {
        mounts.push(serde_json::json!({
            "destination": "/usr", "type": "bind", "source": "/usr", "options": ["rbind", "ro"]
        }));
    }
    let config = serde_json::json!({
        "ociVersion": "1.0.2",
        "process": {
            "terminal": false,
            "user": { "uid": 0, "gid": 0 },
            "args": form_args(form),
            "env": process_env,
            "cwd": "/"
        },
        "root": { "path": work.display().to_string(), "readonly": false },
        "mounts": mounts,
        "linux": {
            "namespaces": [
                { "type": "pid" }, { "type": "network" }, { "type": "ipc" },
                { "type": "uts" }, { "type": "mount" }
            ]
        }
    });
    fs::write(bundle.join("config.json"), config.to_string())
        .map_err(|e| io_err("write", &bundle, e))?;

    let rt = Runtime::with_shim(state.join("containers"), shim);
    let id = format!("run-{line}-{}", std::process::id());
    rt.create(&id, &bundle)
        .map_err(|e| BuildError::Container(e.to_string()))?;
    rt.start(&id)
        .map_err(|e| BuildError::Container(e.to_string()))?;

    let deadline = Instant::now() + Duration::from_secs(600);
    let record = loop {
        let r = rstate::read(&state.join("containers"), &id)
            .map_err(|e| BuildError::Container(e.to_string()))?;
        if r.status == Status::Stopped {
            break r;
        }
        if Instant::now() > deadline {
            return Err(BuildError::Container("RUN timed out".into()));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let code = record
        .exit_code
        .or(record.exit_signal.map(|s| 128 + s))
        .unwrap_or(1);
    if code == 0 {
        let _ = rt.delete(&id);
        Ok(())
    } else {
        // Keep the container's output before it is deleted, for the error message.
        let root = state.join("containers");
        let read = |p: PathBuf| fs::read_to_string(p).unwrap_or_default();
        let stderr = read(rstate::log_path(&root, &id, "stderr"));
        let shim = read(rstate::log_path(&root, &id, "shim"));
        let _ = rt.delete(&id);
        let detail: String = format!("{} {}", stderr.trim(), shim.trim())
            .trim()
            .chars()
            .take(1500)
            .collect();
        Err(BuildError::RunFailed { line, code, detail })
    }
}

#[cfg(not(target_os = "linux"))]
fn run_step(
    _work: &Path,
    _state: &Path,
    _form: &Form,
    _env: &[String],
    line: usize,
    _shim: &Path,
) -> Result<(), BuildError> {
    Err(BuildError::RunUnsupported { line })
}
