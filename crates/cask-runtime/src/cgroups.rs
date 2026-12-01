//! cgroup v2 resource limits (whitepaper section 4.1): create a per-container cgroup,
//! write the bundle's memory, CPU and pids limits, and move the container's init into it.
//!
//! Plain filesystem operations under `/sys/fs/cgroup`, so the module has no `unsafe`.
//! The limits do not depend on the platform. Creating the cgroup needs a delegated
//! hierarchy, which rootless mode gets from systemd or from the parent's subtree.

use std::fs;
use std::path::{Path, PathBuf};

use oci_spec::runtime::LinuxResources;

/// Mount point of the cgroup v2 unified hierarchy.
pub const CGROUP_ROOT: &str = "/sys/fs/cgroup";

/// Limits to apply to a container's cgroup.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CgroupLimits {
    /// `memory.max` in bytes.
    pub memory_max: Option<u64>,
    /// `cpu.max` as (quota, period) in microseconds.
    pub cpu_max: Option<(u64, u64)>,
    /// `pids.max`.
    pub pids_max: Option<u64>,
}

impl CgroupLimits {
    /// Reads the limits from an OCI `linux.resources` section.
    /// Negative or missing values mean "no limit".
    pub fn from_resources(resources: &LinuxResources) -> Self {
        let memory_max = resources
            .memory()
            .as_ref()
            .and_then(|m| m.limit())
            .and_then(|l| u64::try_from(l).ok());
        let cpu_max = resources.cpu().as_ref().and_then(|c| {
            let quota = c.quota().and_then(|q| u64::try_from(q).ok())?;
            let period = c.period().unwrap_or(100_000);
            Some((quota, period))
        });
        let pids_max = resources
            .pids()
            .as_ref()
            .and_then(|p| u64::try_from(p.limit()).ok());
        Self {
            memory_max,
            cpu_max,
            pids_max,
        }
    }
}

/// Errors from cgroup setup.
#[derive(Debug, thiserror::Error)]
pub enum CgroupError {
    /// The cgroup v2 unified hierarchy is not mounted at [`CGROUP_ROOT`].
    #[error("cgroup v2 is not mounted at {0}; the unified hierarchy is required")]
    NotV2(PathBuf),
    /// A file or directory operation failed.
    #[error("{op} failed for {path}: {source}")]
    Io {
        /// The operation that failed.
        op: &'static str,
        /// The path involved.
        path: PathBuf,
        /// The underlying OS error.
        #[source]
        source: std::io::Error,
    },
    /// The release string in `/proc/self/cgroup` did not contain a cgroup v2 entry.
    #[error("no cgroup v2 entry in /proc/self/cgroup")]
    NoV2Entry,
}

fn io<T>(op: &'static str, path: &Path, r: std::io::Result<T>) -> Result<T, CgroupError> {
    r.map_err(|source| CgroupError::Io {
        op,
        path: path.to_path_buf(),
        source,
    })
}

/// A cgroup v2 directory owned by one container.
#[derive(Debug)]
pub struct Cgroup {
    path: PathBuf,
}

impl Cgroup {
    /// Creates `parent/name`, enables the memory, cpu and pids controllers in the parent,
    /// and writes the limits.
    pub fn create(parent: &Path, name: &str, limits: &CgroupLimits) -> Result<Self, CgroupError> {
        if !Path::new(CGROUP_ROOT).join("cgroup.controllers").is_file() {
            return Err(CgroupError::NotV2(PathBuf::from(CGROUP_ROOT)));
        }

        // Enable only the controllers that are not already on. A parent that
        // already has them on may hold this process, and rewriting its
        // subtree_control would fail with EBUSY.
        let subtree = parent.join("cgroup.subtree_control");
        let enabled = io("read", &subtree, fs::read_to_string(&subtree))?;
        let enabled: Vec<&str> = enabled.split_whitespace().collect();
        let missing: Vec<String> = ["memory", "cpu", "pids"]
            .iter()
            .filter(|c| !enabled.contains(c))
            .map(|c| format!("+{c}"))
            .collect();
        if !missing.is_empty() {
            io(
                "enable controllers",
                &subtree,
                fs::write(&subtree, missing.join(" ")),
            )?;
        }

        let path = parent.join(name);
        io("create cgroup", &path, fs::create_dir(&path))?;

        if let Some(bytes) = limits.memory_max {
            write_file(&path, "memory.max", &bytes.to_string())?;
        }
        if let Some((quota, period)) = limits.cpu_max {
            write_file(&path, "cpu.max", &format!("{quota} {period}"))?;
        }
        if let Some(pids) = limits.pids_max {
            write_file(&path, "pids.max", &pids.to_string())?;
        }
        Ok(Self { path })
    }

    /// The cgroup directory.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Moves a process into this cgroup.
    pub fn add_pid(&self, pid: u32) -> Result<(), CgroupError> {
        write_file(&self.path, "cgroup.procs", &pid.to_string())
    }

    /// Removes the cgroup directory. Every process must already have left it.
    pub fn remove(self) -> Result<(), CgroupError> {
        io("remove cgroup", &self.path, fs::remove_dir(&self.path))
    }
}

fn write_file(dir: &Path, file: &str, content: &str) -> Result<(), CgroupError> {
    let path = dir.join(file);
    io("write", &path, fs::write(&path, content))
}

/// Returns the cgroup v2 directory of the calling process, from `/proc/self/cgroup`.
pub fn current_cgroup_dir() -> Result<PathBuf, CgroupError> {
    let text = io(
        "read",
        Path::new("/proc/self/cgroup"),
        fs::read_to_string("/proc/self/cgroup"),
    )?;
    let rel = text
        .lines()
        .find_map(|l| l.strip_prefix("0::"))
        .ok_or(CgroupError::NoV2Entry)?;
    Ok(Path::new(CGROUP_ROOT).join(rel.trim_start_matches('/')))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_are_read_from_oci_resources() {
        let resources: LinuxResources = serde_json::from_str(
            r#"{
                "memory": { "limit": 67108864 },
                "cpu": { "quota": 50000, "period": 100000 },
                "pids": { "limit": 4 }
            }"#,
        )
        .unwrap();
        assert_eq!(
            CgroupLimits::from_resources(&resources),
            CgroupLimits {
                memory_max: Some(67_108_864),
                cpu_max: Some((50_000, 100_000)),
                pids_max: Some(4),
            }
        );
    }

    #[test]
    fn negative_values_mean_no_limit() {
        let resources: LinuxResources =
            serde_json::from_str(r#"{ "memory": { "limit": -1 }, "pids": { "limit": -1 } }"#)
                .unwrap();
        let limits = CgroupLimits::from_resources(&resources);
        assert_eq!(limits.memory_max, None);
        assert_eq!(limits.pids_max, None);
    }
}
