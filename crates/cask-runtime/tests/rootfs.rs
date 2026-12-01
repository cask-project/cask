//! Root filesystem integration test (V1-3). It runs without the libtest harness.
//!
//! The parent unshares user, mount and PID namespaces, maps IDs, and re-executes
//! this binary as `--child`. The child is PID 1 in the new PID namespace, and its
//! `pivot_into_rootfs` call changes only its own root. The child checks:
//! - the bundle rootfs is `/`, and its files are visible;
//! - a host-only file is not visible;
//! - a bind mount is visible at its destination;
//! - `/proc` lists only PID 1;
//! - the old root has been detached.

#[cfg(target_os = "linux")]
fn main() {
    use cask_runtime::NamespaceKind::{Mount, Pid, User};
    use cask_runtime::namespaces::{map_rootless_ids, unshare_namespaces};
    use nix::unistd::{getgid, getuid};
    use std::env;
    use std::fs;
    use std::process::Command;

    if env::args().any(|a| a == "--child") {
        child();
        return;
    }

    let work = tempfile::tempdir().expect("tempdir");
    let rootfs = work.path().join("rootfs");
    let bind_src = work.path().join("bind-src");
    fs::create_dir_all(rootfs.join("etc")).unwrap();
    fs::write(rootfs.join("etc/marker.txt"), "from-rootfs").unwrap();
    fs::write(rootfs.join("etc/masked.txt"), "secret").unwrap();
    fs::create_dir_all(rootfs.join("etc/ro-dir")).unwrap();
    fs::create_dir_all(&bind_src).unwrap();
    fs::write(bind_src.join("bound.txt"), "from-bind").unwrap();
    fs::write(work.path().join("host-only.txt"), "host").unwrap();

    let host_uid = getuid().as_raw();
    let host_gid = getgid().as_raw();
    unshare_namespaces(&[User, Mount, Pid]).expect("unshare");
    map_rootless_ids(host_uid, host_gid).expect("map ids");

    let exe = env::current_exe().expect("current exe");
    let out = Command::new(exe)
        .arg("--child")
        .env("CASK_TEST_ROOTFS", &rootfs)
        .env("CASK_TEST_BIND_SRC", &bind_src)
        .output()
        .expect("spawn child");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "child failed\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(stdout.contains("rootfs: ok"), "child output: {stdout}");
    println!("rootfs: ok");
}

#[cfg(target_os = "linux")]
fn child() {
    use cask_runtime::{BindMount, pivot_into_rootfs};
    use std::env;
    use std::fs;
    use std::path::Path;

    let rootfs = env::var("CASK_TEST_ROOTFS").expect("rootfs env");
    let bind_src = env::var("CASK_TEST_BIND_SRC").expect("bind src env");
    let binds = [BindMount {
        source: bind_src.into(),
        destination: "/data".into(),
        read_only: true,
    }];
    let protections = cask_runtime::rootfs::Protections {
        masked: vec!["/etc/masked.txt".into()],
        readonly: vec!["/etc/ro-dir".into()],
    };
    pivot_into_rootfs(Path::new(&rootfs), &binds, &protections).expect("pivot into rootfs");

    assert_eq!(
        fs::read_to_string("/etc/marker.txt").expect("rootfs file"),
        "from-rootfs"
    );
    assert!(
        !Path::new("/host-only.txt").exists(),
        "host file must not be visible"
    );
    assert_eq!(
        fs::read_to_string("/data/bound.txt").expect("bind mount"),
        "from-bind"
    );
    assert!(fs::metadata("/data/bound.txt").is_ok());
    assert!(
        !Path::new("/.cask-old-root").exists(),
        "old root must be detached"
    );
    // A masked file is hidden: it reads as empty.
    assert_eq!(
        fs::read_to_string("/etc/masked.txt").expect("masked file"),
        "",
        "masked file must read empty"
    );
    // A read-only path cannot be written.
    assert!(
        fs::write("/etc/ro-dir/new.txt", "x").is_err(),
        "read-only path must reject writes"
    );

    let pids: Vec<String> = fs::read_dir("/proc")
        .expect("read /proc")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.chars().all(|c| c.is_ascii_digit()))
        .collect();
    assert_eq!(pids, vec!["1".to_owned()], "/proc must list only PID 1");
    println!("rootfs: ok");
}

#[cfg(not(target_os = "linux"))]
fn main() {
    println!("rootfs: skipped (Linux only)");
}
