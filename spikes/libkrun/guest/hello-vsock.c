// Guest side of the V1.5-1 spike: connects to the host over vsock and sends "hello".
// No libc: the binary is linked static with raw aarch64 Linux syscalls.
#define AF_VSOCK 40
#define SOCK_STREAM 1
#define VMADDR_CID_HOST 2
#define HOST_PORT 1024

struct sockaddr_vm {
    unsigned short svm_family;
    unsigned short svm_reserved1;
    unsigned int svm_port;
    unsigned int svm_cid;
    unsigned char svm_zero[4];
};

static long sys6(long n, long a, long b, long c) {
    register long x8 __asm__("x8") = n;
    register long x0 __asm__("x0") = a;
    register long x1 __asm__("x1") = b;
    register long x2 __asm__("x2") = c;
    __asm__ volatile("svc #0" : "+r"(x0) : "r"(x8), "r"(x1), "r"(x2) : "memory");
    return x0;
}

__attribute__((used)) void guest_main(void) {
    long fd = sys6(198, AF_VSOCK, SOCK_STREAM, 0); // socket
    struct sockaddr_vm addr = {AF_VSOCK, 0, HOST_PORT, VMADDR_CID_HOST, {0, 0, 0, 0}};
    long r = sys6(203, fd, (long)&addr, sizeof addr); // connect
    if (r == 0) {
        static const char msg[] = "hello\n";
        sys6(64, fd, (long)msg, sizeof msg - 1); // write
    }
    sys6(57, fd, 0, 0); // close
    sys6(94, r == 0 ? 0 : 1, 0, 0); // exit_group
}

__asm__(".global _start\n_start:\n bl guest_main\n mov x8, #94\n mov x0, #0\n svc #0\n");
