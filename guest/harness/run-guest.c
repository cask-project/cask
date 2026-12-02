// Host harness for the guest init (V1.5-3). Boots a guest with libkrun, sends the process
// configuration to the init over vsock, and prints what the init reports. It times the boot from
// the start of the VM to the `exit` report. V1.5-6 replaces this with the Rust binding.
//
// Usage: run-guest ROOTFS_DIR SOCKET_PATH COMMAND [ARG...]
#include <libkrun.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

#define PORT 1024
#define INIT_PATH "/usr/local/bin/cask-guest-init"

static int g_argc;
static char **g_argv;
static int listen_fd = -1;
static struct timespec g_started;
static int g_exit_code = -1;
static double g_boot_seconds = -1.0;

static double seconds_since_start(void) {
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return (double)(now.tv_sec - g_started.tv_sec) + (double)(now.tv_nsec - g_started.tv_nsec) / 1e9;
}

// Sends the process configuration: one `arg=` per command word, the environment, the working
// directory, the user, and the filesystems to mount. The message ends with `end`.
static void send_config(int conn) {
    for (int i = 3; i < g_argc; i++) {
        dprintf(conn, "arg=%s\n", g_argv[i]);
    }
    dprintf(conn, "env=PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin\n");
    dprintf(conn, "env=HOME=/\n");
    dprintf(conn, "cwd=/\n");
    dprintf(conn, "uid=0\n");
    dprintf(conn, "gid=0\n");
    dprintf(conn, "mount=proc /proc\n");
    dprintf(conn, "mount=sysfs /sys\n");
    dprintf(conn, "end\n");
}

// libkrun ends the process when the VM stops, so the harness finishes as soon as the init has
// reported the exit status, which comes before the VM powers off.
static void handle_line(const char *line) {
    fprintf(stderr, "guest: %s\n", line);
    if (strncmp(line, "exit ", 5) == 0) {
        g_exit_code = atoi(line + 5);
        g_boot_seconds = seconds_since_start();
        fprintf(stderr, "boot: %.3f s to exit report, guest exit %d\n", g_boot_seconds, g_exit_code);
        fflush(stderr);
        _exit(g_exit_code == 0 ? 0 : 1);
    }
}

static void *serve(void *unused) {
    (void)unused;
    int conn = accept(listen_fd, NULL, NULL);
    if (conn < 0) {
        perror("accept");
        return NULL;
    }
    send_config(conn);
    char buf[256];
    char line[256];
    size_t len = 0;
    ssize_t n;
    while ((n = read(conn, buf, sizeof buf)) > 0) {
        for (ssize_t i = 0; i < n; i++) {
            if (buf[i] == '\n') {
                line[len] = '\0';
                handle_line(line);
                len = 0;
            } else if (len + 1 < sizeof line) {
                line[len++] = buf[i];
            }
        }
    }
    close(conn);
    return NULL;
}

int main(int argc, char **argv) {
    if (argc < 4) {
        fprintf(stderr, "usage: run-guest ROOTFS_DIR SOCKET_PATH COMMAND [ARG...]\n");
        return 2;
    }
    g_argc = argc;
    g_argv = argv;
    const char *root = argv[1];
    const char *sock_path = argv[2];

    listen_fd = socket(AF_UNIX, SOCK_STREAM, 0);
    struct sockaddr_un addr;
    memset(&addr, 0, sizeof addr);
    addr.sun_family = AF_UNIX;
    strncpy(addr.sun_path, sock_path, sizeof addr.sun_path - 1);
    unlink(sock_path);
    if (bind(listen_fd, (struct sockaddr *)&addr, sizeof addr) < 0 || listen(listen_fd, 1) < 0) {
        perror("listen");
        return 1;
    }
    pthread_t thread;
    pthread_create(&thread, NULL, serve, NULL);

    int32_t ctx = krun_create_ctx();
    if (ctx < 0) { fprintf(stderr, "krun_create_ctx: %d\n", ctx); return 1; }
    uint32_t id = (uint32_t)ctx;
    int32_t r;
    if ((r = krun_set_vm_config(id, 1, 512)) < 0) { fprintf(stderr, "vm_config: %d\n", r); return 1; }
    if ((r = krun_set_root(id, root)) < 0) { fprintf(stderr, "set_root: %d\n", r); return 1; }
    if ((r = krun_add_vsock_port2(id, PORT, sock_path, false)) < 0) { fprintf(stderr, "add_vsock_port2: %d\n", r); return 1; }
    const char *init_argv[] = {"cask-guest-init", NULL};
    const char *envp[] = {"PATH=/usr/local/bin:/bin:/usr/bin", NULL};
    if ((r = krun_set_exec(id, INIT_PATH, init_argv, envp)) < 0) { fprintf(stderr, "set_exec: %d\n", r); return 1; }

    clock_gettime(CLOCK_MONOTONIC, &g_started);
    r = krun_start_enter(id);
    // Reached only if the VM stopped without the init reporting an exit status.
    fprintf(stderr, "guest: no exit report (krun_start_enter=%d)\n", r);
    return 1;
}
