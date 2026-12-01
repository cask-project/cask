//! Process setup integration test (V1-5). Runs without the libtest harness.
//!
//! The parent unshares a user namespace and maps IDs, so the child has full
//! capabilities inside it. The `--exec-child` child calls `prepare_and_exec` with a
//! bundle process that keeps only CAP_CHOWN. That process execs a shell which
//! prints its `/proc/self/status` fields. The parent checks CapEff, CapBnd,
//! NoNewPrivs and Seccomp.
//!
//! The `--seccomp-probe` child checks the default filter: `unshare(0)` succeeds
//! before the filter is installed and returns EPERM after. `unshare` is not on the
//! allowlist.

#[cfg(target_os = "linux")]
const PROCESS_JSON: &str = r#"{
    "terminal": false,
    "user": { "uid": 0, "gid": 0 },
    "args": ["sh", "-c", "grep -E '^(CapEff|CapBnd|NoNewPrivs|Seccomp):' /proc/self/status"],
    "env": ["PATH=/usr/bin:/bin"],
    "cwd": "/",
    "capabilities": {
        "bounding": ["CAP_CHOWN"],
        "effective": ["CAP_CHOWN"],
        "permitted": ["CAP_CHOWN"],
        "inheritable": [],
        "ambient": []
    }
}"#;

/// The same process with no `capabilities`, so the OCI default set applies.
#[cfg(target_os = "linux")]
const PROCESS_JSON_DEFAULT_CAPS: &str = r#"{
    "terminal": false,
    "user": { "uid": 0, "gid": 0 },
    "args": ["sh", "-c", "grep -E '^(CapEff|CapBnd):' /proc/self/status"],
    "env": ["PATH=/usr/bin:/bin"],
    "cwd": "/"
}"#;

/// OCI default capability set, as a bit mask: the 14 capabilities listed in
/// `cask_runtime::process::DEFAULT_CAPABILITIES`.
#[cfg(target_os = "linux")]
const DEFAULT_CAP_MASK: &str = "00000000a80425fb";

#[cfg(target_os = "linux")]
fn main() {
    use cask_runtime::NamespaceKind::User;
    use cask_runtime::namespaces::{map_rootless_ids, unshare_namespaces};
    use nix::unistd::{getgid, getuid};
    use std::env;
    use std::process::Command;

    let args: Vec<String> = env::args().collect();
    if args.iter().any(|a| a == "--exec-child") {
        exec_child();
        return;
    }
    if args.iter().any(|a| a == "--exec-child-default") {
        exec_child_default();
        return;
    }
    if args.iter().any(|a| a == "--seccomp-probe") {
        seccomp_probe();
        return;
    }

    // Read the host IDs before unsharing. Inside the new namespace, getuid() and
    // getgid() report the unmapped overflow IDs.
    let host_uid = getuid().as_raw();
    let host_gid = getgid().as_raw();
    unshare_namespaces(&[User]).expect("unshare user namespace");
    map_rootless_ids(host_uid, host_gid).expect("map ids");

    let exe = env::current_exe().expect("current exe");
    let out = Command::new(&exe)
        .arg("--exec-child")
        .output()
        .expect("spawn exec child");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        out.status.success(),
        "exec child failed\nstdout: {stdout}\nstderr: {stderr}"
    );

    let field = |name: &str| -> String {
        stdout
            .lines()
            .find_map(|l| {
                let mut it = l.split_whitespace();
                (it.next()? == format!("{name}:")).then(|| it.next().unwrap_or("").to_owned())
            })
            .unwrap_or_else(|| panic!("{name} missing from output: {stdout}"))
    };
    assert_eq!(
        field("CapEff"),
        "0000000000000001",
        "effective set must be CAP_CHOWN only"
    );
    assert_eq!(
        field("CapBnd"),
        "0000000000000001",
        "bounding set must be CAP_CHOWN only"
    );
    assert_eq!(field("NoNewPrivs"), "1", "no_new_privs must be set");
    assert_eq!(field("Seccomp"), "2", "a seccomp filter must be installed");

    // A bundle with no `capabilities` gets the OCI default set.
    let out = Command::new(&exe)
        .arg("--exec-child-default")
        .output()
        .expect("spawn default-caps child");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        out.status.success(),
        "default-caps child failed\nstdout: {stdout}\nstderr: {stderr}"
    );
    let default_field = |name: &str| -> String {
        stdout
            .lines()
            .find_map(|l| {
                let mut it = l.split_whitespace();
                (it.next()? == format!("{name}:")).then(|| it.next().unwrap_or("").to_owned())
            })
            .unwrap_or_else(|| panic!("{name} missing from default-caps output: {stdout}"))
    };
    assert_eq!(
        default_field("CapEff"),
        DEFAULT_CAP_MASK,
        "effective set must be the OCI default"
    );
    assert_eq!(
        default_field("CapBnd"),
        DEFAULT_CAP_MASK,
        "bounding set must be the OCI default"
    );

    let out = Command::new(&exe)
        .arg("--seccomp-probe")
        .output()
        .expect("spawn probe");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success(), "probe failed: {stdout}");
    assert!(
        stdout.contains("probe: before-ok after-eperm clone3-enosys"),
        "probe output: {stdout}"
    );

    println!("process: ok");
}

#[cfg(target_os = "linux")]
fn exec_child() {
    use cask_runtime::process::prepare_and_exec;

    let process: oci_spec::runtime::Process =
        serde_json::from_str(PROCESS_JSON).expect("parse process json");
    let err = prepare_and_exec(&process);
    eprintln!("exec child: {err}");
    std::process::exit(1);
}

#[cfg(target_os = "linux")]
fn exec_child_default() {
    use cask_runtime::process::prepare_and_exec;

    let process: oci_spec::runtime::Process =
        serde_json::from_str(PROCESS_JSON_DEFAULT_CAPS).expect("parse default-caps json");
    let err = prepare_and_exec(&process);
    eprintln!("exec child: {err}");
    std::process::exit(1);
}

#[cfg(target_os = "linux")]
fn seccomp_probe() {
    use cask_runtime::process::apply_default_seccomp;

    let before = persona_query();
    let clone3_before = clone3_errno();
    apply_default_seccomp().expect("apply default seccomp");
    let after = persona_query();
    let clone3_after = clone3_errno();

    let before_ok = before.is_ok();
    let after_eperm = matches!(&after, Err(e) if e.raw_os_error() == Some(libc::EPERM));
    let clone3_enosys = clone3_after == libc::ENOSYS && clone3_before != libc::ENOSYS;
    println!(
        "probe: before-{} after-{} clone3-{}",
        if before_ok { "ok" } else { "failed" },
        if after_eperm { "eperm" } else { "other" },
        if clone3_enosys { "enosys" } else { "other" }
    );
}

/// Calls `unshare(0)`, which changes nothing: it succeeds unless seccomp denies it.
/// Raw syscall: the only `unsafe` in this test, allowed here because the test checks a
/// seccomp filter that no safe wrapper exposes.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn persona_query() -> std::io::Result<libc::c_long> {
    // SAFETY: unshare with no flags changes no namespace. It only tests whether the call is allowed.
    let r = unsafe { libc::syscall(libc::SYS_unshare, 0 as libc::c_long) };
    if r < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(r)
    }
}

/// Calls `clone3` with null arguments. Returns the errno: ENOSYS when the filter denies
/// it the way the OCI profile does, and some other errno otherwise.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn clone3_errno() -> i32 {
    // SAFETY: clone3 with a null argument and size 0 fails before it creates anything.
    let r = unsafe { libc::syscall(libc::SYS_clone3, std::ptr::null::<u8>(), 0 as libc::size_t) };
    if r < 0 {
        std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
    } else {
        0
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    println!("process: skipped (Linux only)");
}
