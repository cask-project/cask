# Minimum Linux kernel: 5.11

cask supports Linux kernels 5.11 and newer (whitepaper sections 10 and 11).

**Why 5.11:** the kernel provides rootless overlayfs and cgroups v2, which rootless containers need (whitepaper section 11, "Kernel floor" and "Rootless overlayfs").

**Where it is enforced:**

- `cask_core::kernel::check_minimum_kernel` parses a release string, such as `5.11.0-27-generic`, and returns an error naming the detected and required versions when the kernel is too old.
- `cask_core::kernel::running_kernel_release` reads `/proc/sys/kernel/osrelease` on Linux.
- `cask-manager` and `cask-runtime` call the check at startup. Those calls are added with V1-6 and V3-3.

**Scope:** this floor applies to Linux hosts only. On macOS, the guest kernel used by the VM backend must meet the same floor (Version 1.5, V1.5-3).
