//! Process setup before exec (whitepaper section 4.1, V1-5): identity, capability
//! sets, `no_new_privs`, the baseline seccomp filter, then exec of the entrypoint.
//!
//! Linux only. `caps`, `seccompiler` and `nix` provide safe APIs, so this module
//! has no `unsafe`.
//!
//! The baseline seccomp filter is a deny list, not the full OCI default allowlist
//! (whitepaper section 11). It returns EPERM for the syscalls in
//! [`BASELINE_DENIED_SYSCALLS`], and allows everything else.

use std::collections::{BTreeMap, HashSet};
use std::os::unix::process::CommandExt;
use std::process::Command;
use std::str::FromStr;

use caps::{CapSet, Capability, CapsHashSet};
use nix::unistd::{Gid, Uid, chdir, getgid, getuid, setgid, setuid};
use oci_spec::runtime::{LinuxCapabilities, Process};
use seccompiler::{SeccompAction, SeccompFilter, SeccompRule, TargetArch, apply_filter};

/// Syscalls that the baseline profile denies with EPERM.
///
/// They are privileged calls, or calls with a history of kernel exploits.
pub const BASELINE_DENIED_SYSCALLS: [i64; 9] = [
    libc::SYS_kexec_load,
    libc::SYS_kexec_file_load,
    libc::SYS_init_module,
    libc::SYS_finit_module,
    libc::SYS_delete_module,
    libc::SYS_reboot,
    libc::SYS_swapon,
    libc::SYS_swapoff,
    libc::SYS_personality,
];

/// Errors from process setup.
#[derive(Debug, thiserror::Error)]
pub enum ProcessError {
    /// A syscall failed.
    #[error("{op} failed: {source}")]
    Sys {
        /// The operation that failed.
        op: &'static str,
        /// The underlying OS error.
        #[source]
        source: std::io::Error,
    },
    /// A capability name in the bundle is not one the kernel knows.
    #[error("unknown capability {0:?}")]
    UnknownCapability(String),
    /// `process.args` is empty.
    #[error("process.args must contain at least one entry")]
    NoArgs,
    /// The architecture has no baseline seccomp profile.
    #[error("no baseline seccomp profile for architecture {0}")]
    UnsupportedArch(&'static str),
    /// Building or loading the seccomp filter failed.
    #[error("seccomp: {0}")]
    Seccomp(String),
    /// exec failed. On success exec does not return.
    #[error("exec {program}: {source}")]
    Exec {
        /// The program that failed to start.
        program: String,
        /// The underlying OS error.
        #[source]
        source: std::io::Error,
    },
}

fn sys(op: &'static str, e: nix::Error) -> ProcessError {
    ProcessError::Sys {
        op,
        source: e.into(),
    }
}

fn caps_err(op: &'static str, e: caps::errors::CapsError) -> ProcessError {
    ProcessError::Sys {
        op,
        source: std::io::Error::other(e.to_string()),
    }
}

/// Converts an OCI capability set to `caps` values.
fn to_caps(
    set: &Option<HashSet<oci_spec::runtime::Capability>>,
) -> Result<CapsHashSet, ProcessError> {
    let mut out = CapsHashSet::new();
    for cap in set.iter().flatten() {
        // The serde form is the CAP_* name, for example "CAP_CHOWN".
        let name = serde_json::to_value(cap)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default();
        let parsed = Capability::from_str(&name)
            .map_err(|_| ProcessError::UnknownCapability(name.clone()))?;
        out.insert(parsed);
    }
    Ok(out)
}

/// Sets the process's capability sets from the bundle.
///
/// Bounding caps not listed are dropped. Permitted, effective and inheritable are
/// then set. Ambient caps are raised one at a time, which requires them to be in
/// both permitted and inheritable.
pub fn set_capabilities(caps: &LinuxCapabilities) -> Result<(), ProcessError> {
    let bounding = to_caps(caps.bounding())?;
    for cap in caps::all() {
        if !bounding.contains(&cap) {
            caps::drop(None, CapSet::Bounding, cap).map_err(|e| caps_err("drop bounding", e))?;
        }
    }
    // capset writes all three sets at once and requires effective to be a subset
    // of permitted. The caps crate keeps the other sets unchanged, so set
    // effective before permitted: shrinking permitted first would leave the
    // old, larger effective set outside it.
    let effective = to_caps(caps.effective())?;
    caps::set(None, CapSet::Effective, &effective).map_err(|e| caps_err("set effective", e))?;
    let permitted = to_caps(caps.permitted())?;
    caps::set(None, CapSet::Permitted, &permitted).map_err(|e| caps_err("set permitted", e))?;
    let inheritable = to_caps(caps.inheritable())?;
    caps::set(None, CapSet::Inheritable, &inheritable)
        .map_err(|e| caps_err("set inheritable", e))?;
    caps::clear(None, CapSet::Ambient).map_err(|e| caps_err("clear ambient", e))?;
    for cap in to_caps(caps.ambient())? {
        caps::raise(None, CapSet::Ambient, cap).map_err(|e| caps_err("raise ambient", e))?;
    }
    Ok(())
}

/// Sets `no_new_privs`, so exec'd programs cannot gain privileges.
pub fn set_no_new_privs() -> Result<(), ProcessError> {
    nix::sys::prctl::set_no_new_privs().map_err(|e| sys("set no_new_privs", e))
}

/// Installs the baseline seccomp filter, which denies [`BASELINE_DENIED_SYSCALLS`]
/// with EPERM and allows everything else.
pub fn apply_baseline_seccomp() -> Result<(), ProcessError> {
    let arch = if cfg!(target_arch = "x86_64") {
        TargetArch::x86_64
    } else if cfg!(target_arch = "aarch64") {
        TargetArch::aarch64
    } else {
        return Err(ProcessError::UnsupportedArch(std::env::consts::ARCH));
    };

    // An empty rule chain matches the syscall for any arguments.
    let mut rules: BTreeMap<i64, Vec<SeccompRule>> = BTreeMap::new();
    for nr in BASELINE_DENIED_SYSCALLS {
        rules.insert(nr, Vec::new());
    }
    let filter = SeccompFilter::new(
        rules,
        SeccompAction::Allow,
        SeccompAction::Errno(libc::EPERM as u32),
        arch,
    )
    .map_err(|e| ProcessError::Seccomp(e.to_string()))?;
    let program: seccompiler::BpfProgram = filter
        .try_into()
        .map_err(|e: seccompiler::BackendError| ProcessError::Seccomp(e.to_string()))?;
    apply_filter(&program).map_err(|e| ProcessError::Seccomp(e.to_string()))
}

/// Sets the group and user IDs to the bundle's values. A change of uid is applied
/// only when it differs from the current uid.
pub fn set_identity(process: &Process) -> Result<(), ProcessError> {
    let user = process.user();
    if user.gid() != getgid().as_raw() {
        setgid(Gid::from_raw(user.gid())).map_err(|e| sys("setgid", e))?;
    }
    if user.uid() != getuid().as_raw() {
        setuid(Uid::from_raw(user.uid())).map_err(|e| sys("setuid", e))?;
    }
    Ok(())
}

/// Applies every setting that must happen before exec, in order: identity,
/// capabilities, `no_new_privs`, then the baseline seccomp filter.
pub fn prepare(process: &Process) -> Result<(), ProcessError> {
    set_identity(process)?;
    if let Some(caps) = process.capabilities() {
        set_capabilities(caps)?;
    }
    set_no_new_privs()?;
    apply_baseline_seccomp()
}

/// Changes to the bundle's cwd, sets the environment, and execs the entrypoint.
/// Returns only if exec fails.
pub fn exec_entrypoint(process: &Process) -> ProcessError {
    let args = match process.args().as_ref() {
        Some(a) if !a.is_empty() => a,
        _ => return ProcessError::NoArgs,
    };
    if let Err(e) = chdir(process.cwd()) {
        return sys("chdir", e);
    }
    let mut cmd = Command::new(&args[0]);
    cmd.args(&args[1..]).env_clear();
    for entry in process.env().as_ref().into_iter().flatten() {
        if let Some((k, v)) = entry.split_once('=') {
            cmd.env(k, v);
        }
    }
    let source = cmd.exec();
    ProcessError::Exec {
        program: args[0].clone(),
        source,
    }
}

/// Applies [`prepare`], then execs the entrypoint. Returns only on failure.
pub fn prepare_and_exec(process: &Process) -> ProcessError {
    if let Err(e) = prepare(process) {
        return e;
    }
    exec_entrypoint(process)
}
