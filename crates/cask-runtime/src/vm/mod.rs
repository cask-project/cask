//! The macOS VM backend (Version 1.5).
//!
//! Each container runs in its own VM. [`backend::MacosVm`] implements the runtime verbs. It starts
//! a per-container monitor, `cask-vmm`, which owns the VM. The monitor links libkrun, so the
//! monitor is built only with the `libkrun` feature. The rest of this module builds everywhere.

pub mod backend;
pub mod config;
pub mod protocol;

#[cfg(all(target_os = "macos", feature = "libkrun"))]
pub mod ffi;
#[cfg(all(target_os = "macos", feature = "libkrun"))]
pub mod monitor;
