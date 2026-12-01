//! Generates Rust bindings from the protobuf sources in `proto/`.
//!
//! The protobuf compiler is `protox`, a pure-Rust implementation, so building
//! this crate does not need a system `protoc`.

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=proto");
    let fds = protox::compile(["cask/v1/api.proto"], ["proto"])?;
    prost_build::Config::new().compile_fds(fds)?;
    Ok(())
}
