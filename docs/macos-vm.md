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

## Findings and open questions

- **libkrunfw must be found in the working directory.** `krun_start_enter` failed with
  `Couldn't find or load libkrunfw.5.dylib` with the library on `DYLD_LIBRARY_PATH` and
  `DYLD_FALLBACK_LIBRARY_PATH`. It worked once a copy sat in the working directory. Plain
  `dlopen` of the same file works, so the lookup in libkrun differs from dyld's. V1.5-2 (preflight)
  must place libkrunfw where libkrun finds it. Whether to bundle libkrunfw with the cask binary
  is an open question for V1.5-3.
- **The guest kernel is libkrunfw's (6.12.115).** V1.5-3 decides whether cask builds its own guest
  kernel and init image. The spike does not settle that.
- **The guest runs a rootfs directory, not a disk image.** `krun_set_root` takes a directory. The
  VM rootfs transport in V1.5-4 has to decide how a bundle's rootfs reaches the guest.
- **Console output works too.** Without the vsock mapping, the guest's `uname -a` output appears
  on the host's stdout.
