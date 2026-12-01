//! Overlay backends (whitepaper sections 4.6 and 11, rootless overlayfs).
//!
//! The kernel's overlayfs is used when the kernel is 5.11 or newer and lists `overlay` in
//! /proc/filesystems. Otherwise `fuse-overlayfs` is used, if it is installed. Both sit
//! behind [`OverlayBackend`], so other filesystems (btrfs, ZFS) can be added later.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use cask_core::kernel::{check_minimum_kernel, running_kernel_release};

use crate::{Snapshot, SnapshotError};

/// Mounts and unmounts a snapshot's merged view.
pub trait OverlayBackend {
    /// A short name for logs and tests: "kernel" or "fuse-overlayfs".
    fn name(&self) -> &'static str;
    /// Mounts the snapshot's overlay at its merged directory.
    fn mount(&self, snap: &Snapshot) -> Result<(), SnapshotError>;
    /// Unmounts the merged view. The upper directory keeps its changes.
    fn unmount(&self, snap: &Snapshot) -> Result<(), SnapshotError>;
}

/// The kernel's overlayfs.
pub struct KernelOverlay;

impl OverlayBackend for KernelOverlay {
    fn name(&self) -> &'static str {
        "kernel"
    }
    fn mount(&self, snap: &Snapshot) -> Result<(), SnapshotError> {
        #[cfg(target_os = "linux")]
        return snap.mount();
        #[cfg(not(target_os = "linux"))]
        Err(SnapshotError::Mount {
            op: "mount overlay",
            path: snap.merged.clone(),
            message: "overlayfs requires Linux".into(),
        })
    }
    fn unmount(&self, snap: &Snapshot) -> Result<(), SnapshotError> {
        #[cfg(target_os = "linux")]
        return snap.unmount();
        #[cfg(not(target_os = "linux"))]
        Err(SnapshotError::Mount {
            op: "unmount overlay",
            path: snap.merged.clone(),
            message: "overlayfs requires Linux".into(),
        })
    }
}

/// A userspace overlay, run through `fuse-overlayfs`.
pub struct FuseOverlay {
    binary: PathBuf,
}

impl FuseOverlay {
    /// A backend that runs the `fuse-overlayfs` binary at `binary`.
    pub fn new(binary: impl Into<PathBuf>) -> Self {
        Self {
            binary: binary.into(),
        }
    }
}

fn run(op: &'static str, path: &Path, mut cmd: Command) -> Result<(), SnapshotError> {
    let out = cmd.output().map_err(|e| SnapshotError::Mount {
        op,
        path: path.to_path_buf(),
        message: e.to_string(),
    })?;
    if out.status.success() {
        Ok(())
    } else {
        Err(SnapshotError::Mount {
            op,
            path: path.to_path_buf(),
            message: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        })
    }
}

impl OverlayBackend for FuseOverlay {
    fn name(&self) -> &'static str {
        "fuse-overlayfs"
    }
    fn mount(&self, snap: &Snapshot) -> Result<(), SnapshotError> {
        let lower = snap
            .lowers
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(":");
        let opts = format!(
            "lowerdir={},upperdir={},workdir={}",
            lower,
            snap.upper.display(),
            snap.work.display()
        );
        let mut cmd = Command::new(&self.binary);
        cmd.arg("-o").arg(opts).arg(&snap.merged);
        run("mount fuse-overlayfs", &snap.merged, cmd)
    }
    fn unmount(&self, snap: &Snapshot) -> Result<(), SnapshotError> {
        // fusermount3 is the current name, and fusermount the older one.
        for tool in ["fusermount3", "fusermount"] {
            let mut cmd = Command::new(tool);
            cmd.arg("-u").arg(&snap.merged);
            if run("unmount fuse-overlayfs", &snap.merged, cmd).is_ok() {
                return Ok(());
            }
        }
        Err(SnapshotError::Mount {
            op: "unmount fuse-overlayfs",
            path: snap.merged.clone(),
            message: "neither fusermount3 nor fusermount could unmount it".into(),
        })
    }
}

/// Whether the kernel's overlayfs can be used here: kernel 5.11 or newer, with overlay
/// listed in /proc/filesystems.
pub fn kernel_overlay_usable() -> bool {
    let Some(release) = running_kernel_release() else {
        return false;
    };
    if check_minimum_kernel(&release).is_err() {
        return false;
    }
    fs::read_to_string("/proc/filesystems")
        .map(|text| {
            text.lines()
                .any(|l| l.split_whitespace().last() == Some("overlay"))
        })
        .unwrap_or(false)
}

/// Finds an executable named `name` on PATH.
pub fn find_on_path(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH")?
        .to_string_lossy()
        .split(':')
        .map(|dir| Path::new(dir).join(name))
        .find(|p| p.is_file())
}

/// Chooses a backend. The kernel's overlayfs is used when usable, unless `force_fuse` is
/// set. Otherwise `fuse-overlayfs` is used, if it is on PATH.
pub fn select_backend(force_fuse: bool) -> Result<Box<dyn OverlayBackend>, SnapshotError> {
    if !force_fuse && kernel_overlay_usable() {
        return Ok(Box::new(KernelOverlay));
    }
    match find_on_path("fuse-overlayfs") {
        Some(bin) => Ok(Box::new(FuseOverlay::new(bin))),
        None => Err(SnapshotError::Mount {
            op: "select overlay backend",
            path: PathBuf::from("fuse-overlayfs"),
            message: "kernel overlayfs is unavailable and fuse-overlayfs is not installed".into(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_on_path_returns_none_for_a_missing_program() {
        assert!(find_on_path("cask-no-such-program-xyz").is_none());
    }

    #[test]
    fn forced_fuse_without_the_binary_is_an_error() {
        // Only meaningful when fuse-overlayfs is absent, so check the error shape otherwise.
        if find_on_path("fuse-overlayfs").is_none() {
            assert!(select_backend(true).is_err());
        }
    }
}
