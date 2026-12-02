#![forbid(unsafe_code)]
//! cask-build: turns a Containerfile into an OCI image (whitepaper section 4.5).

pub mod cache;
pub mod containerfile;
pub mod executor;
pub mod image;

pub use containerfile::{Form, Instruction, ParseError, RECIPE_FILE_NAMES, Step, parse};
pub use executor::{BuildError, BuildOutput, ImageConfig, StepOutcome, build, build_observed};
pub use image::{container_config, materialize, rootfs_for};
