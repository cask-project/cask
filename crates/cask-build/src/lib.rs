#![forbid(unsafe_code)]
//! cask-build: turns a Containerfile into an OCI image (whitepaper section 4.5).

pub mod containerfile;

pub use containerfile::{Form, Instruction, ParseError, RECIPE_FILE_NAMES, Step, parse};
