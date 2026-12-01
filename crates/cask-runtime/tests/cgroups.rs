//! cgroup v2 integration test (V1-4). It runs without the libtest harness.
//!
//! It creates a child cgroup with memory, CPU and pids limits, moves itself into
//! it, and checks:
//! - the limit files hold the values that were written;
//! - the pids limit stops new processes from being spawned;
//! - the cgroup is removed once the process has moved out.
//!
//! Writing cgroups needs root or a delegated hierarchy, so the test runs only when
//! `CASK_CGROUP_TEST=1` is set. `CASK_CGROUP_PARENT` picks the parent cgroup.

#[cfg(target_os = "linux")]
fn main() {
    use cask_runtime::cgroups::{Cgroup, CgroupLimits, current_cgroup_dir};
    use std::fs;
    use std::process::Command;

    if std::env::var("CASK_CGROUP_TEST").as_deref() != Ok("1") {
        println!(
            "cgroups: skipped (set CASK_CGROUP_TEST=1 and run as root to exercise cgroup writes)"
        );
        return;
    }

    let limits = CgroupLimits {
        memory_max: Some(64 * 1024 * 1024),
        cpu_max: Some((50_000, 100_000)),
        pids_max: Some(4),
    };
    // CI runs this as root against the cgroup root. Otherwise use the caller's own
    // cgroup, which needs a delegated hierarchy.
    let parent = match std::env::var("CASK_CGROUP_PARENT") {
        Ok(p) => std::path::PathBuf::from(p),
        Err(_) => current_cgroup_dir().expect("current cgroup"),
    };
    let name = format!("cask-test-{}", std::process::id());
    let cg = Cgroup::create(&parent, &name, &limits).expect("create cgroup");
    let me = std::process::id();
    cg.add_pid(me).expect("move self into cgroup");

    let read = |file: &str| {
        fs::read_to_string(cg.path().join(file))
            .expect("read limit")
            .trim()
            .to_owned()
    };
    assert_eq!(read("memory.max"), "67108864");
    assert_eq!(read("cpu.max"), "50000 100000");
    assert_eq!(read("pids.max"), "4");
    let procs = fs::read_to_string(cg.path().join("cgroup.procs")).unwrap();
    assert!(
        procs.lines().any(|l| l.trim() == me.to_string()),
        "self must be in cgroup.procs"
    );

    // With pids.max = 4, the test process plus three children is the most that can run.
    let mut children = Vec::new();
    let mut failed = 0;
    for _ in 0..10 {
        match Command::new("sleep").arg("30").spawn() {
            Ok(c) => children.push(c),
            Err(_) => failed += 1,
        }
    }
    for c in &mut children {
        let _ = c.kill();
        let _ = c.wait();
    }
    assert!(
        failed >= 1,
        "pids.max must stop some spawns (spawned {}, failed {failed})",
        children.len()
    );
    assert!(
        children.len() <= 3,
        "at most 3 children fit under pids.max=4, spawned {}",
        children.len()
    );

    // Move out, then remove the cgroup.
    fs::write(parent.join("cgroup.procs"), me.to_string()).expect("move self out");
    let path = cg.path().to_path_buf();
    cg.remove().expect("remove cgroup");
    assert!(!path.exists(), "cgroup directory must be gone");

    println!("cgroups: ok");
}

#[cfg(not(target_os = "linux"))]
fn main() {
    println!("cgroups: skipped (Linux only)");
}
