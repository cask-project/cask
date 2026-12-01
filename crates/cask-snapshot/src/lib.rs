//! cask-snapshot: the root filesystem for each container (whitepaper sections 4.6 and 11).
//!
//! Layers are unpacked into directories. A container's writable snapshot is an overlayfs
//! mount: the layers are the lower directories, and the snapshot's upper and work
//! directories hold its changes. Snapshots chain: a child's lower directories are its
//! parent's upper directory, followed by the parent's lowers. Chain IDs follow the OCI
//! definition. The first layer's chain ID is its diff ID. Each later one is the SHA-256 of
//! the parent's chain ID, a space, and its diff ID.
//!
//! Mounting needs Linux, a mount namespace, and kernel 5.11 or later for overlayfs in a
//! user namespace. `unsafe` is not used here.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

pub mod backend;
pub mod volumes;

use cask_content::Compression;
use cask_core::Sha256Digest;
use sha2::{Digest, Sha256};

/// The chain ID of a stack of layers, as the OCI image spec defines it.
pub type ChainId = Sha256Digest;

/// Computes the chain ID of a layer from its parent's chain ID and its own diff ID.
pub fn chain_id(parent: Option<&ChainId>, diff_id: &Sha256Digest) -> ChainId {
    match parent {
        None => *diff_id,
        Some(parent) => {
            let input = format!("{parent} {diff_id}");
            Sha256Digest::from_bytes(Sha256::digest(input.as_bytes()).into())
        }
    }
}

/// Errors from snapshot operations.
#[derive(Debug, thiserror::Error)]
pub enum SnapshotError {
    /// A file or directory operation failed.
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
    /// A mount or unmount failed.
    #[error("{op} {path}: {message}")]
    Mount {
        /// The operation that failed.
        op: &'static str,
        /// The mount point.
        path: PathBuf,
        /// The underlying error.
        message: String,
    },
}

fn io_err(op: &'static str, path: &Path, source: io::Error) -> SnapshotError {
    SnapshotError::Io {
        op,
        path: path.to_path_buf(),
        source,
    }
}

/// Unpacks a layer blob into `dest`.
pub fn unpack_layer(
    blob: &Path,
    compression: Compression,
    dest: &Path,
) -> Result<(), SnapshotError> {
    fs::create_dir_all(dest).map_err(|e| io_err("create", dest, e))?;
    let file = File::open(blob).map_err(|e| io_err("open", blob, e))?;
    let reader: Box<dyn Read> = match compression {
        Compression::None => Box::new(file),
        Compression::Gzip => Box::new(flate2::read::GzDecoder::new(file)),
        Compression::Zstd => {
            Box::new(zstd::stream::read::Decoder::new(file).map_err(|e| io_err("zstd", blob, e))?)
        }
    };
    tar::Archive::new(reader)
        .unpack(dest)
        .map_err(|e| io_err("unpack", blob, e))
}

/// A writable snapshot: lower directories, plus the overlay's upper, work and merged dirs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// The snapshot's name, unique within its store.
    pub name: String,
    /// Lower directories, topmost first.
    pub lowers: Vec<PathBuf>,
    /// Where this snapshot's changes are written.
    pub upper: PathBuf,
    /// The overlay's work directory, on the same filesystem as `upper`.
    pub work: PathBuf,
    /// Where the merged view is mounted.
    pub merged: PathBuf,
}

/// Creates and chains snapshots under a root directory.
#[derive(Clone, Debug)]
pub struct SnapshotStore {
    root: PathBuf,
}

impl SnapshotStore {
    /// Opens a store under `root`.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, SnapshotError> {
        let root = root.into();
        fs::create_dir_all(&root).map_err(|e| io_err("create", &root, e))?;
        Ok(Self { root })
    }

    /// Creates a snapshot over the given lower directories, topmost first.
    pub fn create(&self, name: &str, lowers: Vec<PathBuf>) -> Result<Snapshot, SnapshotError> {
        let base = self.root.join(name);
        let snap = Snapshot {
            name: name.to_owned(),
            lowers,
            upper: base.join("upper"),
            work: base.join("work"),
            merged: base.join("merged"),
        };
        for dir in [&snap.upper, &snap.work, &snap.merged] {
            fs::create_dir_all(dir).map_err(|e| io_err("create", dir, e))?;
        }
        Ok(snap)
    }

    /// Creates a child snapshot. Its lowers are the parent's upper, then the parent's lowers.
    /// The parent should be unmounted first, so that its upper is complete.
    pub fn child_of(&self, parent: &Snapshot, name: &str) -> Result<Snapshot, SnapshotError> {
        let mut lowers = vec![parent.upper.clone()];
        lowers.extend(parent.lowers.iter().cloned());
        self.create(name, lowers)
    }
}

#[cfg(target_os = "linux")]
impl Snapshot {
    /// Mounts the overlay at `merged`.
    pub fn mount(&self) -> Result<(), SnapshotError> {
        use nix::mount::{MsFlags, mount};
        let lower = self
            .lowers
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(":");
        let data = format!(
            "lowerdir={},upperdir={},workdir={}",
            lower,
            self.upper.display(),
            self.work.display()
        );
        mount(
            Some("overlay"),
            &self.merged,
            Some("overlay"),
            MsFlags::empty(),
            Some(data.as_str()),
        )
        .map_err(|e| SnapshotError::Mount {
            op: "mount overlay",
            path: self.merged.clone(),
            message: e.to_string(),
        })
    }

    /// Unmounts the merged view. The upper directory keeps its changes.
    pub fn unmount(&self) -> Result<(), SnapshotError> {
        use nix::mount::{MntFlags, umount2};
        umount2(&self.merged, MntFlags::empty()).map_err(|e| SnapshotError::Mount {
            op: "unmount",
            path: self.merged.clone(),
            message: e.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_chain_id_is_the_diff_id() {
        let d = Sha256Digest::from_bytes([7; 32]);
        assert_eq!(chain_id(None, &d), d);
    }

    #[test]
    fn later_chain_ids_hash_parent_and_diff_id() {
        let parent = Sha256Digest::from_bytes([1; 32]);
        let diff = Sha256Digest::from_bytes([2; 32]);
        let got = chain_id(Some(&parent), &diff);
        let want =
            Sha256Digest::from_bytes(Sha256::digest(format!("{parent} {diff}").as_bytes()).into());
        assert_eq!(got, want);
        assert_ne!(got, diff);
    }

    #[test]
    fn unpacks_a_gzip_tar_layer() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let mut tar_bytes = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut tar_bytes);
            let data = b"hello";
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, "dir/file.txt", &data[..])
                .unwrap();
            builder.finish().unwrap();
        }
        let blob = dir.path().join("layer.tar.gz");
        let mut enc = flate2::write::GzEncoder::new(
            File::create(&blob).unwrap(),
            flate2::Compression::default(),
        );
        enc.write_all(&tar_bytes).unwrap();
        enc.finish().unwrap();

        let dest = dir.path().join("unpacked");
        unpack_layer(&blob, Compression::Gzip, &dest).unwrap();
        assert_eq!(
            fs::read_to_string(dest.join("dir/file.txt")).unwrap(),
            "hello"
        );
    }

    #[test]
    fn store_creates_the_overlay_directories() {
        let dir = tempfile::tempdir().unwrap();
        let store = SnapshotStore::open(dir.path()).unwrap();
        let snap = store.create("c1", vec![]).unwrap();
        assert!(snap.upper.is_dir() && snap.work.is_dir() && snap.merged.is_dir());
        let child = store.child_of(&snap, "c2").unwrap();
        assert_eq!(child.lowers[0], snap.upper);
    }
}
