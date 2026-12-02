// V1.5-1 spike: boot a Linux guest with libkrun, and receive a message from it over vsock.
//
// The host listens on a Unix socket. libkrun maps guest vsock port PORT to that socket, so
// when the guest connects to the port, the bytes it writes arrive on the socket.
#include <libkrun.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>

#define PORT 1024

static int listen_fd = -1;

static void *receive(void *unused) {
    (void)unused;
    int conn = accept(listen_fd, NULL, NULL);
    if (conn < 0) {
        perror("accept");
        return NULL;
    }
    char buf[256];
    ssize_t n;
    while ((n = read(conn, buf, sizeof buf)) > 0) {
        fwrite(buf, 1, (size_t)n, stdout);
    }
    fflush(stdout);
    close(conn);
    return NULL;
}

int main(int argc, char **argv) {
    if (argc < 3) {
        fprintf(stderr, "usage: spike ROOTFS_DIR SOCKET_PATH\n");
        return 2;
    }
    const char *root = argv[1];
    const char *sock_path = argv[2];

    listen_fd = socket(AF_UNIX, SOCK_STREAM, 0);
    struct sockaddr_un addr = {0};
    addr.sun_family = AF_UNIX;
    strncpy(addr.sun_path, sock_path, sizeof addr.sun_path - 1);
    unlink(sock_path);
    if (bind(listen_fd, (struct sockaddr *)&addr, sizeof addr) < 0 || listen(listen_fd, 1) < 0) {
        perror("listen");
        return 1;
    }
    pthread_t thread;
    pthread_create(&thread, NULL, receive, NULL);

    int32_t ctx = krun_create_ctx();
    if (ctx < 0) { fprintf(stderr, "krun_create_ctx: %d\n", ctx); return 1; }
    uint32_t id = (uint32_t)ctx;
    int32_t r;
    if ((r = krun_set_vm_config(id, 1, 512)) < 0) { fprintf(stderr, "vm_config: %d\n", r); return 1; }
    if ((r = krun_set_root(id, root)) < 0) { fprintf(stderr, "set_root: %d\n", r); return 1; }
    if ((r = krun_add_vsock_port2(id, PORT, sock_path, false)) < 0) { fprintf(stderr, "add_vsock_port2: %d\n", r); return 1; }
    const char *exec_argv[] = {"hello-vsock", NULL};
    const char *envp[] = {"PATH=/usr/local/bin:/bin:/usr/bin", NULL};
    if ((r = krun_set_exec(id, "/usr/local/bin/hello-vsock", exec_argv, envp)) < 0) { fprintf(stderr, "set_exec: %d\n", r); return 1; }

    fprintf(stderr, "spike: starting guest\n");
    r = krun_start_enter(id);
    fprintf(stderr, "spike: guest exited, krun_start_enter=%d\n", r);
    pthread_join(thread, NULL);
    return r < 0 ? 1 : 0;
}
