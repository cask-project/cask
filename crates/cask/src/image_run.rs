//! `cask run --image`: a container's root starts from the image's cached rootfs (whitepaper
//! section 4.6), so the image and later containers never see a run's writes.
//!
//! On Linux the root is a snapshot over the cached rootfs. Writes land in the snapshot's upper
//! directory, and the snapshot is unmounted when the container is removed. On macOS there is no
//! overlay: the run gets a copy-on-write clone of the cached rootfs (APFS, through `cp -c`), and the
//! VM backend clones that again when it creates the container.

use std::fs;
use std::path::{Path, PathBuf};

use cask_build::{container_config, rootfs_for};
use cask_content::{BlobStore, RefStore, Reference};
#[cfg(target_os = "linux")]
use cask_snapshot::{Snapshot, SnapshotStore};

/// A prepared bundle. On Linux it runs on a snapshot, which is unmounted when this value drops.
pub struct ImageBundle {
    /// The bundle directory, holding `config.json`.
    pub bundle: PathBuf,
    #[cfg(target_os = "linux")]
    snapshot: Option<Snapshot>,
}

#[cfg(target_os = "linux")]
impl ImageBundle {
    /// Keeps the snapshot mounted after this value is dropped, for a detached container that
    /// is still running. The mount stays until the snapshot is removed.
    pub fn keep_mounted(mut self) {
        self.snapshot = None;
    }
}

#[cfg(target_os = "linux")]
impl Drop for ImageBundle {
    fn drop(&mut self) {
        if let Some(snapshot) = self.snapshot.take() {
            let _ = snapshot.unmount();
        }
    }
}

/// Prepares a bundle for `image`, a local tag. `args` replaces the image's command when not
/// empty. `root` is the runtime state root, and `store_root` the content store.
#[cfg(target_os = "linux")]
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

/// Prepares a bundle for `image` on macOS. The bundle's rootfs is a copy-on-write clone of the
/// image's cached rootfs, so this run's writes never reach the cache or the image.
#[cfg(target_os = "macos")]
pub fn prepare(
    root: &Path,
    store_root: &Path,
    image: &str,
    args: &[String],
    id: &str,
) -> Result<ImageBundle, String> {
    use std::process::Command;

    let store = BlobStore::open(store_root).map_err(|e| e.to_string())?;
    let refs = RefStore::open(store_root).map_err(|e| e.to_string())?;
    let reference = Reference::parse(image).map_err(|e| e.to_string())?;
    let digest = refs
        .get(&reference)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("no image {image}: pull it or build it first"))?;
    let lower =
        rootfs_for(&store, &digest, &store_root.join("rootfs-cache")).map_err(|e| e.to_string())?;

    let bundle = root.join("bundles").join(id);
    let rootfs = bundle.join("rootfs");
    fs::create_dir_all(&bundle).map_err(|e| e.to_string())?;
    let status = Command::new("cp")
        .arg("-c")
        .arg("-R")
        .arg(&lower)
        .arg(&rootfs)
        .status()
        .map_err(|e| format!("cp: {e}"))?;
    if !status.success() {
        return Err(format!("cp -c of the image rootfs failed: {status}"));
    }
    install_guest_init(&rootfs)?;
    let config =
        container_config(&store, &digest, &lower, &rootfs, args).map_err(|e| e.to_string())?;
    fs::write(bundle.join("config.json"), config.to_string()).map_err(|e| e.to_string())?;
    Ok(ImageBundle { bundle })
}

/// Copies the guest init into a run's rootfs. The VM runs it as its init, at a fixed path. An
/// image does not carry it, so it comes from `CASK_GUEST_INIT`, or from next to the `cask`
/// binary. `scripts/build-guest-init.sh` builds it.
#[cfg(target_os = "macos")]
fn install_guest_init(rootfs: &Path) -> Result<(), String> {
    let source = match std::env::var_os("CASK_GUEST_INIT") {
        Some(path) => PathBuf::from(path),
        None => std::env::current_exe()
            .map_err(|e| e.to_string())?
            .with_file_name("cask-guest-init"),
    };
    if !source.is_file() {
        return Err(format!(
            "the guest init is missing at {}; set CASK_GUEST_INIT (scripts/build-guest-init.sh builds it)",
            source.display()
        ));
    }
    let target = rootfs.join("usr/local/bin/cask-guest-init");
    let parent = target
        .parent()
        .ok_or("the guest init path has no directory")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    fs::copy(&source, &target).map_err(|e| e.to_string())?;
    Ok(())
}
