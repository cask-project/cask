// Links libkrun for the VM monitor. The monitor is built only with the `libkrun` feature on
// macOS. libkrun comes from Homebrew, at LIBKRUN_DIR or /opt/homebrew/lib.
fn main() {
    println!("cargo:rerun-if-env-changed=LIBKRUN_DIR");
    let macos = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos");
    if macos && std::env::var_os("CARGO_FEATURE_LIBKRUN").is_some() {
        let dir = std::env::var("LIBKRUN_DIR").unwrap_or_else(|_| "/opt/homebrew/lib".into());
        println!("cargo:rustc-link-search=native={dir}");
    }
}
