//! `cask run --image`: a container's root is a snapshot over the image's cached rootfs
//! (whitepaper section 4.6). Writes land in the snapshot's upper directory, so the image and
//! later containers never see them. The snapshot is unmounted when the container is removed.

use std::fs;
use std::path::{Path, PathBuf};

use cask_build::{container_config, rootfs_for};
use cask_content::{BlobStore, RefStore, Reference};
use cask_snapshot::{Snapshot, SnapshotStore};

/// A prepared bundle, and the snapshot it runs on. Dropping it unmounts the snapshot.
pub struct ImageBundle {
    /// The bundle directory, holding `config.json`.
    pub bundle: PathBuf,
    snapshot: Option<Snapshot>,
}

impl ImageBundle {
    /// Keeps the snapshot mounted after this value is dropped, for a detached container that
    /// is still running. The mount stays until the snapshot is removed.
    pub fn keep_mounted(mut self) {
        self.snapshot = None;
    }
}

impl Drop for ImageBundle {
    fn drop(&mut self) {
        if let Some(snapshot) = self.snapshot.take() {
            let _ = snapshot.unmount();
        }
    }
}

/// Prepares a bundle for `image`, a local tag. `args` replaces the image's command when not
/// empty. `root` is the runtime state root, and `store_root` the content store.
pub fn prepare(
    root: &Path,
    store_root: &Path,
    image: &str,
    args: &[String],
    id: &str,
) -> Result<ImageBundle, String> {
    let store = BlobStore::open(store_root).map_err(|e| e.to_string())?;
    let refs = RefStore::open(store_root).map_err(|e| e.to_string())?;
    let reference = Reference::parse(image).map_err(|e| e.to_string())?;
    let digest = refs
        .get(&reference)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("no image {image}: pull it or build it first"))?;
    let lower =
        rootfs_for(&store, &digest, &store_root.join("rootfs-cache")).map_err(|e| e.to_string())?;

    let snapshots = SnapshotStore::open(root.join("snapshots")).map_err(|e| e.to_string())?;
    let snapshot = snapshots
        .create(id, vec![lower.clone()])
        .map_err(|e| e.to_string())?;
    snapshot.mount().map_err(|e| e.to_string())?;
    let merged = snapshot.merged.clone();
    // From here on, the guard unmounts the snapshot if anything below fails.
    let mut guard = ImageBundle {
        bundle: PathBuf::new(),
        snapshot: Some(snapshot),
    };

    let config =
        container_config(&store, &digest, &lower, &merged, args).map_err(|e| e.to_string())?;
    let bundle = root.join("bundles").join(id);
    fs::create_dir_all(&bundle).map_err(|e| e.to_string())?;
    fs::write(bundle.join("config.json"), config.to_string()).map_err(|e| e.to_string())?;
    guard.bundle = bundle;
    Ok(guard)
}
