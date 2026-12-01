//! Overlay backend test (V2-6). It runs without the libtest harness, because unsharing
//! a user namespace requires a single-threaded process.
//!
//! It checks that the kernel backend is selected on this kernel, and that the forced
//! fuse-overlayfs backend, when installed, gives the same merged view and unmounts cleanly.

#[cfg(target_os = "linux")]
fn main() {
    use cask_snapshot::SnapshotStore;
    use cask_snapshot::backend::{FuseOverlay, OverlayBackend, find_on_path, select_backend};
    use nix::sched::{CloneFlags, unshare};
    use nix::unistd::{getgid, getuid};
    use std::fs;

    let (uid, gid) = (getuid().as_raw(), getgid().as_raw());
    unshare(CloneFlags::CLONE_NEWUSER | CloneFlags::CLONE_NEWNS)
        .expect("unshare user and mount namespaces");
    fs::write("/proc/self/setgroups", "deny\n").expect("deny setgroups");
    fs::write("/proc/self/uid_map", format!("0 {uid} 1\n")).expect("map uid");
    fs::write("/proc/self/gid_map", format!("0 {gid} 1\n")).expect("map gid");

    let work = tempfile::tempdir().expect("tempdir");
    let base = work.path().join("base");
    fs::create_dir_all(&base).unwrap();
    fs::write(base.join("f.txt"), "from-base").unwrap();
    let store = SnapshotStore::open(work.path().join("snaps")).unwrap();

    // The default backend on this kernel is the kernel's overlayfs.
    let default = select_backend(false).expect("a backend is available");
    assert_eq!(
        default.name(),
        "kernel",
        "kernel overlayfs should be selected on 5.11+"
    );
    let snap = store.create("kernel-snap", vec![base.clone()]).unwrap();
    default.mount(&snap).expect("kernel mount");
    assert_eq!(
        fs::read_to_string(snap.merged.join("f.txt")).unwrap(),
        "from-base"
    );
    default.unmount(&snap).expect("kernel unmount");

    // The forced fuse-overlayfs backend, when it is installed.
    match find_on_path("fuse-overlayfs") {
        Some(bin) => {
            let fuse = FuseOverlay::new(bin);
            let snap = store.create("fuse-snap", vec![base.clone()]).unwrap();
            fuse.mount(&snap).expect("fuse-overlayfs mount");
            assert_eq!(
                fs::read_to_string(snap.merged.join("f.txt")).unwrap(),
                "from-base"
            );
            fuse.unmount(&snap).expect("fuse-overlayfs unmount");
            println!("overlay backend: kernel and fuse-overlayfs ok");
        }
        None => println!("overlay backend: kernel ok, fuse-overlayfs not installed (skipped)"),
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    println!("overlay backend: skipped (Linux only)");
}
