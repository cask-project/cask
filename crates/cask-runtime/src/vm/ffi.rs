//! The libkrun C API, behind safe wrappers (V1.5-1 spike, V1.5-6 binding).
//!
//! libkrun creates the VM in the process that calls [`Vm::start_enter`], and that process must
//! keep running for the VM's life. Only the VM monitor (`cask-vmm`) calls this module.
//!
//! The calls match `libkrun.h` from Homebrew. Each wrapper turns a C return code into a
//! `Result`, and each pointer it passes lives until the call returns.

#![allow(unsafe_code)]

use std::ffi::{CString, c_char};
use std::path::Path;

#[link(name = "krun")]
unsafe extern "C" {
    fn krun_create_ctx() -> i32;
    fn krun_set_vm_config(ctx_id: u32, num_vcpus: u8, ram_mib: u32) -> i32;
    fn krun_set_root(ctx_id: u32, root_path: *const c_char) -> i32;
    fn krun_add_vsock_port2(ctx_id: u32, port: u32, c_filepath: *const c_char, listen: bool)
    -> i32;
    fn krun_set_exec(
        ctx_id: u32,
        exec_path: *const c_char,
        argv: *const *const c_char,
        envp: *const *const c_char,
    ) -> i32;
    fn krun_start_enter(ctx_id: u32) -> i32;
}

/// A libkrun VM configuration. Created with [`Vm::create`], it is run by [`Vm::start_enter`].
#[derive(Debug)]
pub struct Vm {
    ctx: u32,
}

impl Vm {
    /// Creates a VM context.
    pub fn create() -> Result<Self, String> {
        let ctx = unsafe { krun_create_ctx() };
        if ctx < 0 {
            return Err(format!("krun_create_ctx failed: {ctx}"));
        }
        Ok(Self { ctx: ctx as u32 })
    }

    /// Sets the vCPU count and memory, the root directory, and the vsock port that maps to a
    /// Unix socket on the host. The guest connects to the port, and the bytes reach the socket.
    pub fn configure(
        &self,
        vcpus: u8,
        ram_mib: u32,
        root: &Path,
        port: u32,
        socket: &Path,
    ) -> Result<(), String> {
        check("krun_set_vm_config", unsafe {
            krun_set_vm_config(self.ctx, vcpus, ram_mib)
        })?;
        let root = c_string(root)?;
        check("krun_set_root", unsafe {
            krun_set_root(self.ctx, root.as_ptr())
        })?;
        let socket = c_string(socket)?;
        check("krun_add_vsock_port2", unsafe {
            krun_add_vsock_port2(self.ctx, port, socket.as_ptr(), false)
        })
    }

    /// Sets the program the VM runs as its init, with its argument and environment lists.
    pub fn exec(&self, program: &str, argv: &[&str], envp: &[&str]) -> Result<(), String> {
        let program = c_str(program)?;
        let argv_owned = c_list(argv)?;
        let envp_owned = c_list(envp)?;
        let argv_ptrs = pointers(&argv_owned);
        let envp_ptrs = pointers(&envp_owned);
        check("krun_set_exec", unsafe {
            krun_set_exec(
                self.ctx,
                program.as_ptr(),
                argv_ptrs.as_ptr(),
                envp_ptrs.as_ptr(),
            )
        })
    }

    /// Starts the VM and blocks while it runs. Returns only if libkrun fails before the VM runs,
    /// with its return code. When the guest powers off, the process exits from inside libkrun.
    pub fn start_enter(&self) -> i32 {
        unsafe { krun_start_enter(self.ctx) }
    }
}

fn check(call: &str, code: i32) -> Result<(), String> {
    if code < 0 {
        Err(format!("{call} failed: {code}"))
    } else {
        Ok(())
    }
}

fn c_string(path: &Path) -> Result<CString, String> {
    c_str(&path.display().to_string())
}

fn c_str(text: &str) -> Result<CString, String> {
    CString::new(text).map_err(|_| format!("{text:?} holds a NUL byte"))
}

fn c_list(items: &[&str]) -> Result<Vec<CString>, String> {
    items.iter().map(|item| c_str(item)).collect()
}

/// A NULL-terminated array of pointers into `strings`, for a C `char *const[]`.
fn pointers(strings: &[CString]) -> Vec<*const c_char> {
    let mut ptrs: Vec<*const c_char> = strings.iter().map(|s| s.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    ptrs
}
