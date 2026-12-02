# libkrun spike (V1.5-1)

Boots a Linux guest on Apple silicon with libkrun, and receives `hello` from it over vsock.
Findings are in [docs/macos-vm.md](../../docs/macos-vm.md).

## Build and run

Install the libraries and a guest root filesystem:

```bash
brew install libkrun libkrunfw
```

Fetch an Alpine aarch64 minirootfs and extract it into `ROOTFS`. Copy `guest/hello-vsock`
into `ROOTFS/usr/local/bin/`. Build the guest with a clang that targets Linux, and link it
with the Rust toolchain's `rust-lld` (see `guest/hello-vsock.c`).

Build the host spike and sign it with the hypervisor entitlement:

```bash
clang -o spike spike.c -I/opt/homebrew/include -L/opt/homebrew/lib -lkrun -lpthread
codesign --force --sign - --entitlements hv.entitlements spike
```

Run it from a directory that holds a copy of `libkrunfw.5.dylib` (see the findings). The
socket path must be short: macOS limits Unix socket paths to about 104 bytes.

```bash
cp /opt/homebrew/lib/libkrunfw.5.dylib .
mkdir -p ~/.krun-spike
./spike ROOTFS ~/.krun-spike/krun.sock   # prints: hello
```

## Files

- `spike.c`: host side. Listens on a Unix socket, maps guest vsock port 1024 to it, boots the guest.
- `guest/hello-vsock.c`: guest side. Connects to host CID 2 on port 1024 and writes `hello`. It uses raw syscalls, so it links without libc.
- `hv.entitlements`: grants `com.apple.security.hypervisor`, which Hypervisor.framework requires.
