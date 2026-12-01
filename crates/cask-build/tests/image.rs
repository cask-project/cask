//! Image config translation and rootfs caching (V2-13). These run on every platform: they
//! check the runtime config an image produces, not a running container.

use std::fs;
use std::path::Path;

use cask_build::{build, container_config, parse, rootfs_for};
use cask_content::BlobStore;
use cask_core::Sha256Digest;

fn put(store: &BlobStore, bytes: &[u8]) -> Sha256Digest {
    store.write_verified(bytes, None).unwrap()
}

/// Stores a config and a manifest that names it, as a pull would, with no layers.
fn image(store: &BlobStore, config: serde_json::Value) -> Sha256Digest {
    let config_digest = put(store, config.to_string().as_bytes());
    let manifest = serde_json::json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": {
            "mediaType": "application/vnd.oci.image.config.v1+json",
            "digest": config_digest.to_string(),
            "size": config.to_string().len()
        },
        "layers": []
    });
    put(store, manifest.to_string().as_bytes())
}

#[test]
fn the_config_sets_the_command_environment_directory_and_user() {
    let work = tempfile::tempdir().unwrap();
    let store = BlobStore::open(work.path().join("blobs")).unwrap();
    let rootfs = work.path().join("rootfs");
    fs::create_dir_all(rootfs.join("etc")).unwrap();
    fs::write(
        rootfs.join("etc/passwd"),
        "root:x:0:0:root:/root:/bin/sh\napp:x:1001:1002::/home/app:/bin/sh\n",
    )
    .unwrap();
    let manifest = image(
        &store,
        serde_json::json!({
            "os": "linux",
            "config": {
                "Entrypoint": ["/bin/app"],
                "Cmd": ["--default"],
                "Env": ["MODE=pulled"],
                "WorkingDir": "/work",
                "User": "app"
            }
        }),
    );

    let config = container_config(&store, &manifest, &rootfs, Path::new("/snap"), &[]).unwrap();
    assert_eq!(
        config["process"]["args"],
        serde_json::json!(["/bin/app", "--default"])
    );
    assert_eq!(config["process"]["cwd"], "/work");
    assert_eq!(config["process"]["user"]["uid"], 1001);
    assert_eq!(
        config["process"]["user"]["gid"], 1002,
        "a name takes its primary group"
    );
    let env: Vec<&str> = config["process"]["env"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(env.contains(&"MODE=pulled"));
    assert!(
        env.iter().any(|e| e.starts_with("PATH=")),
        "a default PATH is set"
    );
    assert_eq!(config["root"]["path"], "/snap");
}

#[test]
fn arguments_replace_the_command_but_keep_the_entrypoint() {
    let work = tempfile::tempdir().unwrap();
    let store = BlobStore::open(work.path().join("blobs")).unwrap();
    let manifest = image(
        &store,
        serde_json::json!({ "config": { "Entrypoint": ["/bin/app"], "Cmd": ["--default"] } }),
    );
    let config = container_config(
        &store,
        &manifest,
        work.path(),
        Path::new("/snap"),
        &["--other".to_string()],
    )
    .unwrap();
    assert_eq!(
        config["process"]["args"],
        serde_json::json!(["/bin/app", "--other"])
    );
    assert_eq!(config["process"]["user"]["uid"], 0, "no user means root");
    assert_eq!(config["process"]["cwd"], "/");
}

#[test]
fn an_image_with_no_command_is_an_error() {
    let work = tempfile::tempdir().unwrap();
    let store = BlobStore::open(work.path().join("blobs")).unwrap();
    let manifest = image(&store, serde_json::json!({ "config": {} }));
    let err = container_config(&store, &manifest, work.path(), Path::new("/s"), &[]).unwrap_err();
    assert!(err.to_string().contains("no command"), "{err}");
}

#[test]
fn an_unknown_user_is_reported() {
    let work = tempfile::tempdir().unwrap();
    let store = BlobStore::open(work.path().join("blobs")).unwrap();
    let manifest = image(
        &store,
        serde_json::json!({ "config": { "Cmd": ["x"], "User": "ghost" } }),
    );
    let err = container_config(&store, &manifest, work.path(), Path::new("/s"), &[]).unwrap_err();
    assert!(err.to_string().contains("user ghost not found"), "{err}");
}

#[test]
fn a_numeric_user_and_group_need_no_passwd_file() {
    let work = tempfile::tempdir().unwrap();
    let store = BlobStore::open(work.path().join("blobs")).unwrap();
    let manifest = image(
        &store,
        serde_json::json!({ "config": { "Cmd": ["x"], "User": "1000:2000" } }),
    );
    let config = container_config(&store, &manifest, work.path(), Path::new("/s"), &[]).unwrap();
    assert_eq!(config["process"]["user"]["uid"], 1000);
    assert_eq!(config["process"]["user"]["gid"], 2000);
}

#[test]
fn a_rootfs_is_materialized_once_and_then_reused() {
    let work = tempfile::tempdir().unwrap();
    let context = work.path().join("context");
    fs::create_dir_all(&context).unwrap();
    fs::write(context.join("app.txt"), "from the image").unwrap();
    let store = BlobStore::open(work.path().join("blobs")).unwrap();
    let scratch = work.path().join("scratch");
    fs::create_dir_all(&scratch).unwrap();
    let steps = parse("FROM scratch\nCOPY app.txt /srv/app.txt\n").unwrap();
    let out = build(
        &steps,
        &scratch,
        &context,
        &store,
        &work.path().join("state"),
        Path::new("/nonexistent"),
    )
    .unwrap();

    let cache = work.path().join("rootfs-cache");
    let first = rootfs_for(&store, &out.manifest_digest, &cache).unwrap();
    assert_eq!(
        fs::read_to_string(first.join("srv/app.txt")).unwrap(),
        "from the image"
    );
    // A later call returns the same directory without materializing again.
    fs::write(first.join("marker"), "kept").unwrap();
    let second = rootfs_for(&store, &out.manifest_digest, &cache).unwrap();
    assert_eq!(first, second);
    assert!(
        second.join("marker").exists(),
        "the cached rootfs must not be rebuilt"
    );
}
