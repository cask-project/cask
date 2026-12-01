//! End-to-end test of `cask run` and `cask wait` (V1-8). Linux only. It runs the
//! real `cask` binary, which starts `cask-shim` as a sibling. Build with
//! `cargo test --workspace`, so the shim is built too.

#![cfg(target_os = "linux")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn cask_bin() -> &'static str {
    env!("CARGO_BIN_EXE_cask")
}

fn cask(root: &Path, args: &[&str]) -> Output {
    Command::new(cask_bin())
        .arg("--root")
        .arg(root)
        .args(args)
        .output()
        .expect("run cask")
}

/// Builds a bundle with `/usr` bind-mounted read-only, so `sh` and `echo` exist.
fn make_bundle(dir: &Path, args: &[&str]) -> PathBuf {
    let rootfs = dir.join("rootfs");
    fs::create_dir_all(&rootfs).unwrap();
    for name in ["bin", "sbin", "lib", "lib64"] {
        let host = Path::new("/").join(name);
        let links_into_usr = fs::read_link(&host)
            .map(|t| {
                t.to_string_lossy()
                    .trim_start_matches('/')
                    .starts_with("usr")
            })
            .unwrap_or(false);
        if links_into_usr {
            std::os::unix::fs::symlink(format!("usr/{name}"), rootfs.join(name)).unwrap();
        }
    }
    assert!(
        fs::symlink_metadata(rootfs.join("bin")).is_ok(),
        "host /bin must link into /usr for this test"
    );
    let config = serde_json::json!({
        "ociVersion": "1.0.2",
        "process": {
            "terminal": false,
            "user": { "uid": 0, "gid": 0 },
            "args": args,
            "env": ["PATH=/usr/bin:/bin"],
            "cwd": "/"
        },
        "root": { "path": "rootfs", "readonly": false },
        "hostname": "cask-run-test",
        "mounts": [
            { "destination": "/usr", "type": "bind", "source": "/usr", "options": ["rbind", "ro"] }
        ],
        "linux": {
            "namespaces": [
                { "type": "pid" },
                { "type": "network" },
                { "type": "ipc" },
                { "type": "uts" },
                { "type": "mount" }
            ]
        }
    });
    fs::write(dir.join("config.json"), config.to_string()).unwrap();
    dir.to_path_buf()
}

#[test]
fn run_prints_container_output_and_exits_with_its_code() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("state");
    let bundle = make_bundle(
        &work.path().join("b"),
        &["sh", "-c", "echo hello-from-cask; echo warn 1>&2; exit 0"],
    );

    let out = cask(&root, &["run", "--bundle", bundle.to_str().unwrap()]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "run failed\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(stdout.contains("hello-from-cask"), "stdout: {stdout}");
    assert!(stderr.contains("warn"), "stderr: {stderr}");
}

#[test]
fn run_returns_the_container_exit_code() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("state");
    let bundle = make_bundle(&work.path().join("b"), &["sh", "-c", "exit 3"]);

    let out = cask(&root, &["run", "--bundle", bundle.to_str().unwrap()]);
    assert_eq!(
        out.status.code(),
        Some(3),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn detach_prints_an_id_and_wait_returns_the_exit_code() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("state");
    let bundle = make_bundle(
        &work.path().join("b"),
        &["sh", "-c", "echo detached-out; exit 5"],
    );

    let out = cask(
        &root,
        &["run", "--detach", "--bundle", bundle.to_str().unwrap()],
    );
    assert!(
        out.status.success(),
        "detach failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let id = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    assert_eq!(
        id.len(),
        32,
        "container id must be 32 hex characters, got {id:?}"
    );
    assert!(id.bytes().all(|b| b.is_ascii_hexdigit()), "id {id:?}");

    let waited = cask(&root, &["wait", &id]);
    assert_eq!(
        waited.status.code(),
        Some(5),
        "stderr: {}",
        String::from_utf8_lossy(&waited.stderr)
    );
    let log = fs::read_to_string(root.join(&id).join("stdout.log")).unwrap();
    assert!(log.contains("detached-out"), "log: {log}");
}

/// Builds a bundle like `make_bundle`, with cgroup limits in `linux.resources`.
fn make_limited_bundle(dir: &Path, args: &[&str], memory: u64, pids: u64) -> PathBuf {
    let bundle = make_bundle(dir, args);
    let path = bundle.join("config.json");
    let mut config: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    config["linux"]["resources"] = serde_json::json!({
        "memory": { "limit": memory },
        "pids": { "limit": pids }
    });
    fs::write(&path, config.to_string()).unwrap();
    bundle
}

/// Needs root or a delegated cgroup, so it runs only when CASK_CGROUP_TEST=1 is set.
/// CI runs it as root against /sys/fs/cgroup.
#[test]
fn cgroup_limits_are_applied_during_run() {
    if std::env::var("CASK_CGROUP_TEST").as_deref() != Ok("1") {
        println!("skipped: set CASK_CGROUP_TEST=1 and run as root to exercise cgroup writes");
        return;
    }
    let parent = std::env::var("CASK_CGROUP_PARENT").expect("CASK_CGROUP_PARENT must be set");
    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("state");
    let bundle = make_limited_bundle(
        &work.path().join("b"),
        &["sh", "-c", "sleep 30"],
        64 * 1024 * 1024,
        8,
    );

    let out = cask(
        &root,
        &["run", "--detach", "--bundle", bundle.to_str().unwrap()],
    );
    if !out.status.success() {
        // Show each container's shim.log, so a shim failure is visible in CI.
        let mut logs = String::new();
        if let Ok(dirs) = fs::read_dir(&root) {
            for d in dirs.flatten() {
                let log = fs::read_to_string(d.path().join("shim.log")).unwrap_or_default();
                logs.push_str(&format!("--- {} shim.log ---\n{log}\n", d.path().display()));
            }
        }
        panic!(
            "detach failed: {}\n{logs}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let id = String::from_utf8_lossy(&out.stdout).trim().to_owned();

    let cgroup = Path::new(&parent).join(format!("cask-{id}"));
    assert_eq!(
        fs::read_to_string(cgroup.join("memory.max"))
            .unwrap()
            .trim(),
        "67108864"
    );
    assert_eq!(
        fs::read_to_string(cgroup.join("pids.max")).unwrap().trim(),
        "8"
    );

    // Stop the container, then the shim removes the cgroup.
    let record = cask_runtime::state::read(&root, &id).unwrap();
    let pid = record.container_pid.expect("container pid");
    let killed = Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while cgroup.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "cgroup {} was not removed",
            cgroup.display()
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}
