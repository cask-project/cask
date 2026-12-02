//! The guest init for the macOS VM backend (whitepaper section 11, V1.5-3).
//!
//! libkrun starts this binary as PID 1 in the guest. It connects to the host over vsock, reads
//! the bundle's process configuration, mounts the filesystems the bundle asks for, runs the
//! entrypoint with the configured user, working directory and environment, and reports the exit
//! status over the same connection. Then it powers the VM off.
//!
//! The binary is `no_std` and makes raw aarch64 Linux system calls, so it links without libc.
//! `scripts/build-guest-init.sh` builds it reproducibly.
//!
//! Configuration, host to guest: newline-terminated records, ending with `end`.
//!
//! - `arg=VALUE`: one argv entry, in order. At least one is required.
//! - `env=NAME=value`: one environment entry.
//! - `cwd=PATH`: the working directory. The default is `/`.
//! - `uid=N` and `gid=N`: the numeric user and group. The default is 0.
//! - `mount=TYPE TARGET`: mount a filesystem of TYPE (such as `proc`, `sysfs`, `tmpfs`) at TARGET.
//!
//! Reports, guest to host: `exit N` when the entrypoint exits with status N (128 plus the signal
//! number if it was killed by a signal), or `error WHAT [ERRNO]` if the init could not run it.

#![no_std]
#![no_main]

use core::arch::{asm, global_asm};
use core::ffi::c_void;
use core::mem::size_of;
use core::panic::PanicInfo;

/// The host's vsock context ID (`VMADDR_CID_HOST`).
const HOST_CID: u32 = 2;
/// The vsock port the host listens on. libkrun maps it to a Unix socket on the host.
const HOST_PORT: u32 = 1024;
const AF_VSOCK: u16 = 40;
const SOCK_STREAM: usize = 1;

/// Room for the whole configuration message.
const CONFIG_BYTES: usize = 64 * 1024;
const MAX_ARGS: usize = 256;
const MAX_ENV: usize = 256;
const MAX_MOUNTS: usize = 16;

const SYS_MKDIRAT: usize = 34;
const SYS_MOUNT: usize = 40;
const SYS_CHDIR: usize = 49;
const SYS_CLOSE: usize = 57;
const SYS_READ: usize = 63;
const SYS_WRITE: usize = 64;
const SYS_SYNC: usize = 81;
const SYS_EXIT_GROUP: usize = 94;
const SYS_REBOOT: usize = 142;
const SYS_SETGID: usize = 144;
const SYS_SETUID: usize = 146;
const SYS_SOCKET: usize = 198;
const SYS_CONNECT: usize = 203;
const SYS_CLONE: usize = 220;
const SYS_KILL: usize = 129;
const SYS_NANOSLEEP: usize = 101;
const SYS_FCNTL: usize = 25;
const SYS_EXECVE: usize = 221;
const SYS_WAIT4: usize = 260;

const AT_FDCWD: usize = (-100isize) as usize;
const SIGCHLD: usize = 17;
const EINTR: isize = -4;
const EBUSY: isize = -16;
const F_SETFL: usize = 4;
const O_NONBLOCK: usize = 0x800;
const WNOHANG: usize = 1;
const REBOOT_MAGIC1: usize = 0xfee1_dead;
const REBOOT_MAGIC2: usize = 672_274_793;
const REBOOT_POWER_OFF: usize = 0x4321_fedc;

global_asm!(
    ".globl _start",
    "_start:",
    "mov x0, sp",
    "bl guest_main",
    "brk #0",
);

/// Makes a system call with up to five arguments. Returns the result, or a negative errno.
///
/// # Safety
///
/// Each argument must be valid for the call. Pointer arguments must point to memory that is
/// valid for the access the kernel makes.
#[inline(always)]
unsafe fn syscall(nr: usize, a0: usize, a1: usize, a2: usize, a3: usize, a4: usize) -> isize {
    let ret: isize;
    unsafe {
        asm!(
            "svc 0",
            inlateout("x0") a0 => ret,
            in("x1") a1,
            in("x2") a2,
            in("x3") a3,
            in("x4") a4,
            in("x8") nr,
            options(nostack),
        );
    }
    ret
}

fn write_all(fd: usize, mut bytes: &[u8]) {
    while !bytes.is_empty() {
        let n = unsafe { syscall(SYS_WRITE, fd, bytes.as_ptr() as usize, bytes.len(), 0, 0) };
        if n <= 0 {
            return;
        }
        bytes = &bytes[n as usize..];
    }
}

fn write_number(fd: usize, mut n: u32) {
    let mut digits = [0u8; 10];
    let mut i = digits.len();
    loop {
        i -= 1;
        digits[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    write_all(fd, &digits[i..]);
}

/// Turns the powered-off request into a VM shutdown. Only the init may call it.
fn power_off() -> ! {
    unsafe {
        syscall(SYS_SYNC, 0, 0, 0, 0, 0);
        syscall(
            SYS_REBOOT,
            REBOOT_MAGIC1,
            REBOOT_MAGIC2,
            REBOOT_POWER_OFF,
            0,
            0,
        );
    }
    loop {
        core::hint::spin_loop();
    }
}

/// Reports an error to the host and powers the VM off.
fn fail(fd: usize, what: &[u8]) -> ! {
    write_all(fd, what);
    write_all(fd, b"\n");
    power_off()
}

/// Reports an error with the errno it failed with, then powers the VM off.
fn fail_errno(fd: usize, what: &[u8], errno: isize) -> ! {
    write_all(fd, what);
    write_all(fd, b" ");
    write_number(fd, (-errno) as u32);
    write_all(fd, b"\n");
    power_off()
}

#[repr(C)]
struct SockAddrVm {
    family: u16,
    reserved: u16,
    port: u32,
    cid: u32,
    zero: [u8; 4],
}

/// Connects a vsock socket to the host. Returns the socket, or a negative errno.
fn connect_host() -> isize {
    let fd = unsafe { syscall(SYS_SOCKET, AF_VSOCK as usize, SOCK_STREAM, 0, 0, 0) };
    if fd < 0 {
        return fd;
    }
    let addr = SockAddrVm {
        family: AF_VSOCK,
        reserved: 0,
        port: HOST_PORT,
        cid: HOST_CID,
        zero: [0; 4],
    };
    let r = unsafe {
        syscall(
            SYS_CONNECT,
            fd as usize,
            &addr as *const SockAddrVm as usize,
            size_of::<SockAddrVm>(),
            0,
            0,
        )
    };
    if r < 0 {
        return r;
    }
    fd
}

/// Reads the configuration message into `arena`, through its `end` record. Each newline becomes
/// a NUL byte, so every record is a C string. Returns the message length, or `None` if it does
/// not fit or the connection ends first.
fn read_config(fd: usize, arena: &mut [u8]) -> Option<usize> {
    let mut len = 0;
    let mut byte = [0u8; 1];
    loop {
        if len == arena.len() {
            return None;
        }
        let n = unsafe { syscall(SYS_READ, fd, byte.as_mut_ptr() as usize, 1, 0, 0) };
        if n != 1 {
            return None;
        }
        arena[len] = byte[0];
        len += 1;
        let text = &arena[..len];
        if text == b"end\n" || text.ends_with(b"\nend\n") {
            break;
        }
    }
    for b in &mut arena[..len] {
        if *b == b'\n' {
            *b = 0;
        }
    }
    Some(len)
}

fn parse_u32(text: &[u8]) -> Option<u32> {
    if text.is_empty() {
        return None;
    }
    let mut n: u32 = 0;
    for &b in text {
        if !b.is_ascii_digit() {
            return None;
        }
        n = n.checked_mul(10)?.checked_add((b - b'0') as u32)?;
    }
    Some(n)
}

/// What the configuration asks for. Every string is an address inside the message buffer.
struct Config {
    argv: [usize; MAX_ARGS + 1],
    argc: usize,
    env: [usize; MAX_ENV + 1],
    envc: usize,
    cwd: usize,
    uid: u32,
    gid: u32,
    mounts: [(usize, usize); MAX_MOUNTS],
    mountc: usize,
}

impl Config {
    fn new() -> Self {
        Config {
            argv: [0; MAX_ARGS + 1],
            argc: 0,
            env: [0; MAX_ENV + 1],
            envc: 0,
            cwd: 0,
            uid: 0,
            gid: 0,
            mounts: [(0, 0); MAX_MOUNTS],
            mountc: 0,
        }
    }

    fn push_arg(&mut self, addr: usize) -> Option<()> {
        if self.argc == MAX_ARGS {
            return None;
        }
        self.argv[self.argc] = addr;
        self.argc += 1;
        Some(())
    }

    fn push_env(&mut self, addr: usize) -> Option<()> {
        if self.envc == MAX_ENV {
            return None;
        }
        self.env[self.envc] = addr;
        self.envc += 1;
        Some(())
    }

    fn push_mount(&mut self, fstype: usize, target: usize) -> Option<()> {
        if self.mountc == MAX_MOUNTS {
            return None;
        }
        self.mounts[self.mountc] = (fstype, target);
        self.mountc += 1;
        Some(())
    }
}

/// Parses the NUL-separated records in `arena[..len]`, through the `end` record.
fn parse(arena: &mut [u8], len: usize) -> Option<Config> {
    let base = arena.as_ptr() as usize;
    let mut cfg = Config::new();
    let mut pos = 0;
    while pos < len {
        let record_len = arena[pos..len].iter().position(|&b| b == 0)?;
        let at = base + pos;
        let record = &arena[pos..pos + record_len];
        if record == b"end" {
            return Some(cfg);
        } else if record.starts_with(b"arg=") {
            cfg.push_arg(at + 4)?;
        } else if record.starts_with(b"env=") {
            cfg.push_env(at + 4)?;
        } else if record.starts_with(b"cwd=") {
            cfg.cwd = at + 4;
        } else if record.starts_with(b"uid=") {
            cfg.uid = parse_u32(&record[4..])?;
        } else if record.starts_with(b"gid=") {
            cfg.gid = parse_u32(&record[4..])?;
        } else if record.starts_with(b"mount=") {
            let space = record[6..].iter().position(|&b| b == b' ')?;
            let split = pos + 6 + space;
            arena[split] = 0;
            cfg.push_mount(at + 6, base + split + 1)?;
        } else {
            return None;
        }
        pos += record_len + 1;
    }
    None
}

/// The `ready` and `start` handshake and the host's requests while the entrypoint runs.
#[repr(C)]
struct Timespec {
    seconds: i64,
    nanoseconds: i64,
}

/// Blocks until the host sends `start`. Other lines are ignored. If the host hangs up first, the
/// VM powers off.
fn wait_for_start(fd: usize) {
    let mut line = [0u8; 16];
    let mut len = 0;
    let mut byte = [0u8; 1];
    loop {
        let n = unsafe { syscall(SYS_READ, fd, byte.as_mut_ptr() as usize, 1, 0, 0) };
        if n == EINTR {
            continue;
        }
        if n != 1 {
            power_off();
        }
        if byte[0] == b'\n' {
            if &line[..len] == b"start" {
                return;
            }
            len = 0;
        } else if len < line.len() {
            line[len] = byte[0];
            len += 1;
        }
    }
}

/// Host requests read while the entrypoint runs. The only request is `kill N`.
struct Inbox {
    line: [u8; 64],
    len: usize,
}

impl Inbox {
    fn new() -> Self {
        Inbox {
            line: [0; 64],
            len: 0,
        }
    }

    /// Reads what the host has sent so far, without blocking, and acts on each complete line.
    fn poll(&mut self, fd: usize, child: isize) {
        let mut byte = [0u8; 1];
        loop {
            let n = unsafe { syscall(SYS_READ, fd, byte.as_mut_ptr() as usize, 1, 0, 0) };
            if n != 1 {
                return;
            }
            if byte[0] == b'\n' {
                self.handle(child);
                self.len = 0;
            } else if self.len < self.line.len() {
                self.line[self.len] = byte[0];
                self.len += 1;
            }
        }
    }

    fn handle(&self, child: isize) {
        if let Some(number) = self.line[..self.len].strip_prefix(b"kill ")
            && let Some(signal) = parse_u32(number)
        {
            unsafe { syscall(SYS_KILL, child as usize, signal as usize, 0, 0, 0) };
        }
    }
}

/// Waits for `pid` and returns its exit status as the entrypoint reports it. While it runs, the
/// host's requests are read through `inbox`.
fn wait_for(fd: usize, pid: isize, inbox: &mut Inbox) -> u32 {
    let mut status: i32 = 0;
    let pause = Timespec {
        seconds: 0,
        nanoseconds: 10_000_000,
    };
    loop {
        let r = unsafe {
            syscall(
                SYS_WAIT4,
                pid as usize,
                &mut status as *mut i32 as usize,
                WNOHANG,
                0,
                0,
            )
        };
        if r == pid {
            break;
        }
        if r == 0 {
            inbox.poll(fd, pid);
            unsafe {
                syscall(
                    SYS_NANOSLEEP,
                    &pause as *const Timespec as usize,
                    0,
                    0,
                    0,
                    0,
                )
            };
        } else if r < 0 && r != EINTR {
            fail_errno(fd, b"error wait", r);
        }
    }
    let status = status as u32;
    if status & 0x7f == 0 {
        (status >> 8) & 0xff
    } else {
        128 + (status & 0x7f)
    }
}

/// Runs in the child: switches to the configured user and directory, and executes the entrypoint.
/// If the entrypoint cannot be run, it reports the error and exits with status 127.
fn run_entrypoint(fd: usize, cfg: &Config) -> ! {
    // The init has no supplementary groups to drop: PID 1 starts with none, and setuid and setgid
    // change only the primary identity. setgroups(2) returns EFAULT on the guest kernel even with
    // a valid list, so it is not called.
    let r = unsafe { syscall(SYS_SETGID, cfg.gid as usize, 0, 0, 0, 0) };
    if r < 0 {
        child_fail(fd, b"error setgid", r);
    }
    let r = unsafe { syscall(SYS_SETUID, cfg.uid as usize, 0, 0, 0, 0) };
    if r < 0 {
        child_fail(fd, b"error setuid", r);
    }
    let cwd = if cfg.cwd == 0 {
        c"/".as_ptr() as usize
    } else {
        cfg.cwd
    };
    let r = unsafe { syscall(SYS_CHDIR, cwd, 0, 0, 0, 0) };
    if r < 0 {
        child_fail(fd, b"error chdir", r);
    }
    let r = unsafe {
        syscall(
            SYS_EXECVE,
            cfg.argv[0],
            cfg.argv.as_ptr() as usize,
            cfg.env.as_ptr() as usize,
            0,
            0,
        )
    };
    child_fail(fd, b"error exec", r);
}

/// Reports a failure from the child and exits the child with status 127. The parent reports the
/// exit, so the VM stays up until the parent finishes.
fn child_fail(fd: usize, what: &[u8], errno: isize) -> ! {
    write_all(fd, what);
    write_all(fd, b" ");
    write_number(fd, (-errno) as u32);
    write_all(fd, b"\n");
    unsafe { syscall(SYS_EXIT_GROUP, 127, 0, 0, 0, 0) };
    loop {
        core::hint::spin_loop();
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn guest_main(_stack: usize) -> ! {
    let mut arena = [0u8; CONFIG_BYTES];
    let sock = connect_host();
    if sock < 0 {
        power_off();
    }
    let fd = sock as usize;

    let Some(len) = read_config(fd, &mut arena) else {
        fail(fd, b"error config");
    };
    let Some(cfg) = parse(&mut arena, len) else {
        fail(fd, b"error config");
    };
    if cfg.argc == 0 {
        fail(fd, b"error no command");
    }

    for &(fstype, target) in &cfg.mounts[..cfg.mountc] {
        // The target may already exist, so a failed mkdir is not an error. A target that is
        // already mounted (EBUSY) is not an error either: libkrun mounts some of these itself.
        unsafe { syscall(SYS_MKDIRAT, AT_FDCWD, target, 0o755, 0, 0) };
        let r = unsafe { syscall(SYS_MOUNT, fstype, target, fstype, 0, 0) };
        if r < 0 && r != EBUSY {
            fail_errno(fd, b"error mount", r);
        }
    }

    // Tell the host the process is set up, and wait for it to release the entrypoint.
    write_all(fd, b"ready\n");
    wait_for_start(fd);

    let pid = unsafe { syscall(SYS_CLONE, SIGCHLD, 0, 0, 0, 0) };
    if pid < 0 {
        fail_errno(fd, b"error fork", pid);
    }
    if pid == 0 {
        run_entrypoint(fd, &cfg);
    }

    // From here on the socket is read without blocking, so kill requests reach the entrypoint.
    unsafe { syscall(SYS_FCNTL, fd, F_SETFL, O_NONBLOCK, 0, 0) };
    let mut inbox = Inbox::new();
    let code = wait_for(fd, pid, &mut inbox);
    write_all(fd, b"exit ");
    write_number(fd, code);
    write_all(fd, b"\n");
    unsafe { syscall(SYS_CLOSE, fd, 0, 0, 0, 0) };
    power_off()
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    power_off()
}

// Without libc, the compiler's memory functions come from this crate. The loops use volatile
// accesses, so the compiler cannot turn them back into calls to these functions.

/// # Safety
///
/// `dst` and `src` must be valid for `n` bytes and must not overlap.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn memcpy(dst: *mut c_void, src: *const c_void, n: usize) -> *mut c_void {
    let (dst, src) = (dst as *mut u8, src as *const u8);
    let mut i = 0;
    while i < n {
        unsafe { core::ptr::write_volatile(dst.add(i), core::ptr::read_volatile(src.add(i))) };
        i += 1;
    }
    dst as *mut c_void
}

/// # Safety
///
/// `dst` and `src` must be valid for `n` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn memmove(dst: *mut c_void, src: *const c_void, n: usize) -> *mut c_void {
    let (dst, src) = (dst as *mut u8, src as *const u8);
    if (dst as usize) < (src as usize) {
        let mut i = 0;
        while i < n {
            unsafe { core::ptr::write_volatile(dst.add(i), core::ptr::read_volatile(src.add(i))) };
            i += 1;
        }
    } else {
        let mut i = n;
        while i > 0 {
            i -= 1;
            unsafe { core::ptr::write_volatile(dst.add(i), core::ptr::read_volatile(src.add(i))) };
        }
    }
    dst as *mut c_void
}

/// # Safety
///
/// `dst` must be valid for `n` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn memset(dst: *mut c_void, c: i32, n: usize) -> *mut c_void {
    let dst = dst as *mut u8;
    let mut i = 0;
    while i < n {
        unsafe { core::ptr::write_volatile(dst.add(i), c as u8) };
        i += 1;
    }
    dst as *mut c_void
}

/// # Safety
///
/// `a` and `b` must be valid for `n` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn memcmp(a: *const c_void, b: *const c_void, n: usize) -> i32 {
    let (a, b) = (a as *const u8, b as *const u8);
    let mut i = 0;
    while i < n {
        let (x, y) = unsafe {
            (
                core::ptr::read_volatile(a.add(i)),
                core::ptr::read_volatile(b.add(i)),
            )
        };
        if x != y {
            return x as i32 - y as i32;
        }
        i += 1;
    }
    0
}

/// The personality routine is only used when unwinding, and this crate aborts on panic, so it
/// is never called. The precompiled `core` still refers to it, so it must exist.
#[unsafe(no_mangle)]
pub extern "C" fn rust_eh_personality() {}
