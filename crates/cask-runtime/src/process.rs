//! Process setup before exec (whitepaper section 4.1, V1-5): identity, capability
//! sets, `no_new_privs`, the default seccomp filter, then exec of the entrypoint.
//!
//! Linux only. `caps`, `seccompiler` and `nix` provide safe APIs, so this module
//! has no `unsafe`.
//!
//! The default seccomp filter is an allowlist (whitepaper section 11). Syscalls not on
//! it return EPERM. The list is reconstructed from the OCI/moby default profile, and is
//! in `seccomp_default`. `clone` is allowed only without namespace flags.

use std::collections::{BTreeMap, HashSet};
use std::os::unix::process::CommandExt;
use std::process::Command;
use std::str::FromStr;

use caps::{CapSet, Capability, CapsHashSet};
use nix::unistd::{Gid, Uid, chdir, getgid, getuid, setgid, setuid};
use oci_spec::runtime::{LinuxCapabilities, Process};
use seccompiler::{
    SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter, SeccompRule,
    TargetArch, apply_filter,
};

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
    /// The architecture has no default seccomp profile.
    #[error("no default seccomp profile for architecture {0}")]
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

/// The OCI default capability set, used when the bundle sets none.
pub const DEFAULT_CAPABILITIES: [&str; 14] = [
    "CAP_CHOWN",
    "CAP_DAC_OVERRIDE",
    "CAP_FSETID",
    "CAP_FOWNER",
    "CAP_MKNOD",
    "CAP_NET_RAW",
    "CAP_SETGID",
    "CAP_SETUID",
    "CAP_SETFCAP",
    "CAP_SETPCAP",
    "CAP_NET_BIND_SERVICE",
    "CAP_SYS_CHROOT",
    "CAP_KILL",
    "CAP_AUDIT_WRITE",
];

/// Parses capability names such as `CAP_CHOWN` into `caps` values.
fn parse_caps(names: &[&str]) -> Result<CapsHashSet, ProcessError> {
    names
        .iter()
        .map(|n| {
            Capability::from_str(n).map_err(|_| ProcessError::UnknownCapability((*n).to_owned()))
        })
        .collect()
}

/// Sets the process's capability sets from the bundle.
pub fn set_capabilities(caps: &LinuxCapabilities) -> Result<(), ProcessError> {
    apply_cap_sets(
        &to_caps(caps.bounding())?,
        &to_caps(caps.permitted())?,
        &to_caps(caps.effective())?,
        &to_caps(caps.inheritable())?,
        &to_caps(caps.ambient())?,
    )
}

/// Sets every capability set to the OCI default, used when the bundle has no `capabilities`.
pub fn apply_default_capabilities() -> Result<(), ProcessError> {
    let set = parse_caps(&DEFAULT_CAPABILITIES)?;
    apply_cap_sets(&set, &set, &set, &CapsHashSet::new(), &CapsHashSet::new())
}

/// Applies the five capability sets. Bounding caps outside `bounding` are dropped.
/// Effective is set before permitted: capset requires effective to be a subset of
/// permitted, and the caps crate writes the current effective set with each change.
/// Ambient caps are raised one at a time, which requires them to be in both permitted
/// and inheritable.
fn apply_cap_sets(
    bounding: &CapsHashSet,
    permitted: &CapsHashSet,
    effective: &CapsHashSet,
    inheritable: &CapsHashSet,
    ambient: &CapsHashSet,
) -> Result<(), ProcessError> {
    for cap in caps::all() {
        if !bounding.contains(&cap) {
            caps::drop(None, CapSet::Bounding, cap).map_err(|e| caps_err("drop bounding", e))?;
        }
    }
    caps::set(None, CapSet::Effective, effective).map_err(|e| caps_err("set effective", e))?;
    caps::set(None, CapSet::Permitted, permitted).map_err(|e| caps_err("set permitted", e))?;
    caps::set(None, CapSet::Inheritable, inheritable)
        .map_err(|e| caps_err("set inheritable", e))?;
    caps::clear(None, CapSet::Ambient).map_err(|e| caps_err("clear ambient", e))?;
    for cap in ambient {
        caps::raise(None, CapSet::Ambient, *cap).map_err(|e| caps_err("raise ambient", e))?;
    }
    Ok(())
}

/// Sets `no_new_privs`, so exec'd programs cannot gain privileges.
pub fn set_no_new_privs() -> Result<(), ProcessError> {
    nix::sys::prctl::set_no_new_privs().map_err(|e| sys("set no_new_privs", e))
}

/// Namespace flags that `clone` may not set: a container process cannot create namespaces.
const CLONE_NAMESPACE_FLAGS: u64 = (libc::CLONE_NEWNS
    | libc::CLONE_NEWUTS
    | libc::CLONE_NEWIPC
    | libc::CLONE_NEWUSER
    | libc::CLONE_NEWPID
    | libc::CLONE_NEWNET
    | libc::CLONE_NEWCGROUP) as u64;

/// Installs the default seccomp filter, from the moby default profile (whitepaper
/// section 11). One filter: syscalls on the allowlist are allowed, `clone` only without
/// namespace flags, `personality` and `socket` for the listed arguments, and
/// everything else returns EPERM. `clone3` returns ENOSYS, as the OCI profile does, so
/// glibc falls back to `clone`.
pub fn apply_default_seccomp() -> Result<(), ProcessError> {
    let (allowed, arch) = if cfg!(target_arch = "x86_64") {
        (crate::seccomp_default::X86_64_ALLOWED, TargetArch::x86_64)
    } else if cfg!(target_arch = "aarch64") {
        (crate::seccomp_default::AARCH64_ALLOWED, TargetArch::aarch64)
    } else {
        return Err(ProcessError::UnsupportedArch(std::env::consts::ARCH));
    };

    // An empty rule chain allows the syscall for any arguments.
    let mut rules: BTreeMap<i64, Vec<SeccompRule>> = BTreeMap::new();
    for (_, nr) in allowed {
        rules.insert(*nr, Vec::new());
    }
    rules.insert(libc::SYS_clone3, Vec::new());
    rules.insert(
        libc::SYS_clone,
        vec![one_arg_rule(
            SeccompCmpOp::MaskedEq(CLONE_NAMESPACE_FLAGS),
            0,
        )?],
    );
    rules.insert(
        libc::SYS_personality,
        eq_rules(&[0x0, 0x0008, 0x20000, 0x20008, 0xffff_ffff])?,
    );
    rules.insert(libc::SYS_socketpair, eq_rules(&[1, 30])?);
    // socket: domains below 3 (AF_UNIX and the like), and the listed higher domains.
    let mut socket = vec![one_arg_rule(SeccompCmpOp::Lt, 3)?];
    socket.extend(eq_rules(&[
        7, 8, 9, 10, 13, 14, 15, 16, 17, 18, 21, 22, 24, 26, 27, 28, 29, 30, 31, 32, 33, 35, 36,
        39, 41, 42, 43, 44, 45,
    ])?);
    rules.insert(libc::SYS_socket, socket);

    let filter = SeccompFilter::new(
        rules,
        SeccompAction::Errno(libc::EPERM as u32),
        SeccompAction::Allow,
        arch,
    )
    .map_err(|e| ProcessError::Seccomp(e.to_string()))?;
    let mut program: seccompiler::BpfProgram = filter
        .try_into()
        .map_err(|e: seccompiler::BackendError| ProcessError::Seccomp(e.to_string()))?;
    set_on_match_return(
        &mut program,
        libc::SYS_clone3,
        libc::SECCOMP_RET_ERRNO | libc::ENOSYS as u32,
    )?;
    apply_filter(&program).map_err(|e| ProcessError::Seccomp(e.to_string()))
}

/// One rule per value, each comparing argument 0 for equality.
fn eq_rules(values: &[u64]) -> Result<Vec<SeccompRule>, ProcessError> {
    values
        .iter()
        .map(|v| one_arg_rule(SeccompCmpOp::Eq, *v))
        .collect()
}

/// A rule that compares argument 0 with `op` against `value`.
fn one_arg_rule(op: SeccompCmpOp, value: u64) -> Result<SeccompRule, ProcessError> {
    let cond = SeccompCondition::new(0, SeccompCmpArgLen::Qword, op, value)
        .map_err(|e| ProcessError::Seccomp(e.to_string()))?;
    SeccompRule::new(vec![cond]).map_err(|e| ProcessError::Seccomp(e.to_string()))
}

/// Replaces the on-match return of one syscall whose rule chain is empty. seccompiler
/// emits such a chain as: JEQ nr, JA 1, JA 2, RET match, RET mismatch. Only the RET
/// match changes, so the rest of the filter is left as built.
fn set_on_match_return(
    program: &mut seccompiler::BpfProgram,
    nr: i64,
    ret: u32,
) -> Result<(), ProcessError> {
    let jeq = (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16;
    let ret_k = (libc::BPF_RET | libc::BPF_K) as u16;
    let nr = u32::try_from(nr)
        .map_err(|_| ProcessError::Seccomp("syscall number out of range".into()))?;
    let pos = program
        .iter()
        .position(|ins| ins.code == jeq && ins.k == nr)
        .ok_or_else(|| ProcessError::Seccomp(format!("syscall {nr} not in the filter")))?;
    let on_match = program
        .get_mut(pos + 3)
        .filter(|ins| ins.code == ret_k)
        .ok_or_else(|| {
            ProcessError::Seccomp(format!("unexpected filter layout for syscall {nr}"))
        })?;
    on_match.k = ret;
    Ok(())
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
/// capabilities, `no_new_privs`, then the default seccomp filter.
pub fn prepare(process: &Process) -> Result<(), ProcessError> {
    set_identity(process)?;
    match process.capabilities() {
        Some(caps) => set_capabilities(caps)?,
        None => apply_default_capabilities()?,
    }
    set_no_new_privs()?;
    apply_default_seccomp()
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
