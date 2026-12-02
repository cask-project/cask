//! Build executor tests (V2-9). RUN steps need Linux and the cask-shim binary, which
//! `cargo test --workspace` builds next to the test binary.

use std::fs;
use std::path::{Path, PathBuf};

use cask_build::{BuildError, build, parse};
use cask_content::BlobStore;

/// A base rootfs with `bin`, `lib` and `usr` links, as a merged-/usr image has them.
fn base_rootfs(dir: &Path) -> PathBuf {
    let root = dir.join("base");
    fs::create_dir_all(root.join("usr")).unwrap();
    fs::create_dir_all(root.join("etc")).unwrap();
    // The dynamic loader lives under /lib64 on x86_64, so link it when the host has it.
    let mut names = vec!["bin", "lib"];
    if fs::symlink_metadata("/lib64").is_ok() {
        names.push("lib64");
    }
    for name in names {
        std::os::unix::fs::symlink(format!("usr/{name}"), root.join(name)).unwrap();
    }
    root
}

/// The cask-shim binary in the workspace target directory. `cargo build --workspace`
/// puts it there. The test binary's own path does not reliably lead back to that directory.
#[cfg(target_os = "linux")]
fn shim() -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"));
    let shim = target.join("debug/cask-shim");
    assert!(
        shim.is_file(),
        "build the workspace first: {} is missing",
        shim.display()
    );
    shim
}

/// The paths of the entries in a stored uncompressed layer.
#[cfg(target_os = "linux")]
fn layer_entries(store: &BlobStore, digest: &cask_core::Sha256Digest) -> Vec<String> {
    use std::io::Read;
    let mut data = Vec::new();
    store
        .open_blob(digest)
        .unwrap()
        .read_to_end(&mut data)
        .unwrap();
    let mut archive = tar::Archive::new(&data[..]);
    archive
        .entries()
        .unwrap()
        .map(|e| e.unwrap().path().unwrap().to_string_lossy().into_owned())
        .collect()
}

#[cfg(target_os = "linux")]
#[test]
fn copy_run_env_and_cmd_produce_layers_and_config() {
    let work = tempfile::tempdir().unwrap();
    let base = base_rootfs(work.path());
    let context = work.path().join("context");
    fs::create_dir_all(&context).unwrap();
    fs::write(context.join("app.txt"), "app").unwrap();
    let store = BlobStore::open(work.path().join("blobs")).unwrap();
    let state = work.path().join("state");

    let steps = parse(
        "FROM base\nCOPY app.txt /srv/app.txt\nRUN echo hi > /x\nENV GREETING=hi\nCMD [\"/bin/true\"]\n",
    )
    .unwrap();
    let out = build(&steps, &base, &context, &store, &state, &shim()).unwrap();

    assert_eq!(out.layers.len(), 2, "COPY and RUN each change files");
    assert!(
        layer_entries(&store, &out.layers[0].digest)
            .iter()
            .any(|p| p == "srv/app.txt")
    );
    assert!(
        layer_entries(&store, &out.layers[1].digest)
            .iter()
            .any(|p| p == "x")
    );
    assert_eq!(out.config.env, vec!["GREETING=hi".to_string()]);
    assert_eq!(out.config.cmd, vec!["/bin/true".to_string()]);
}

#[cfg(target_os = "linux")]
#[test]
fn a_failing_run_stops_the_build_and_keeps_earlier_layers() {
    let work = tempfile::tempdir().unwrap();
    let base = base_rootfs(work.path());
    let context = work.path().join("context");
    fs::create_dir_all(&context).unwrap();
    fs::write(context.join("a"), "a").unwrap();
    let store = BlobStore::open(work.path().join("blobs")).unwrap();
    let state = work.path().join("state");

    let steps = parse("FROM base\nCOPY a /a\nRUN exit 3\nCOPY a /after\n").unwrap();
    let err = build(&steps, &base, &context, &store, &state, &shim()).unwrap_err();
    assert!(
        matches!(
            err,
            BuildError::RunFailed {
                line: 3,
                code: 3,
                ..
            }
        ),
        "{err:?}"
    );
    let blobs = fs::read_dir(work.path().join("blobs/blobs/sha256"))
        .unwrap()
        .count();
    assert!(
        blobs >= 1,
        "the COPY layer before the failure must remain in the store"
    );
}

#[test]
fn a_missing_copy_source_is_reported_with_its_line() {
    let work = tempfile::tempdir().unwrap();
    let base = base_rootfs(work.path());
    let context = work.path().join("context");
    fs::create_dir_all(&context).unwrap();
    let store = BlobStore::open(work.path().join("blobs")).unwrap();
    let steps = parse("FROM base\n\nCOPY nothere /x\n").unwrap();
    let err = build(
        &steps,
        &base,
        &context,
        &store,
        &work.path().join("state"),
        Path::new("/nonexistent"),
    )
    .unwrap_err();
    assert!(
        matches!(err, BuildError::MissingSource { line: 3, .. }),
        "{err:?}"
    );
}

#[test]
fn the_first_instruction_must_be_from() {
    let work = tempfile::tempdir().unwrap();
    let base = base_rootfs(work.path());
    let store = BlobStore::open(work.path().join("blobs")).unwrap();
    let steps = parse("COPY a /a\n").unwrap();
    let err = build(
        &steps,
        &base,
        work.path(),
        &store,
        &work.path().join("state"),
        Path::new("/x"),
    )
    .unwrap_err();
    assert!(matches!(err, BuildError::MissingFrom), "{err:?}");
}

/// Builds with no RUN step, so it runs on every platform. The same inputs in two
/// different directories give the same digests, and changing one file changes only
/// the layer that holds it.
#[test]
fn the_same_inputs_give_the_same_digests_in_different_directories() {
    let run = |label: &str, app: &str| {
        let work = tempfile::tempdir().unwrap();
        let base = base_rootfs(work.path());
        let context = work.path().join(format!("context-{label}"));
        fs::create_dir_all(&context).unwrap();
        fs::write(context.join("app.txt"), app).unwrap();
        fs::write(context.join("other.txt"), "stable").unwrap();
        let store = BlobStore::open(work.path().join("blobs")).unwrap();
        let steps = parse(
            "FROM base\nCOPY app.txt /srv/app.txt\nCOPY other.txt /srv/other.txt\nENV MODE=fixed\n",
        )
        .unwrap();
        let out = build(
            &steps,
            &base,
            &context,
            &store,
            &work.path().join("state"),
            Path::new("/nonexistent"),
        )
        .unwrap();
        (out, work)
    };
    let (first, _a) = run("a", "same content");
    let (second, _b) = run("b", "same content");
    assert_eq!(
        first, second,
        "identical inputs must give identical layers, base digest and config"
    );

    let (changed, _c) = run("c", "different content");
    assert_eq!(
        changed.base_digest, first.base_digest,
        "the base is unchanged"
    );
    assert_eq!(changed.layers.len(), first.layers.len());
    assert_ne!(
        changed.layers[0].digest, first.layers[0].digest,
        "the changed file's layer changes"
    );
    assert_eq!(
        changed.layers[1].digest, first.layers[1].digest,
        "other layers stay the same"
    );
}

/// A repeated build with the same inputs replays every COPY from the cache and gives the
/// same image. A RUN-free recipe runs on every platform.
#[test]
fn a_repeated_build_hits_the_cache_for_every_copy() {
    let work = tempfile::tempdir().unwrap();
    let base = base_rootfs(work.path());
    let context = work.path().join("context");
    fs::create_dir_all(&context).unwrap();
    fs::write(context.join("app.txt"), "app").unwrap();
    let store = BlobStore::open(work.path().join("blobs")).unwrap();
    let state = work.path().join("state");
    let steps = parse("FROM base\nCOPY app.txt /srv/app.txt\nENV MODE=fixed\n").unwrap();
    let go = || {
        build(
            &steps,
            &base,
            &context,
            &store,
            &state,
            Path::new("/nonexistent"),
        )
        .unwrap()
    };

    let first = go();
    assert_eq!(first.cache_hits, 0, "a fresh store has nothing cached");
    let second = go();
    assert_eq!(second.cache_hits, 1, "the COPY must come from the cache");
    assert_eq!(second.layers, first.layers);
    assert_eq!(second.manifest_digest, first.manifest_digest);
    assert_eq!(second.config_digest, first.config_digest);
}

/// Changing a source file changes its COPY key, so that COPY and the steps after it miss.
#[test]
fn a_changed_source_misses_the_cache() {
    let work = tempfile::tempdir().unwrap();
    let base = base_rootfs(work.path());
    let context = work.path().join("context");
    fs::create_dir_all(&context).unwrap();
    fs::write(context.join("app.txt"), "one").unwrap();
    let store = BlobStore::open(work.path().join("blobs")).unwrap();
    let state = work.path().join("state");
    let steps = parse("FROM base\nCOPY app.txt /srv/a\nCOPY app.txt /srv/b\n").unwrap();
    let go = || {
        build(
            &steps,
            &base,
            &context,
            &store,
            &state,
            Path::new("/nonexistent"),
        )
        .unwrap()
    };
    let first = go();
    fs::write(context.join("app.txt"), "two").unwrap();
    let rebuilt = go();
    assert_eq!(
        rebuilt.cache_hits, 0,
        "a changed source must not hit the cache, and neither may the COPY after it"
    );
    assert_ne!(
        rebuilt.layers[0].digest, first.layers[0].digest,
        "the new contents make a new layer"
    );
}

/// A RUN whose result is cached is replayed without running. The second build gets a shim
/// path that does not exist, so it succeeds only if the RUN never runs.
#[cfg(target_os = "linux")]
#[test]
fn a_cached_run_is_replayed_without_running_the_container() {
    let work = tempfile::tempdir().unwrap();
    let base = base_rootfs(work.path());
    let context = work.path().join("context");
    fs::create_dir_all(&context).unwrap();
    let store = BlobStore::open(work.path().join("blobs")).unwrap();
    let state = work.path().join("state");
    let steps = parse("FROM base\nRUN echo hi > /x\n").unwrap();

    let first = build(&steps, &base, &context, &store, &state, &shim()).unwrap();
    assert_eq!(first.runs, 1);
    assert_eq!(first.cache_hits, 0);

    let second = build(
        &steps,
        &base,
        &context,
        &store,
        &state,
        Path::new("/nonexistent"),
    )
    .expect("a cached RUN must not need the shim");
    assert_eq!(second.runs, 0);
    assert_eq!(second.cache_hits, 1);
    assert_eq!(second.layers, first.layers);
}

/// The manifest and config blobs parse as OCI documents and name the built layers.
#[test]
fn the_assembled_manifest_names_its_layers_and_config() {
    use cask_content::manifest::parse_manifest;
    use std::io::Read;

    let work = tempfile::tempdir().unwrap();
    let base = base_rootfs(work.path());
    let context = work.path().join("context");
    fs::create_dir_all(&context).unwrap();
    fs::write(context.join("app.txt"), "app").unwrap();
    let store = BlobStore::open(work.path().join("blobs")).unwrap();
    let steps =
        parse("FROM base\nCOPY app.txt /srv/app.txt\nENV MODE=fixed\nCMD [\"/bin/true\"]\n")
            .unwrap();
    let out = build(
        &steps,
        &base,
        &context,
        &store,
        &work.path().join("state"),
        Path::new("/nonexistent"),
    )
    .unwrap();

    let read = |d: &cask_core::Sha256Digest| {
        let mut data = Vec::new();
        store.open_blob(d).unwrap().read_to_end(&mut data).unwrap();
        data
    };
    let manifest = parse_manifest(&read(&out.manifest_digest)).expect("manifest parses");
    assert_eq!(manifest.layers().len(), out.layers.len());
    for (descriptor, layer) in manifest.layers().iter().zip(&out.layers) {
        assert_eq!(descriptor.digest().to_string(), layer.digest.to_string());
        assert_eq!(descriptor.size(), layer.size);
    }
    assert_eq!(
        manifest.config().digest().to_string(),
        out.config_digest.to_string()
    );

    let config: serde_json::Value = serde_json::from_slice(&read(&out.config_digest)).unwrap();
    assert_eq!(config["os"], "linux");
    assert_eq!(config["config"]["Env"][0], "MODE=fixed");
    assert_eq!(config["config"]["Cmd"][0], "/bin/true");
    assert_eq!(
        config["rootfs"]["diff_ids"].as_array().unwrap().len(),
        out.layers.len()
    );
}

/// An image built from a scratch base can be materialized back into a rootfs, and the
/// files in it are the ones the build wrote.
#[test]
fn a_built_image_materializes_back_into_its_rootfs() {
    let work = tempfile::tempdir().unwrap();
    let context = work.path().join("context");
    fs::create_dir_all(&context).unwrap();
    fs::write(context.join("app.txt"), "from the build").unwrap();
    let store = BlobStore::open(work.path().join("blobs")).unwrap();
    let steps = parse("FROM scratch\nCOPY app.txt /srv/app.txt\n").unwrap();
    let scratch = work.path().join("scratch");
    fs::create_dir_all(&scratch).unwrap();
    let out = build(
        &steps,
        &scratch,
        &context,
        &store,
        &work.path().join("state"),
        Path::new("/nonexistent"),
    )
    .unwrap();

    let rootfs = work.path().join("rootfs");
    cask_build::materialize(&store, &out.manifest_digest, &rootfs).unwrap();
    assert_eq!(
        fs::read_to_string(rootfs.join("srv/app.txt")).unwrap(),
        "from the build"
    );
}
