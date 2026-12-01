//! End-to-end tests of `cask build` (V2-12). They run the real binary with a temporary store,
//! and need no daemon. They run on every platform, since these recipes contain no RUN.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn cask_bin() -> &'static str {
    env!("CARGO_BIN_EXE_cask")
}

fn build(store: &Path, args: &[&str]) -> Output {
    Command::new(cask_bin())
        .arg("build")
        .arg("--store")
        .arg(store)
        .args(args)
        .output()
        .expect("run cask build")
}

fn context(dir: &Path, recipe_name: &str, recipe: &str) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join(recipe_name), recipe).unwrap();
    fs::write(dir.join("app.txt"), "app").unwrap();
}

#[test]
fn a_build_tags_the_image_and_the_tag_resolves_after_it() {
    let work = tempfile::tempdir().unwrap();
    let store = work.path().join("store");
    let ctx = work.path().join("ctx");
    context(
        &ctx,
        "Containerfile",
        "FROM scratch\nCOPY app.txt /srv/app.txt\nENV MODE=x\n",
    );

    let out = build(&store, &["-t", "app:1", ctx.to_str().unwrap()]);
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "build failed: {stderr}");
    assert!(stdout.starts_with("sha256:"), "stdout: {stdout}");
    assert!(
        stderr.contains("Step 1/3 : FROM scratch"),
        "stderr: {stderr}"
    );
    assert!(
        stderr.contains("Step 2/3 : COPY app.txt /srv/app.txt"),
        "stderr: {stderr}"
    );
    assert!(
        stderr.contains("Successfully tagged app:1"),
        "stderr: {stderr}"
    );

    let tag = fs::read_to_string(store.join("refs/app:1")).expect("tag file");
    assert_eq!(tag, stdout, "the tag must point at the new manifest");
}

#[test]
fn a_dockerfile_is_found_by_default_and_by_flag() {
    let work = tempfile::tempdir().unwrap();
    let store = work.path().join("store");
    let ctx = work.path().join("ctx");
    context(&ctx, "Dockerfile", "FROM scratch\nCOPY app.txt /a\n");

    let implicit = build(&store, &["-t", "docker:one", ctx.to_str().unwrap()]);
    assert!(
        implicit.status.success(),
        "{}",
        String::from_utf8_lossy(&implicit.stderr)
    );

    let explicit = build(
        &store,
        &[
            "-f",
            ctx.join("Dockerfile").to_str().unwrap(),
            "-t",
            "docker:two",
            ctx.to_str().unwrap(),
        ],
    );
    assert!(
        explicit.status.success(),
        "{}",
        String::from_utf8_lossy(&explicit.stderr)
    );
}

#[test]
fn a_repeated_build_reports_cache_use_and_a_built_image_can_be_a_base() {
    let work = tempfile::tempdir().unwrap();
    let store = work.path().join("store");
    let ctx = work.path().join("ctx");
    context(
        &ctx,
        "Containerfile",
        "FROM scratch\nCOPY app.txt /srv/app.txt\n",
    );
    assert!(
        build(&store, &["-t", "base:1", ctx.to_str().unwrap()])
            .status
            .success()
    );

    let again = build(&store, &["-t", "base:1", ctx.to_str().unwrap()]);
    let stderr = String::from_utf8_lossy(&again.stderr).into_owned();
    assert!(again.status.success(), "{stderr}");
    assert!(stderr.contains("Using cache"), "stderr: {stderr}");

    // The base is materialized from the stored layers, so a build on top of it works.
    fs::write(
        ctx.join("Containerfile"),
        "FROM base:1\nCOPY app.txt /top.txt\n",
    )
    .unwrap();
    let child = build(&store, &["-t", "child:1", ctx.to_str().unwrap()]);
    assert!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stderr)
    );
}

#[test]
fn a_failing_instruction_exits_non_zero_and_is_named() {
    let work = tempfile::tempdir().unwrap();
    let store = work.path().join("store");
    let ctx = work.path().join("ctx");
    context(
        &ctx,
        "Containerfile",
        "FROM scratch\nCOPY app.txt /a\nCOPY nothere /b\n",
    );

    let out = build(&store, &["-t", "bad:1", ctx.to_str().unwrap()]);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(out.status.code(), Some(1), "stderr: {stderr}");
    assert!(
        stderr.contains("failed instruction: COPY nothere /b"),
        "stderr: {stderr}"
    );
    assert!(
        !store.join("refs/bad:1").exists(),
        "a failed build must not tag"
    );
}

#[test]
fn a_missing_base_image_is_reported() {
    let work = tempfile::tempdir().unwrap();
    let store = work.path().join("store");
    let ctx = work.path().join("ctx");
    context(&ctx, "Containerfile", "FROM nosuch:1\nCOPY app.txt /a\n");

    let out = build(&store, &["-t", "x:1", ctx.to_str().unwrap()]);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr.contains("FROM nosuch:1: no such image"),
        "stderr: {stderr}"
    );
}

#[test]
fn a_missing_tag_is_a_usage_error() {
    let work = tempfile::tempdir().unwrap();
    let ctx = work.path().join("ctx");
    context(&ctx, "Containerfile", "FROM scratch\n");
    let out = build(&work.path().join("store"), &[ctx.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("-t NAME[:TAG] is required"));
}
