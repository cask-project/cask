//! Namespace setup (whitepaper section 4.1): unshare the bundle's namespaces, map IDs
//! for rootless mode, and join an existing network namespace.
//!
//! The syscalls go through `nix`, which keeps this module free of `unsafe`. The
//! kind mapping is portable. The syscall functions exist only on Linux.

use std::fmt;

/// A namespace type from the OCI spec's `linux.namespaces[].type`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NamespaceKind {
    /// PID namespace.
    Pid,
    /// Network namespace.
    Network,
    /// Mount namespace.
    Mount,
    /// IPC namespace.
    Ipc,
    /// UTS namespace (hostname and domain name).
    Uts,
    /// User namespace.
    User,
    /// Cgroup namespace.
    Cgroup,
    /// Time namespace.
    Time,
}

impl NamespaceKind {
    /// Parses an OCI namespace type name.
    pub fn from_oci_name(name: &str) -> Option<Self> {
        Some(match name {
            "pid" => Self::Pid,
            "network" => Self::Network,
            "mount" => Self::Mount,
            "ipc" => Self::Ipc,
            "uts" => Self::Uts,
            "user" => Self::User,
            "cgroup" => Self::Cgroup,
            "time" => Self::Time,
            _ => return None,
        })
    }

    /// The name of this namespace's entry under `/proc/<pid>/ns`.
    pub fn proc_name(self) -> &'static str {
        match self {
            Self::Pid => "pid",
            Self::Network => "net",
            Self::Mount => "mnt",
            Self::Ipc => "ipc",
            Self::Uts => "uts",
            Self::User => "user",
            Self::Cgroup => "cgroup",
            Self::Time => "time",
        }
    }
}

impl fmt::Display for NamespaceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.proc_name())
    }
}

/// Errors from namespace setup.
#[derive(Debug, thiserror::Error)]
pub enum NamespaceError {
    /// A syscall or file operation failed.
    #[error("{op} failed: {source}")]
    Sys {
        /// The operation that failed.
        op: &'static str,
        /// The underlying OS error.
        #[source]
        source: std::io::Error,
    },
    /// Namespace operations are only available on Linux.
    #[error("namespace setup is only supported on Linux")]
    Unsupported,
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{NamespaceError, NamespaceKind};
    use nix::sched::{CloneFlags, setns, unshare};
    use std::fs::{File, OpenOptions};
    use std::io::Write;
    use std::path::Path;

    fn sys(op: &'static str, e: nix::errno::Errno) -> NamespaceError {
        NamespaceError::Sys {
            op,
            source: std::io::Error::from(e),
        }
    }

    fn flag(kind: NamespaceKind) -> CloneFlags {
        match kind {
            NamespaceKind::Pid => CloneFlags::CLONE_NEWPID,
            NamespaceKind::Network => CloneFlags::CLONE_NEWNET,
            NamespaceKind::Mount => CloneFlags::CLONE_NEWNS,
            NamespaceKind::Ipc => CloneFlags::CLONE_NEWIPC,
            NamespaceKind::Uts => CloneFlags::CLONE_NEWUTS,
            NamespaceKind::User => CloneFlags::CLONE_NEWUSER,
            NamespaceKind::Cgroup => CloneFlags::CLONE_NEWCGROUP,
            // CLONE_NEWTIME (0x80) is not named in nix 0.32, so use the kernel value.
            NamespaceKind::Time => CloneFlags::from_bits_retain(0x0000_0080),
        }
    }

    /// Unshares the given namespaces in the calling process.
    ///
    /// A PID namespace applies to children created after this call. A user
    /// namespace requires a single-threaded caller.
    pub fn unshare_namespaces(kinds: &[NamespaceKind]) -> Result<(), NamespaceError> {
        let flags = kinds
            .iter()
            .fold(CloneFlags::empty(), |acc, k| acc | flag(*k));
        unshare(flags).map_err(|e| sys("unshare", e))
    }

    /// Maps uid 0 and gid 0 inside a new user namespace to the given host IDs.
    ///
    /// Call this after unsharing `User`, and pass the IDs the process had before the
    /// unshare. Inside the new namespace, `getuid()` and `getgid()` return the
    /// unmapped overflow IDs. `setgroups` is denied first, as the kernel requires for
    /// unprivileged gid maps.
    pub fn map_rootless_ids(host_uid: u32, host_gid: u32) -> Result<(), NamespaceError> {
        write_proc("setgroups", "deny\n")?;
        write_proc("uid_map", &format!("0 {host_uid} 1\n"))?;
        write_proc("gid_map", &format!("0 {host_gid} 1\n"))?;
        Ok(())
    }

    fn write_proc(name: &'static str, content: &str) -> Result<(), NamespaceError> {
        let path = format!("/proc/self/{name}");
        let mut f = OpenOptions::new()
            .write(true)
            .open(&path)
            .map_err(|source| NamespaceError::Sys { op: "open", source })?;
        f.write_all(content.as_bytes())
            .map_err(|source| NamespaceError::Sys {
                op: "write",
                source,
            })
    }

    /// Joins the network namespace at `path` (for example `/proc/<pid>/ns/net`).
    ///
    /// cask-net configures the namespace from the host side (V4-2). The runtime only joins it here.
    pub fn join_network_namespace(path: &Path) -> Result<(), NamespaceError> {
        let file = File::open(path).map_err(|source| NamespaceError::Sys { op: "open", source })?;
        setns(&file, CloneFlags::CLONE_NEWNET).map_err(|e| sys("setns", e))
    }
}

#[cfg(target_os = "linux")]
pub use linux::{join_network_namespace, map_rootless_ids, unshare_namespaces};

/// Unshares the given namespaces. Not available on this platform.
#[cfg(not(target_os = "linux"))]
pub fn unshare_namespaces(_kinds: &[NamespaceKind]) -> Result<(), NamespaceError> {
    Err(NamespaceError::Unsupported)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oci_names_round_trip_through_proc_names() {
        for (oci, proc_name) in [
            ("pid", "pid"),
            ("network", "net"),
            ("mount", "mnt"),
            ("ipc", "ipc"),
            ("uts", "uts"),
            ("user", "user"),
            ("cgroup", "cgroup"),
            ("time", "time"),
        ] {
            let kind = NamespaceKind::from_oci_name(oci).unwrap();
            assert_eq!(kind.proc_name(), proc_name);
        }
    }

    #[test]
    fn unknown_names_are_rejected() {
        assert_eq!(NamespaceKind::from_oci_name("bogus"), None);
        assert_eq!(NamespaceKind::from_oci_name("mnt"), None);
    }
}
