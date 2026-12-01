//! Reading a stored image back into a rootfs (whitepaper section 4.8).
//!
//! A `FROM` of a tag materializes the tag's layers, in order, into a directory. Each layer
//! is decompressed according to its media type, and its whiteouts delete what they name.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use cask_content::BlobStore;
use cask_content::layers::{Compression, compression_of};
use cask_content::manifest::parse_manifest;
use cask_core::Sha256Digest;

use crate::cache::apply_layer;
use crate::executor::BuildError;

/// Writes the rootfs of the image with this manifest into `dest`. `dest` is created if it
/// does not exist, and its layers are applied over whatever it holds.
pub fn materialize(
    store: &BlobStore,
    manifest_digest: &Sha256Digest,
    dest: &Path,
) -> Result<(), BuildError> {
    let mut bytes = Vec::new();
    let mut manifest_file = store
        .open_blob(manifest_digest)
        .map_err(|e| BuildError::Image(format!("manifest {manifest_digest}: {e}")))?;
    manifest_file
        .read_to_end(&mut bytes)
        .map_err(|e| BuildError::Image(format!("manifest {manifest_digest}: {e}")))?;
    let manifest = parse_manifest(&bytes).map_err(|e| BuildError::Image(e.to_string()))?;
    fs::create_dir_all(dest)
        .map_err(|e| BuildError::Image(format!("create {}: {e}", dest.display())))?;

    for layer in manifest.layers() {
        let digest: Sha256Digest = layer
            .digest()
            .to_string()
            .parse()
            .map_err(|_| BuildError::Image(format!("bad layer digest {}", layer.digest())))?;
        let file = store
            .open_blob(&digest)
            .map_err(|e| BuildError::Image(format!("layer {digest}: {e}")))?;
        let media = layer.media_type().to_string();
        let result = match compression_of(&media) {
            Compression::None => apply_layer(file, dest),
            Compression::Gzip => apply_layer(flate2::read::GzDecoder::new(file), dest),
            Compression::Zstd => apply_layer(
                zstd::stream::read::Decoder::new(file)
                    .map_err(|e| BuildError::Image(format!("layer {digest}: {e}")))?,
                dest,
            ),
        };
        result.map_err(|e| BuildError::Image(format!("layer {digest}: {e}")))?;
    }
    Ok(())
}

/// Reads a whole blob from the store.
fn read_document(store: &BlobStore, digest: &Sha256Digest) -> Result<Vec<u8>, BuildError> {
    let mut bytes = Vec::new();
    let mut file = store
        .open_blob(digest)
        .map_err(|e| BuildError::Image(format!("blob {digest}: {e}")))?;
    file.read_to_end(&mut bytes)
        .map_err(|e| BuildError::Image(format!("blob {digest}: {e}")))?;
    Ok(bytes)
}

/// The rootfs of an image, materialized once under `cache_dir` and reused after that. The
/// directory is never written to after it is made: containers get a snapshot over it.
pub fn rootfs_for(
    store: &BlobStore,
    manifest_digest: &Sha256Digest,
    cache_dir: &Path,
) -> Result<PathBuf, BuildError> {
    let name = manifest_digest.to_string().replace(':', "-");
    let dir = cache_dir.join(&name);
    if dir.is_dir() {
        return Ok(dir);
    }
    fs::create_dir_all(cache_dir)
        .map_err(|e| BuildError::Image(format!("create {}: {e}", cache_dir.display())))?;
    // Build in a temporary directory and rename it into place, so a half-made rootfs is never
    // visible under its final name.
    let temp = cache_dir.join(format!(".{name}.tmp{}", std::process::id()));
    if temp.exists() {
        fs::remove_dir_all(&temp).map_err(|e| BuildError::Image(e.to_string()))?;
    }
    materialize(store, manifest_digest, &temp)?;
    match fs::rename(&temp, &dir) {
        Ok(()) => Ok(dir),
        // Another process made the same rootfs first, and it is complete.
        Err(_) if dir.is_dir() => {
            let _ = fs::remove_dir_all(&temp);
            Ok(dir)
        }
        Err(e) => Err(BuildError::Image(format!(
            "rename into {}: {e}",
            dir.display()
        ))),
    }
}

const DEFAULT_PATH: &str = "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// The OCI runtime config that runs an image's process.
///
/// The command is the image's entrypoint, followed by `args` when any are given and the
/// image's command otherwise. `lookup_root` holds the `/etc/passwd` and `/etc/group` used to
/// resolve a user name, and `root_path` is the container's root filesystem.
pub fn container_config(
    store: &BlobStore,
    manifest_digest: &Sha256Digest,
    lookup_root: &Path,
    root_path: &Path,
    args: &[String],
) -> Result<serde_json::Value, BuildError> {
    let manifest = parse_manifest(&read_document(store, manifest_digest)?)
        .map_err(|e| BuildError::Image(e.to_string()))?;
    let config_digest: Sha256Digest = manifest
        .config()
        .digest()
        .to_string()
        .parse()
        .map_err(|_| BuildError::Image("bad config digest".into()))?;
    let document: serde_json::Value =
        serde_json::from_slice(&read_document(store, &config_digest)?)
            .map_err(|e| BuildError::Image(format!("config: {e}")))?;
    let config = &document["config"];
    let strings = |key: &str| -> Vec<String> {
        config[key]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };

    let mut argv = strings("Entrypoint");
    if args.is_empty() {
        argv.extend(strings("Cmd"));
    } else {
        argv.extend(args.iter().cloned());
    }
    if argv.is_empty() {
        return Err(BuildError::Image(
            "the image has no command; give one after --".into(),
        ));
    }

    let mut env = strings("Env");
    if !env.iter().any(|e| e.starts_with("PATH=")) {
        env.insert(0, DEFAULT_PATH.to_owned());
    }
    let cwd = config["WorkingDir"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("/");
    let (uid, gid) = resolve_user(config["User"].as_str().unwrap_or(""), lookup_root)?;

    Ok(serde_json::json!({
        "ociVersion": "1.0.2",
        "process": {
            "terminal": false,
            "user": { "uid": uid, "gid": gid },
            "args": argv,
            "env": env,
            "cwd": cwd
        },
        "root": { "path": root_path.display().to_string(), "readonly": false },
        "mounts": [],
        "linux": {
            "namespaces": [
                { "type": "pid" }, { "type": "network" }, { "type": "ipc" },
                { "type": "uts" }, { "type": "mount" }
            ]
        }
    }))
}

/// The colon-separated lines of a database file in the image, such as `/etc/passwd`. A
/// missing file is an empty database.
fn read_db(root: &Path, relative: &str) -> Vec<Vec<String>> {
    fs::read_to_string(root.join(relative))
        .unwrap_or_default()
        .lines()
        .map(|line| line.split(':').map(str::to_owned).collect())
        .collect()
}

/// Resolves an image's `User` (`name`, `uid`, `name:group` or `uid:gid`) to numeric IDs. A
/// name is looked up in the image's `/etc/passwd` and `/etc/group`. An empty user is root.
fn resolve_user(spec: &str, root: &Path) -> Result<(u32, u32), BuildError> {
    if spec.is_empty() {
        return Ok((0, 0));
    }
    let (user, group) = match spec.split_once(':') {
        Some((user, group)) => (user, Some(group)),
        None => (spec, None),
    };
    let passwd = read_db(root, "etc/passwd");
    let missing =
        |what: &str, name: &str| BuildError::Image(format!("{what} {name} not found in the image"));
    let (uid, passwd_gid) = match user.parse::<u32>() {
        Ok(uid) => {
            let gid = passwd
                .iter()
                .find(|f| f.get(2).and_then(|u| u.parse::<u32>().ok()) == Some(uid))
                .and_then(|f| f.get(3)?.parse::<u32>().ok());
            (uid, gid)
        }
        Err(_) => {
            let fields = passwd
                .iter()
                .find(|f| f.first().map(String::as_str) == Some(user))
                .ok_or_else(|| missing("user", user))?;
            let uid = fields
                .get(2)
                .and_then(|u| u.parse::<u32>().ok())
                .ok_or_else(|| missing("user", user))?;
            (uid, fields.get(3).and_then(|g| g.parse::<u32>().ok()))
        }
    };
    let gid = match group {
        None => passwd_gid.unwrap_or(0),
        Some(group) => match group.parse::<u32>() {
            Ok(gid) => gid,
            Err(_) => read_db(root, "etc/group")
                .iter()
                .find(|f| f.first().map(String::as_str) == Some(group))
                .and_then(|f| f.get(2)?.parse::<u32>().ok())
                .ok_or_else(|| missing("group", group))?,
        },
    };
    Ok((uid, gid))
}
