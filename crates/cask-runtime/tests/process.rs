//! Process setup integration test (V1-5). Runs without the libtest harness.
//!
//! The parent unshares a user namespace and maps IDs, so the child has full
//! capabilities inside it. The `--exec-child` child calls `prepare_and_exec` with a
//! bundle process that keeps only CAP_CHOWN. That process execs a shell which
//! prints its `/proc/self/status` fields. The parent checks CapEff, CapBnd,
//! NoNewPrivs and Seccomp.
//!
//! The `--seccomp-probe` child checks the baseline filter: a `personality` query
//! succeeds before the filter is installed and returns EPERM after.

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

    let out = Command::new(&exe)
        .arg("--seccomp-probe")
        .output()
        .expect("spawn probe");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success(), "probe failed: {stdout}");
    assert!(
        stdout.contains("probe: before-ok after-eperm"),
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
fn seccomp_probe() {
    use cask_runtime::process::apply_baseline_seccomp;

    let before = persona_query();
    apply_baseline_seccomp().expect("apply baseline seccomp");
    let after = persona_query();

    let before_ok = before.is_ok();
    let after_eperm = matches!(&after, Err(e) if e.raw_os_error() == Some(libc::EPERM));
    println!(
        "probe: before-{} after-{}",
        if before_ok { "ok" } else { "failed" },
        if after_eperm { "eperm" } else { "other" }
    );
}

/// Queries the current persona with `personality(0xffffffff)`, which changes nothing.
/// Raw syscall: the only `unsafe` in this test, allowed here because the test checks a
/// seccomp filter that no safe wrapper exposes.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn persona_query() -> std::io::Result<libc::c_long> {
    // SAFETY: personality with 0xffffffff only reads the current persona. It does not change it.
    let r = unsafe { libc::syscall(libc::SYS_personality, 0xffff_ffff as libc::c_long) };
    if r < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(r)
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    println!("process: skipped (Linux only)");
}
