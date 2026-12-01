//! Overlay mount test (V2-5). It runs without the libtest harness, because unsharing a
//! user namespace requires a single-threaded process.
//!
//! It unshares user and mount namespaces, maps IDs, and checks:
//! - the merged view shows the topmost layer's file, and files from lower layers;
//! - a child snapshot sees its parent's changes;
//! - after unmount, the mount is gone from /proc/self/mountinfo.

#[cfg(target_os = "linux")]
fn main() {
    use cask_snapshot::SnapshotStore;
    use nix::sched::{CloneFlags, unshare};
    use nix::unistd::{getgid, getuid};
    use std::fs;
    use std::path::PathBuf;

    // Read the host IDs before unsharing: they read as overflow IDs afterwards.
    let (uid, gid) = (getuid().as_raw(), getgid().as_raw());
    unshare(CloneFlags::CLONE_NEWUSER | CloneFlags::CLONE_NEWNS)
        .expect("unshare user and mount namespaces");
    fs::write("/proc/self/setgroups", "deny\n").expect("deny setgroups");
    fs::write("/proc/self/uid_map", format!("0 {uid} 1\n")).expect("map uid");
    fs::write("/proc/self/gid_map", format!("0 {gid} 1\n")).expect("map gid");

    let work = tempfile::tempdir().expect("tempdir");
    let base = work.path().join("layer-base");
    let top = work.path().join("layer-top");
    fs::create_dir_all(&base).unwrap();
    fs::create_dir_all(&top).unwrap();
    fs::write(base.join("a.txt"), "base-a").unwrap();
    fs::write(base.join("b.txt"), "base-b").unwrap();
    fs::write(top.join("b.txt"), "top-b").unwrap();
    fs::write(top.join("c.txt"), "top-c").unwrap();

    let store = SnapshotStore::open(work.path().join("snapshots")).expect("open store");
    // Topmost first: the top layer shadows the base layer.
    let parent = store
        .create("parent", vec![top.clone(), base.clone()])
        .expect("create parent");
    parent.mount().expect("mount parent overlay");
    assert_eq!(
        fs::read_to_string(parent.merged.join("a.txt")).unwrap(),
        "base-a"
    );
    assert_eq!(
        fs::read_to_string(parent.merged.join("b.txt")).unwrap(),
        "top-b",
        "top layer must shadow base"
    );
    assert_eq!(
        fs::read_to_string(parent.merged.join("c.txt")).unwrap(),
        "top-c"
    );

    // A write through the merged view lands in the parent's upper directory.
    fs::write(parent.merged.join("d.txt"), "from-parent").unwrap();
    parent.unmount().expect("unmount parent");
    assert!(
        parent.upper.join("d.txt").exists(),
        "changes must be in the upper directory"
    );

    // A child sees its parent's changes, and its lower layers.
    let child = store.child_of(&parent, "child").expect("create child");
    child.mount().expect("mount child overlay");
    assert_eq!(
        fs::read_to_string(child.merged.join("d.txt")).unwrap(),
        "from-parent"
    );
    assert_eq!(
        fs::read_to_string(child.merged.join("b.txt")).unwrap(),
        "top-b"
    );
    child.unmount().expect("unmount child");

    // After unmount, no overlay mount remains at the child's merged path.
    let mountinfo = fs::read_to_string("/proc/self/mountinfo").unwrap();
    let merged: PathBuf = child.merged.clone();
    assert!(
        !mountinfo
            .lines()
            .any(|l| l.split_whitespace().nth(4) == Some(merged.to_str().unwrap())),
        "overlay must not remain mounted"
    );
    println!("overlay: ok");
}

#[cfg(not(target_os = "linux"))]
fn main() {
    println!("overlay: skipped (Linux only)");
}
