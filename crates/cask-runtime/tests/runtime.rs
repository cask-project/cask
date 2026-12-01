//! End-to-end test of the runtime verbs (V1-6, with the shim from V1-7). Linux only.
//!
//! Each test runs the real `cask-runtime` binary, which starts `cask-shim` as a
//! sibling binary. Build both with `cargo test --workspace`. Running
//! `cargo test -p cask-runtime` alone does not build `cask-shim`.

#![cfg(target_os = "linux")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use cask_runtime::state::{self, Status};

const WAIT: Duration = Duration::from_secs(30);

fn runtime_bin() -> &'static str {
    env!("CARGO_BIN_EXE_cask-runtime")
}

/// Runs `cask-runtime --root ROOT ARGS`, and returns (success, stdout, stderr).
fn rt(root: &Path, args: &[&str]) -> (bool, String, String) {
    let out = Command::new(runtime_bin())
        .arg("--root")
        .arg(root)
        .args(args)
        .output()
        .expect("run cask-runtime");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Builds a bundle whose rootfs has `/usr` bind-mounted read-only from the host,
/// with top-level links into it, so `sh` and `sleep` are available.
fn make_bundle(dir: &Path, args: &[&str]) -> PathBuf {
    let rootfs = dir.join("rootfs");
    fs::create_dir_all(&rootfs).unwrap();
    for name in ["bin", "sbin", "lib", "lib64"] {
        let host = Path::new("/").join(name);
        // Merged-/usr systems link /bin to /usr/bin, sometimes with an absolute target.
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
    // Check the link itself. Its target is only reachable after the bind mount.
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
        "hostname": "cask-test",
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

/// Describes a container's state and logs, for a failure message.
fn dump(root: &Path, id: &str) -> String {
    let dir = state::container_dir(root, id);
    let mut out = String::new();
    for name in ["state.json", "shim.log", "stdout.log", "stderr.log"] {
        let text = fs::read_to_string(dir.join(name)).unwrap_or_else(|e| format!("<{e}>"));
        out.push_str(&format!("--- {name} ---\n{text}\n"));
    }
    out
}

fn wait_for(root: &Path, id: &str, want: Status) {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Ok(record) = state::read(root, id) {
            if record.status == want {
                return;
            }
        }
        assert!(
            Instant::now() < deadline,
            "container {id} did not reach {want:?}\n{}",
            dump(root, id)
        );
        thread::sleep(Duration::from_millis(50));
    }
}

fn wait_for_log(root: &Path, id: &str, stream: &str, needle: &str) {
    let path = state::log_path(root, id, stream);
    let deadline = Instant::now() + WAIT;
    loop {
        if fs::read_to_string(&path)
            .unwrap_or_default()
            .contains(needle)
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{stream} log did not contain {needle:?}"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn lifecycle_create_start_state_kill_delete() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("state");
    let bundle = make_bundle(
        &work.path().join("bundle"),
        &["sh", "-c", "echo hello-from-container; sleep 60"],
    );
    let bundle_arg = bundle.to_str().unwrap();
    let id = "lifecycle1";

    let (ok, _, err) = rt(&root, &["create", id, "--bundle", bundle_arg]);
    assert!(ok, "create failed: {err}");

    let (ok, out, err) = rt(&root, &["state", id]);
    assert!(ok, "state failed: {err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["ociVersion"], "1.0.2");
    assert_eq!(v["id"], id);
    assert_eq!(v["status"], "created", "state output: {out}");

    let (ok, _, err) = rt(&root, &["start", id]);
    assert!(ok, "start failed: {err}");
    wait_for(&root, id, Status::Running);
    wait_for_log(&root, id, "stdout", "hello-from-container");

    let (ok, _, err) = rt(&root, &["kill", id, "KILL"]);
    assert!(ok, "kill failed: {err}");
    wait_for(&root, id, Status::Stopped);

    let record = state::read(&root, id).unwrap();
    assert_eq!(record.exit_signal, Some(9), "killed by SIGKILL");

    let (ok, _, err) = rt(&root, &["delete", id]);
    assert!(ok, "delete failed: {err}");
    let (ok, _, _) = rt(&root, &["state", id]);
    assert!(!ok, "state must fail after delete");
}

#[test]
fn exit_state_is_recorded_after_the_container_closes_its_stdio() {
    // The logs are files, not pipes, so nothing is left reading when the container
    // closes its stdio. The shim must still record the exit, and the record must be
    // written before the shim exits.
    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("state");
    let bundle = make_bundle(
        &work.path().join("bundle"),
        &["sh", "-c", "exec >&- 2>&-; exit 4"],
    );
    let id = "closed-stdio";

    let (ok, _, err) = rt(&root, &["create", id, "--bundle", bundle.to_str().unwrap()]);
    assert!(ok, "create failed: {err}");
    let (ok, _, err) = rt(&root, &["start", id]);
    assert!(ok, "start failed: {err}");

    wait_for(&root, id, Status::Stopped);
    let record = state::read(&root, id).unwrap();
    assert_eq!(
        record.exit_code,
        Some(4),
        "exit code must be recorded: {record:?}"
    );

    // The shim must not have hit an error while recording the exit.
    let shim_log = fs::read_to_string(state::log_path(&root, id, "shim")).unwrap_or_default();
    assert!(
        shim_log.is_empty(),
        "shim.log must be empty, got: {shim_log}"
    );

    let (ok, _, err) = rt(&root, &["delete", id]);
    assert!(ok, "delete failed: {err}");
}

#[test]
fn exit_code_and_stderr_are_recorded() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("state");
    let bundle = make_bundle(
        &work.path().join("bundle"),
        &["sh", "-c", "echo done; echo oops 1>&2; exit 3"],
    );
    let id = "exit1";

    let (ok, _, err) = rt(&root, &["create", id, "--bundle", bundle.to_str().unwrap()]);
    assert!(ok, "create failed: {err}");
    let (ok, _, err) = rt(&root, &["start", id]);
    assert!(ok, "start failed: {err}");

    wait_for(&root, id, Status::Stopped);
    let record = state::read(&root, id).unwrap();
    assert_eq!(record.exit_code, Some(3));
    wait_for_log(&root, id, "stdout", "done");
    wait_for_log(&root, id, "stderr", "oops");

    let (ok, _, err) = rt(&root, &["delete", id]);
    assert!(ok, "delete failed: {err}");
}

#[test]
fn create_rejects_an_invalid_bundle_and_leaves_nothing_behind() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("state");
    let bad = work.path().join("bad");
    fs::create_dir_all(&bad).unwrap();
    let (ok, _, _) = rt(
        &root,
        &["create", "bad1", "--bundle", bad.to_str().unwrap()],
    );
    assert!(!ok, "create must reject a bundle without config.json");
    assert!(
        !root.join("bad1").exists(),
        "no container directory may be left behind"
    );
}
