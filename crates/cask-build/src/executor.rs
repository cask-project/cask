//! The build executor (whitepaper section 4.5).
//!
//! The base rootfs is copied into a working directory. Each instruction then runs against
//! it: COPY copies files from the build context, RUN runs a throwaway container whose
//! rootfs is the working directory, and ENV, CMD and ENTRYPOINT change the image config.
//! After each step that changes files, the changes are written as one layer tar into the
//! blob store, and deletions become OCI whiteouts. A failed RUN stops the build and reports
//! its line. Layers written before the failure stay in the store.
//!
//! COPY and RUN steps go through the build cache. A step whose key is cached replays its
//! stored layer and does not run. At the end the image config and manifest are written into
//! the blob store.
//!
//! Note: this executor diffs the working tree. The whitepaper's overlayfs snapshots are a
//! later refinement, so the mount machinery is not used here yet.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use cask_content::{BlobStore, LayerRecord};
use cask_core::Sha256Digest;
use sha2::{Digest, Sha256};

use crate::cache::{self, CacheEntry, LayerCache, step_key};
use crate::containerfile::{Form, Instruction, Step};

/// OCI media types for the config, manifest and layers this executor writes.
const OCI_CONFIG: &str = "application/vnd.oci.image.config.v1+json";
const OCI_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
const OCI_LAYER: &str = "application/vnd.oci.image.layer.v1.tar";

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

/// How an instruction finished, as reported to the observer of [`build_observed`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepOutcome {
    /// An instruction that changes only the config (ENV, CMD, ENTRYPOINT).
    Config,
    /// An instruction that ran.
    Ran,
    /// An instruction whose result came from the build cache.
    Cached,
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
    /// Digest of the config blob written to the store.
    pub config_digest: Sha256Digest,
    /// Digest of the image manifest blob written to the store.
    pub manifest_digest: Sha256Digest,
    /// Steps served from the build cache.
    pub cache_hits: usize,
    /// RUN steps that actually ran.
    pub runs: usize,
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
    /// Storing a layer or image document failed.
    #[error("store: {0}")]
    Store(String),
    /// An image in the store could not be read back.
    #[error("image: {0}")]
    Image(String),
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

/// The digest of a text, as a string.
fn digest_of(text: &str) -> String {
    Sha256Digest::from_bytes(Sha256::digest(text.as_bytes()).into()).to_string()
}

/// The digest of the COPY sources: each source's path and its contents or tree.
fn sources_digest(context: &Path, sources: &[String], line: usize) -> Result<String, BuildError> {
    let mut hasher = Sha256::new();
    for src in sources {
        let from = context.join(src);
        if !from.exists() {
            return Err(BuildError::MissingSource {
                line,
                path: src.clone(),
            });
        }
        hasher.update(src.as_bytes());
        hasher.update([0u8]);
        if from.is_dir() {
            for (path, entry) in manifest(&from)? {
                hasher.update(path.to_string_lossy().as_bytes());
                hasher.update(format!("{entry:?}").as_bytes());
            }
        } else {
            let mode = fs::metadata(&from)
                .map_err(|e| io_err("stat", &from, e))?
                .permissions()
                .mode();
            hasher.update(mode.to_le_bytes());
            let data = fs::read(&from).map_err(|e| io_err("read", &from, e))?;
            hasher.update(&data);
        }
        hasher.update([0u8]);
    }
    Ok(Sha256Digest::from_bytes(hasher.finalize().into()).to_string())
}

/// Copies COPY sources from the build context into the working tree.
fn copy_sources(
    work: &Path,
    context: &Path,
    sources: &[String],
    dest: &str,
    line: usize,
) -> Result<(), BuildError> {
    // As in a Dockerfile: a single file to a destination without a trailing slash is written
    // to that path. Otherwise the destination is a directory, and a directory source has its
    // contents copied into it.
    let dest_path = work.join(dest.trim_start_matches('/'));
    let dest_is_dir = sources.len() > 1 || dest.ends_with('/');
    for src in sources {
        let from = context.join(src);
        if !from.exists() {
            return Err(BuildError::MissingSource {
                line,
                path: src.clone(),
            });
        }
        if from.is_dir() {
            copy_tree(&from, &dest_path)?;
            continue;
        }
        let to = if dest_is_dir {
            dest_path.join(from.file_name().unwrap_or_default())
        } else {
            dest_path.clone()
        };
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent).map_err(|e| io_err("create", parent, e))?;
        }
        fs::copy(&from, &to).map_err(|e| io_err("copy", &from, e))?;
    }
    Ok(())
}

/// The result of looking a step up in the cache.
enum Replay {
    /// No usable entry: the step must run.
    Miss,
    /// The step's result is in the cache. It holds the layer, if the step wrote one.
    Hit(Option<LayerRecord>),
}

/// Looks up a step. On a hit the stored layer is applied to the working tree, and a layer
/// that is missing from the store counts as a miss.
fn replay(
    cache: &LayerCache,
    key: &Sha256Digest,
    store: &BlobStore,
    work: &Path,
) -> Result<Replay, BuildError> {
    match cache.get(key) {
        Some(CacheEntry::NoChange) => Ok(Replay::Hit(None)),
        Some(CacheEntry::Layer(digest)) if store.contains(&digest) => {
            let file = store
                .open_blob(&digest)
                .map_err(|e| BuildError::Store(e.to_string()))?;
            let size = file
                .metadata()
                .map_err(|e| io_err("stat", &store.blob_path(&digest), e))?
                .len();
            cache::apply_layer(file, work).map_err(|e| io_err("apply", work, e))?;
            Ok(Replay::Hit(Some(LayerRecord {
                digest,
                size,
                diff_id: digest,
            })))
        }
        _ => Ok(Replay::Miss),
    }
}

/// Writes a JSON document into the store and returns its digest.
fn put_document(store: &BlobStore, bytes: &[u8]) -> Result<Sha256Digest, BuildError> {
    store
        .write_verified(bytes, None)
        .map_err(|e| BuildError::Store(e.to_string()))
}

/// The OCI name of the host architecture.
fn oci_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    }
}

/// Writes the image config and manifest for a build into the store. Returns the config and
/// manifest digests.
fn assemble(
    store: &BlobStore,
    config: &ImageConfig,
    layers: &[LayerRecord],
) -> Result<(Sha256Digest, Sha256Digest), BuildError> {
    let mut inner = serde_json::Map::new();
    if !config.env.is_empty() {
        inner.insert("Env".into(), serde_json::json!(config.env));
    }
    if !config.cmd.is_empty() {
        inner.insert("Cmd".into(), serde_json::json!(config.cmd));
    }
    if !config.entrypoint.is_empty() {
        inner.insert("Entrypoint".into(), serde_json::json!(config.entrypoint));
    }
    let diff_ids: Vec<String> = layers.iter().map(|l| l.diff_id.to_string()).collect();
    let image = serde_json::json!({
        "architecture": oci_arch(),
        "os": "linux",
        "config": inner,
        "rootfs": { "type": "layers", "diff_ids": diff_ids },
        "history": []
    });
    let image_bytes = serde_json::to_vec(&image).map_err(|e| BuildError::Store(e.to_string()))?;
    let config_digest = put_document(store, &image_bytes)?;

    let layer_descriptors: Vec<serde_json::Value> = layers
        .iter()
        .map(|l| {
            serde_json::json!({
                "mediaType": OCI_LAYER,
                "digest": l.digest.to_string(),
                "size": l.size
            })
        })
        .collect();
    let manifest = serde_json::json!({
        "schemaVersion": 2,
        "mediaType": OCI_MANIFEST,
        "config": {
            "mediaType": OCI_CONFIG,
            "digest": config_digest.to_string(),
            "size": image_bytes.len()
        },
        "layers": layer_descriptors
    });
    let manifest_bytes =
        serde_json::to_vec(&manifest).map_err(|e| BuildError::Store(e.to_string()))?;
    let manifest_digest = put_document(store, &manifest_bytes)?;
    Ok((config_digest, manifest_digest))
}

/// Runs the steps of a parsed recipe.
///
/// `base` is a directory holding the base image's rootfs. `context` holds the COPY
/// sources. `state` is a scratch directory for the working tree and the runtime's state.
/// `shim` is the cask-shim binary, which RUN steps need. The build cache lives in the
/// store's root, under `build-cache`.
pub fn build(
    steps: &[Step],
    base: &Path,
    context: &Path,
    store: &BlobStore,
    state: &Path,
    shim: &Path,
) -> Result<BuildOutput, BuildError> {
    build_observed(steps, base, context, store, state, shim, &mut |_, _| {})
}

/// Like [`build`], and calls `observe` once for each instruction after FROM, when it
/// finishes. This is how the CLI prints progress.
pub fn build_observed(
    steps: &[Step],
    base: &Path,
    context: &Path,
    store: &BlobStore,
    state: &Path,
    shim: &Path,
    observe: &mut dyn FnMut(&Step, StepOutcome),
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

    let cache_dir = store.root().join("build-cache");
    let cache = LayerCache::open(&cache_dir).map_err(|e| io_err("open", &cache_dir, e))?;

    // The chain starts at the base. Each keyed step's key becomes the parent of the next, so
    // a key depends on everything before it in the build.
    let mut chain = base_digest;
    let mut config = ImageConfig::default();
    let mut layers = Vec::new();
    let mut cache_hits = 0;
    let mut runs = 0;
    for step in steps {
        let text = format!("{:?}", step.instruction);
        // Config steps change no files, so they have no key. COPY and RUN do: a RUN's key
        // includes the environment it will see.
        let extra = match &step.instruction {
            Instruction::From(_) => return Err(BuildError::MissingFrom),
            Instruction::Env(pairs) => {
                for (k, v) in pairs {
                    config.env.retain(|e| !e.starts_with(&format!("{k}=")));
                    config.env.push(format!("{k}={v}"));
                }
                None
            }
            Instruction::Cmd(form) => {
                config.cmd = form_args(form);
                None
            }
            Instruction::Entrypoint(form) => {
                config.entrypoint = form_args(form);
                None
            }
            Instruction::Copy { sources, .. } => Some(sources_digest(context, sources, step.line)?),
            Instruction::Run(_) => Some(digest_of(&config.env.join("\n"))),
        };
        let Some(extra) = extra else {
            observe(step, StepOutcome::Config);
            continue;
        };

        let key = step_key(&chain, &text, &extra);
        chain = key;
        match replay(&cache, &key, store, &work)? {
            Replay::Hit(layer) => {
                cache_hits += 1;
                layers.extend(layer);
                observe(step, StepOutcome::Cached);
            }
            Replay::Miss => {
                let before = manifest(&work)?;
                match &step.instruction {
                    Instruction::Copy { sources, dest } => {
                        copy_sources(&work, context, sources, dest, step.line)?;
                    }
                    Instruction::Run(form) => {
                        run_step(&work, state, form, &config.env, step.line, shim)?;
                        runs += 1;
                    }
                    _ => unreachable!("only COPY and RUN steps have a key"),
                }
                let after = manifest(&work)?;
                let layer = commit(store, &before, &after, &work)?;
                let entry = match &layer {
                    Some(l) => CacheEntry::Layer(l.digest),
                    None => CacheEntry::NoChange,
                };
                cache
                    .put(&key, &entry)
                    .map_err(|e| io_err("cache", &cache_dir, e))?;
                layers.extend(layer);
                observe(step, StepOutcome::Ran);
            }
        }
    }

    let (config_digest, manifest_digest) = assemble(store, &config, &layers)?;
    let _ = fs::remove_dir_all(&work);
    Ok(BuildOutput {
        base_digest,
        layers,
        config,
        config_digest,
        manifest_digest,
        cache_hits,
        runs,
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
