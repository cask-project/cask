//! Root filesystem setup (whitepaper section 4.1): make the bundle rootfs the
//! container root, apply the bundle's bind mounts, mount `/proc` and `/dev`, apply
//! the masked and read-only paths, then `pivot_root` and detach the old root.
//!
//! Must run inside a private mount namespace, so the changes never reach the host.
//! Linux only. The syscalls go through `nix`, so this module has no `unsafe`.

use std::path::PathBuf;

/// A bind mount from the host into the container.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BindMount {
    /// Host path to bind.
    pub source: PathBuf,
    /// Absolute path inside the container.
    pub destination: PathBuf,
    /// Whether the mount is read-only inside the container.
    pub read_only: bool,
}

/// Paths the container must not see or write, from the bundle's `linux.maskedPaths`
/// and `linux.readonlyPaths`. Both are absolute paths inside the container. Paths
/// that do not exist are skipped, as the OCI spec requires.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Protections {
    /// Hidden. A masked file is replaced by an empty file. A masked directory is replaced by an empty read-only one.
    pub masked: Vec<PathBuf>,
    /// Remounted read-only.
    pub readonly: Vec<PathBuf>,
}

/// Errors from root filesystem setup.
#[derive(Debug, thiserror::Error)]
pub enum RootfsError {
    /// A mount, pivot or file operation failed.
    #[error("{op} failed for {path}: {source}")]
    Sys {
        /// The operation that failed.
        op: &'static str,
        /// The path involved.
        path: PathBuf,
        /// The underlying OS error.
        #[source]
        source: std::io::Error,
    },
    /// A bind-mount destination, or a masked or read-only path, is not absolute.
    #[error("path {0} must be absolute")]
    RelativeDestination(PathBuf),
    /// Root filesystem setup is only supported on Linux.
    #[error("root filesystem setup is only supported on Linux")]
    Unsupported,
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{BindMount, Protections, RootfsError};
    use nix::mount::{MntFlags, MsFlags, mount, umount2};
    use nix::unistd::{chdir, pivot_root};
    use std::fs;
    use std::path::{Path, PathBuf};

    /// Name of the directory where the old root is parked before it is detached.
    const PUT_OLD: &str = ".cask-old-root";

    fn sys<T>(
        op: &'static str,
        path: &Path,
        r: Result<T, std::io::Error>,
    ) -> Result<T, RootfsError> {
        r.map_err(|source| RootfsError::Sys {
            op,
            path: path.to_path_buf(),
            source,
        })
    }

    fn nix_sys<T>(op: &'static str, path: &Path, r: nix::Result<T>) -> Result<T, RootfsError> {
        r.map_err(|e| RootfsError::Sys {
            op,
            path: path.to_path_buf(),
            source: e.into(),
        })
    }

    /// The path under `rootfs` for an absolute path inside the container.
    fn inside(rootfs: &Path, path: &Path) -> Result<PathBuf, RootfsError> {
        let rel = path
            .strip_prefix("/")
            .map_err(|_| RootfsError::RelativeDestination(path.to_path_buf()))?;
        Ok(rootfs.join(rel))
    }

    /// Hides `path` inside the container, if it exists.
    fn mask(rootfs: &Path, path: &Path) -> Result<(), RootfsError> {
        let target = inside(rootfs, path)?;
        let none: Option<&str> = None;
        if !target.exists() {
            return Ok(());
        }
        if target.is_dir() {
            // An empty tmpfs, mounted read-only, hides the directory's contents.
            nix_sys(
                "mask directory",
                &target,
                mount(
                    Some("tmpfs"),
                    &target,
                    Some("tmpfs"),
                    MsFlags::MS_RDONLY,
                    none,
                ),
            )
        } else {
            // Binding /dev/null over a file hides its contents.
            nix_sys(
                "mask file",
                &target,
                mount(Some("/dev/null"), &target, none, MsFlags::MS_BIND, none),
            )
        }
    }

    /// Remounts `path` inside the container read-only, if it exists.
    fn read_only(rootfs: &Path, path: &Path) -> Result<(), RootfsError> {
        let target = inside(rootfs, path)?;
        let none: Option<&str> = None;
        if !target.exists() {
            return Ok(());
        }
        nix_sys(
            "bind read-only path",
            &target,
            mount(
                Some(&target),
                &target,
                none,
                MsFlags::MS_BIND | MsFlags::MS_REC,
                none,
            ),
        )?;
        nix_sys(
            "remount read-only",
            &target,
            mount(
                none,
                &target,
                none,
                MsFlags::MS_BIND | MsFlags::MS_REMOUNT | MsFlags::MS_RDONLY | MsFlags::MS_REC,
                none,
            ),
        )
    }

    /// Makes `rootfs` the root of the calling process and applies `binds` and `protections`.
    ///
    /// Steps: mark the mount tree private, bind the rootfs onto itself, apply the
    /// bind mounts, mount `/proc` and a tmpfs `/dev`, apply the masked and read-only
    /// paths, then `pivot_root` and detach the old root. Afterwards the process's
    /// `/` is the bundle rootfs.
    pub fn pivot_into_rootfs(
        rootfs: &Path,
        binds: &[BindMount],
        protections: &Protections,
    ) -> Result<(), RootfsError> {
        let none: Option<&str> = None;

        // Stop mount events from propagating back to the host.
        nix_sys(
            "mount --make-rprivate",
            Path::new("/"),
            mount(none, "/", none, MsFlags::MS_REC | MsFlags::MS_PRIVATE, none),
        )?;

        // pivot_root needs the new root to be a mount point.
        nix_sys(
            "bind rootfs",
            rootfs,
            mount(
                Some(rootfs),
                rootfs,
                none,
                MsFlags::MS_BIND | MsFlags::MS_REC,
                none,
            ),
        )?;

        for bind in binds {
            let target = inside(rootfs, &bind.destination)?;
            sys("create mount point", &target, fs::create_dir_all(&target))?;
            nix_sys(
                "bind mount",
                &bind.source,
                mount(
                    Some(&bind.source),
                    &target,
                    none,
                    MsFlags::MS_BIND | MsFlags::MS_REC,
                    none,
                ),
            )?;
            if bind.read_only {
                let flags =
                    MsFlags::MS_BIND | MsFlags::MS_REMOUNT | MsFlags::MS_RDONLY | MsFlags::MS_REC;
                nix_sys(
                    "remount read-only",
                    &target,
                    mount(none, &target, none, flags, none),
                )?;
            }
        }

        let proc_dir = rootfs.join("proc");
        sys("create /proc", &proc_dir, fs::create_dir_all(&proc_dir))?;
        nix_sys(
            "mount /proc",
            &proc_dir,
            mount(
                Some("proc"),
                &proc_dir,
                Some("proc"),
                MsFlags::MS_NOSUID | MsFlags::MS_NODEV | MsFlags::MS_NOEXEC,
                none,
            ),
        )?;

        let dev_dir = rootfs.join("dev");
        sys("create /dev", &dev_dir, fs::create_dir_all(&dev_dir))?;
        nix_sys(
            "mount /dev",
            &dev_dir,
            mount(
                Some("tmpfs"),
                &dev_dir,
                Some("tmpfs"),
                MsFlags::MS_NOSUID | MsFlags::MS_STRICTATIME,
                Some("mode=755"),
            ),
        )?;

        for path in &protections.masked {
            mask(rootfs, path)?;
        }
        for path in &protections.readonly {
            read_only(rootfs, path)?;
        }

        let put_old = rootfs.join(PUT_OLD);
        sys(
            "create old-root directory",
            &put_old,
            fs::create_dir_all(&put_old),
        )?;
        nix_sys("pivot_root", rootfs, pivot_root(rootfs, &put_old))?;
        nix_sys("chdir /", Path::new("/"), chdir("/"))?;

        let old = Path::new("/").join(PUT_OLD);
        nix_sys("detach old root", &old, umount2(&old, MntFlags::MNT_DETACH))?;
        sys("remove old-root directory", &old, fs::remove_dir(&old))?;
        Ok(())
    }
}

#[cfg(target_os = "linux")]
pub use linux::pivot_into_rootfs;

/// Sets up the root filesystem. Not available on this platform.
#[cfg(not(target_os = "linux"))]
pub fn pivot_into_rootfs(
    _rootfs: &std::path::Path,
    _binds: &[BindMount],
    _protections: &Protections,
) -> Result<(), RootfsError> {
    Err(RootfsError::Unsupported)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bind_mount_fields_are_plain_data() {
        let b = BindMount {
            source: PathBuf::from("/src"),
            destination: PathBuf::from("/data"),
            read_only: true,
        };
        assert!(b.read_only);
        assert_eq!(b.destination, PathBuf::from("/data"));
    }

    #[test]
    fn protections_default_to_nothing() {
        assert_eq!(
            Protections::default(),
            Protections {
                masked: vec![],
                readonly: vec![]
            }
        );
    }
}
