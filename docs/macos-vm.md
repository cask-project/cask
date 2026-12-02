# macOS VM backend: findings

Status: V1.5-1 spike (#78). The spike is in [spikes/libkrun](../spikes/libkrun/README.md).

## Result

A Linux guest boots on Apple silicon with libkrun, and the guest sends `hello` to the host over
vsock. The host receives it, and the guest exits with status 0.

## Boot time

Measured from spawning the host spike to its receiving `hello`, five runs on this Mac (arm64,
macOS 27.2.1), with the Alpine 3.24.4 aarch64 minirootfs and the libkrunfw 5.6.4 kernel
(Linux 6.12.115):

| Run | Time |
|---|---|
| 1 | 0.18 s |
| 2 | 0.18 s |
| 3 | 0.17 s |
| 4 | 0.18 s |
| 5 | 0.18 s |

Median 0.18 s. The figure includes the host process start and the guest's own boot, and it is
wall-clock time from a shell-level spawn.

## Binding approach

The spike calls libkrun's C API from C, through `libkrun.h` in Homebrew's `include` directory:

- `krun_create_ctx`, `krun_set_vm_config`, `krun_set_root`, `krun_set_exec`, `krun_start_enter`
  boot the guest.
- `krun_add_vsock_port2(ctx, 1024, path, false)` maps guest vsock port 1024 to a host Unix
  socket. The host listens on that socket, and libkrun connects guest vsock connections to it.

`krun_add_vsock(ctx, 0)` returned -17, and the spike does not call it. The port mapping creates
the vsock device, so the explicit call is not needed. The Rust binding is V1.5-6, which will use
the same calls.

## Minimum macOS

cask's macOS backend supports macOS **14.0** and later. The value is `MINIMUM_MACOS` in
`crates/cask-runtime/src/preflight.rs`, and the two must change together.

The minimum is not measured. libkrun's own build instructions require macOS 14 or newer, and
that is the figure used here. The spike ran on macOS 27.2.1 only. Lower the minimum only after
a test on the older release.

## Host preflight

Before any VM work, `cask_runtime::preflight::check_host` checks the host. The checks run in
this order, and the first failure is returned as a `PreflightError` that says what to fix:

1. **The OS is macOS.** Linux hosts skip the remaining checks. Any other OS fails.
2. **The hardware supports virtualization.** `sysctl -n kern.hv_support` must print `1`.
3. **The macOS version is at least `MINIMUM_MACOS`.** The version comes from
   `sw_vers -productVersion`.
4. **The binary has the Hypervisor entitlement.** `codesign -d --entitlements :-` on the running
   executable must list `com.apple.security.hypervisor` set to `<true/>`.

## Entitlement

The host binary needs `com.apple.security.hypervisor`, which Hypervisor.framework requires. The
spike grants it with an ad-hoc signature:

```bash
codesign --force --sign - --entitlements hv.entitlements spike
```

Without it, the VM does not start.

## Guest kernel and init (V1.5-3)

**Kernel: libkrunfw, bundled with the binary.** The guest kernel is the one libkrunfw provides
(Linux 6.12.115, see `guest/kernel.lock`). cask bundles libkrunfw next to the binary, so no kernel
is built on macOS. `scripts/check-guest-kernel.sh` fails CI if the recorded kernel is older than
5.11, the floor for Version 1. Building a cask-specific kernel is left for later. It would only be
needed for a kernel option libkrunfw does not provide.

**Init: written in Rust, in `guest/init`.** The init runs as PID 1 in the guest. It connects to the
host over vsock, reads the bundle's process configuration, mounts the requested filesystems, runs
the entrypoint with its user, working directory and environment, and reports `exit N` over the
same connection. The issue asks us to choose between libkrun's own init and one we write. We chose
our own, because the exit status has to come back over vsock with the bundle's configuration. The
spike did not evaluate libkrun's init in depth, so this choice rests on that requirement.

The init is `no_std` and makes raw aarch64 Linux system calls, so it links without libc. The
memory functions the compiler needs are defined in the crate. `scripts/build-guest-init.sh` builds
it twice from the pinned toolchain and fails if the two builds differ, so the same inputs give the
same image hash.

Protocol, host to guest: newline-terminated records ending with `end`. Each record is `arg=`,
`env=`, `cwd=`, `uid=`, `gid=` or `mount=TYPE TARGET`. Protocol, guest to host: `exit N`, where
N is 128 plus the signal number if the entrypoint was killed by a signal, or `error WHAT [ERRNO]`
if the init could not run it.

Findings from running it:

- libkrun maps `/proc` and `/sys` before the init runs, so mounting them again returns EBUSY. The
  init treats EBUSY as already mounted.
- `setgroups(2)` returned EFAULT on the guest kernel, even with a valid one-entry list. The init
  does not call it. PID 1 has no supplementary groups, and `setuid` and `setgid` change only the
  primary identity, so there is nothing to drop. This is worth a closer look before
  supplementary groups are configurable.
- libkrun ends the host process when the VM stops, so the host harness exits as soon as it
  receives `exit N`.

## Boot time

The target is one second. `scripts/run-guest.sh` runs the entrypoint in the guest and prints the
time from the start of `krun_start_enter` to the `exit` report. Five runs on macOS 27.2.1, Apple
silicon, with the Alpine 3.24.4 aarch64 minirootfs and `/bin/echo` as the entrypoint:

| Run | Time to exit report |
|---|---|
| 1 | 0.156 s |
| 2 | 0.162 s |
| 3 | 0.141 s |
| 4 | 0.165 s |
| 5 | 0.162 s |

Median 0.162 s, well inside the one-second target. This measures the VM start, the init, and the
entrypoint. It does not include building the init or the host harness.

## Rootfs transport (V1.5-4)

**Decision: the container root is a copy-on-write clone of the bundle's rootfs, shared with the
guest as a directory (virtio-fs, through `krun_set_root`).** For each run, the harness clones the
bundle's `rootfs/` with APFS `clonefile(2)` into a scratch directory, and gives libkrun that clone.
The bundle is never the directory the guest writes to.

Why not an ext4 block image: a bundle's rootfs is a directory, and building an image from it adds a
step and a disk format to maintain. Nothing in Version 1.5 needs a block device. Images in Version 2
are a separate question, and whitepaper §11 leaves that choice to V2-15.

Checks, run by `scripts/run-guest.sh`:

- The rootfs is the container root: the guest prints `/etc/alpine-release` from the bundle's
  Alpine 3.24.4 rootfs.
- A write in the container does not reach the bundle. The script checks the bundle after the run,
  and the bundle's `config.json` is unchanged.
- The run uses the V1-8 example bundle's layout and `config.json`. The harness takes the command
  from its own arguments and does not read `config.json` yet. Reading the process configuration is
  V1.5-6 work.

Limits: `clonefile` needs an APFS volume. On another filesystem the run fails rather than falling
back to a full copy. A copy fallback is not implemented.

## VM monitor and backend (V1.5-5, V1.5-6)

Each container has its own VM, and a process owns it. The monitor, `cask-vmm`, creates the VM with
libkrun and holds it for the VM's life. It is detached from the runtime (its own process group), so
a crashed `cask-runtime` does not stop the VM. A later `cask-runtime state` reads the monitor's
control socket and gets the live state.

- **Container directory.** `<root>/<id>/` holds the rootfs (a clone of the bundle's), `guest.cfg`
  (the process configuration, built from `process` in `config.json`), `control.sock`, `vsock.sock`,
  `monitor.log` and `state.json`.
- **Guest protocol.** The monitor sends `guest.cfg` on connect. The init answers `ready`, waits for
  `start`, and reports `exit N` or `signal N`. Output arrives as `out LEN` or `err LEN` frames.
  Signals arrive as `kill N`.
- **Control protocol.** One request per connection: `state`, `start`, `kill N`, `delete`. Replies
  are `ok`, `error TEXT`, or `state JSON`.
- **Backends.** `cask-runtime` picks `vm` on macOS and `linux` on Linux. `--backend` overrides it.
  The verbs are the same on both.
- **Socket paths.** macOS limits a Unix socket path to 103 bytes. `create` refuses a state root that
  would make a socket path longer, and it names the length. Use a short `--root`, for example
  `$HOME/.cask/runtime`.
- **Failed create.** A create that fails removes the container directory, and it kills the monitor
  if the monitor is still starting.

Checks run on macOS 27.2.1 (Apple silicon) with the Alpine 3.24.4 rootfs and `/bin/sleep 60`:
create, then `state` gives `created`; `start`, then `state` gives `running` from a new process;
`kill TERM` gives `stopped`; `delete` removes the directory. An entrypoint that runs `exit 3` records
`exit_code: 3`. Build `cask-vmm` with `--features libkrun`, then sign it with
`spikes/libkrun/hv.entitlements`, and put `libkrunfw.5.dylib` next to it.

## Stdio, logs and exit status (V1.5-7)

The entrypoint's stdout and stderr go to two pipes in the guest. The init reads them and sends
each chunk to the host as an `out LEN` or `err LEN` frame, over the same vsock connection. The
monitor appends the bytes to `stdout.log` or `stderr.log` in the container directory. These are
the files the shim writes on Linux, in the same raw format, so `cask run` and `cask wait` read
them the same way on both platforms.

- A foreground `cask run` prints the logs when the container stops. Output is not streamed while
  the container runs; streaming is not in this change.
- The guest's kernel and init messages still go to `monitor.log`. They are not container output.
- An entrypoint that exits reports `exit N`, and the record gets `exit_code`.
- An entrypoint killed by a signal reports `signal N`, and the record gets `exit_signal`, with
  `exit_code` empty. `cask wait` returns 128+N, as on Linux.

Checks, on macOS 27.2.1 with the Alpine 3.24.4 rootfs:

- `echo to-out; echo to-err >&2; exit 5` runs in the foreground. `to-out` goes to stdout,
  `to-err` goes to stderr, and the exit code is 5.
- The same run detached leaves `stdout.log` and `stderr.log` with those bytes, and the record has
  `exit_code: 5`.
- `echo before-kill; kill -9 $$` records `exit_signal: 9`, and `cask wait` returns 137.
- A TERM from `cask-runtime kill` reaches the entrypoint, which records `exit_signal: 15`.

## Resource limits (V1.5-8)

The VM's size comes from the bundle's `linux.resources` in `config.json`, when the container is
created. The size is fixed at boot, so a change after that does not reach a running container.

- **CPU.** A `cpu.quota` and `cpu.period` give the vCPU count, rounded up (150000/100000 gives 2).
  With no quota, a `cpu.cpus` list such as `0-3,5` gives its count (5). With neither, there is one
  vCPU. A negative quota means no quota.
- **Memory.** `memory.limit` in bytes gives the RAM, rounded up to whole MiB. With no limit, the
  RAM is 512 MiB.
- **Bounds.** 1 to 16 vCPUs, and 64 MiB to 16 GiB of RAM. A value outside them, or one that is
  not a number or a list, fails `create` and names the field.
- **Recording.** `create` writes the size to `vm.json` in the container directory. The monitor
  reads it at boot. A container created before this change has no `vm.json`, and it gets the
  default size.
- **OOM.** The guest kernel's OOM killer ends the entrypoint when it uses more memory than the
  VM has. The init reports `signal 9`, so the record has `exit_signal: 9` and `cask wait` returns
  137. A process that asks for more memory than the VM has at once gets an allocation error
  instead, as on Linux.

Checks, on macOS 27.2.1 with the Alpine 3.24.4 rootfs:

- A bundle with a 2-CPU quota and a 256 MiB limit runs `nproc` and reads `MemTotal`: the guest
  reports 2 CPUs and about 229 MiB total, after the kernel's share.
- The same bundle with no limits reports 1 CPU and about 480 MiB.
- `dd` with a 226 MiB buffer runs out of memory in the guest. The record has `exit_signal: 9`,
  and `cask wait` returns 137.

## Findings and open questions

- **libkrunfw must be found in the working directory (decided: bundle it).** `krun_start_enter`
  failed with `Couldn't find or load libkrunfw.5.dylib` with the library on `DYLD_LIBRARY_PATH`
  and `DYLD_FALLBACK_LIBRARY_PATH`. It worked once a copy sat in the working directory. Plain
  `dlopen` of the same file works, so the lookup in libkrun differs from dyld's. V1.5-3 bundles
  libkrunfw with the cask binary, which satisfies this. Where the bundle places it is decided in
  the macOS packaging ticket (V1.5-10).
- **The guest kernel is libkrunfw's (6.12.115), and cask does not build its own (V1.5-3).** See
  the section above.
- **The bundle rootfs reaches the guest as a clone of its directory (decided in V1.5-4).** See
  the section above. Images (V2) may need a different transport; V2-15 decides that.
- **Console output works too.** Without the vsock mapping, the guest's `uname -a` output appears
  on the host's stdout.
