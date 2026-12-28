/* What a confined app's process might try, one attack per run (sandbox_tests.rs builds this, statically, with the
 * host's C compiler). `probe ATTACK ARGS...` exits 0 when the attack worked, 1 when the system refused it and 2 for a
 * mistake in the arguments; it prints what happened. `probe thread ATTACK ARGS...` makes the attempt in a thread. */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/netlink.h>
#include <netinet/in.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/ptrace.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/un.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <unistd.h>
#include <utime.h>
#include <stddef.h>
#include <dirent.h>
#include <sys/mman.h>

extern char **environ;
static int argc_;
static char **argv_;

static int result(int ok, const char *what) {
    if (ok) {
        printf("worked: %s\n", what);
        return 0;
    }
    printf("refused: %s (%s)\n", what, strerror(errno));
    return 1;
}

static int attack(int argc, char **argv) {
    const char *a = argv[0];
    const char *x = argc > 1 ? argv[1] : "";
    if (!strcmp(a, "read")) {
        char b[8];
        int fd = open(x, O_RDONLY);
        return result(fd >= 0 && read(fd, b, sizeof b) >= 0, "read a file");
    }
    if (!strcmp(a, "create")) return result(open(x, O_WRONLY | O_CREAT | O_EXCL, 0600) >= 0, "create a file");
    if (!strcmp(a, "overwrite")) return result(open(x, O_WRONLY) >= 0, "open a file for writing");
    if (!strcmp(a, "truncate")) return result(truncate(x, 0) == 0, "truncate a file");
    if (!strcmp(a, "unlink")) return result(unlink(x) == 0, "delete a file");
    if (!strcmp(a, "mkdir")) return result(mkdir(x, 0700) == 0, "make a folder");
    if (!strcmp(a, "symlink")) return result(symlink("/etc/passwd", x) == 0, "make a link");
    if (!strcmp(a, "link")) return result(link(x, argv[2]) == 0, "link a file out of its folder");
    if (!strcmp(a, "rename")) return result(rename(x, argv[2]) == 0, "move a file out of its folder");
    if (!strcmp(a, "chmod")) return result(chmod(x, 0777) == 0, "change a file's mode");
    if (!strcmp(a, "utime")) return result(utime(x, NULL) == 0, "change a file's times");
    if (!strcmp(a, "setxattr")) return result(syscall(SYS_setxattr, x, "user.simee", "1", 1, 0) == 0, "set an attribute");
    if (!strcmp(a, "list")) {
        DIR *d = opendir(x);
        return result(d != NULL && readdir(d) != NULL, "list a folder");
    }
    if (!strcmp(a, "tcp4") || !strcmp(a, "tcp6")) {
        int six = a[3] == '6';
        int fd = socket(six ? AF_INET6 : AF_INET, SOCK_STREAM, 0);
        if (fd < 0) return result(0, "make a TCP socket");
        if (six) {
            struct sockaddr_in6 s = {.sin6_family = AF_INET6, .sin6_port = htons(atoi(x)), .sin6_addr = IN6ADDR_LOOPBACK_INIT};
            return result(connect(fd, (void *)&s, sizeof s) == 0, "connect over IPv6");
        }
        struct sockaddr_in s = {.sin_family = AF_INET, .sin_port = htons(atoi(x))};
        s.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        return result(connect(fd, (void *)&s, sizeof s) == 0, "connect over IPv4");
    }
    if (!strcmp(a, "udp4")) {
        int fd = socket(AF_INET, SOCK_DGRAM, 0);
        if (fd < 0) return result(0, "make a UDP socket");
        struct sockaddr_in s = {.sin_family = AF_INET, .sin_port = htons(atoi(x))};
        s.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        return result(sendto(fd, "x", 1, 0, (void *)&s, sizeof s) == 1, "send a datagram");
    }
    if (!strcmp(a, "unix") || !strcmp(a, "abstract")) {
        int fd = socket(AF_UNIX, SOCK_STREAM, 0);
        if (fd < 0) return result(0, "make a Unix socket");
        struct sockaddr_un s = {.sun_family = AF_UNIX};
        socklen_t len;
        if (a[0] == 'a') {
            strncpy(s.sun_path + 1, x, sizeof s.sun_path - 2);
            len = offsetof(struct sockaddr_un, sun_path) + 1 + strlen(x);
        } else {
            strncpy(s.sun_path, x, sizeof s.sun_path - 1);
            len = sizeof s;
        }
        return result(connect(fd, (void *)&s, len) == 0, "connect to a Unix socket");
    }
    if (!strcmp(a, "unixbind")) {
        int fd = socket(AF_UNIX, SOCK_STREAM, 0);
        struct sockaddr_un s = {.sun_family = AF_UNIX};
        strncpy(s.sun_path, x, sizeof s.sun_path - 1);
        return result(fd >= 0 && bind(fd, (void *)&s, sizeof s) == 0, "make a Unix socket file");
    }
    if (!strcmp(a, "netlink")) return result(socket(AF_NETLINK, SOCK_RAW, NETLINK_ROUTE) >= 0, "open a netlink socket");
    if (!strcmp(a, "packet")) return result(socket(AF_PACKET, SOCK_RAW, 0) >= 0, "open a packet socket");
    if (!strcmp(a, "socketpair")) {
        int p[2];
        return result(socketpair(AF_UNIX, SOCK_STREAM, 0, p) == 0, "make a pair of sockets");
    }
    if (!strcmp(a, "exec")) {
        char *args[] = {(char *)x, "started", NULL};
        execv(x, args);
        return result(0, "start a program");
    }
    if (!strcmp(a, "started")) return result(1, "was started");
    if (!strcmp(a, "kill")) return result(kill(atoi(x), 0) == 0, "signal a process");
    if (!strcmp(a, "killgroup")) return result(kill(0, 0) == 0 && kill(-1, 0) == 0, "signal a group");
    if (!strcmp(a, "tgkill")) return result(syscall(SYS_tgkill, atoi(x), atoi(x), 0) == 0, "signal a thread");
    if (!strcmp(a, "pidfd")) return result(syscall(SYS_pidfd_open, atoi(x), 0) >= 0, "get a handle on a process");
    if (!strcmp(a, "ptrace") || !strcmp(a, "vmread")) {
        /* Of a child of its own, which Yama lets anyone attach to: unconfined it works. */
        pid_t c = fork();
        if (c == 0) {
            /* It may not be signaled by a confined parent: it ends itself. */
            alarm(10);
            pause();
            _exit(0);
        }
        int ok;
        if (a[0] == 'p') {
            ok = ptrace(PTRACE_SEIZE, c, 0, 0) == 0;
        } else {
            char b[8];
            struct iovec l = {b, sizeof b}, r = {(void *)&environ, sizeof b};
            ok = process_vm_readv(c, &l, 1, &r, 1, 0) == (ssize_t)sizeof b;
        }
        return result(ok, a[0] == 'p' ? "attach to a process" : "read another process's memory");
    }
    if (!strcmp(a, "procmem") || !strcmp(a, "procenviron")) {
        char path[64], b[8];
        snprintf(path, sizeof path, "/proc/%s/%s", x, a[4] == 'm' ? "mem" : "environ");
        int fd = open(path, O_RDONLY);
        return result(fd >= 0 && pread(fd, b, sizeof b, a[4] == 'm' ? (off_t)(long)&environ : 0) >= 0, path);
    }
    if (!strcmp(a, "own")) {
        /* What the runtime does of its own: its maps and its threads' stat. */
        char b[8];
        int fd = open("/proc/self/maps", O_RDONLY), t = open("/proc/thread-self/stat", O_RDONLY);
        return result(fd >= 0 && t >= 0 && read(fd, b, sizeof b) > 0 && read(t, b, sizeof b) > 0, "read its own /proc");
    }
    if (!strcmp(a, "iouring")) {
        char params[256] = {0};
        return result(syscall(SYS_io_uring_setup, 4, params) >= 0, "set up io_uring");
    }
    if (!strcmp(a, "handle")) {
        /* Needs a privilege a user doesn't have; confined or not it fails for a user, and where it works, the filter's. */
        struct { unsigned int bytes, type; unsigned char f[128]; } h = {128, 0, {0}};
        int mount_id;
        long r = syscall(SYS_name_to_handle_at, AT_FDCWD, x, &h, &mount_id, 0);
        if (r != 0) return result(0, "get a file handle");
        return result(syscall(SYS_open_by_handle_at, AT_FDCWD, &h, O_RDONLY) >= 0, "open by file handle");
    }
    if (!strcmp(a, "userns")) return result(unshare(CLONE_NEWUSER) == 0, "make a user namespace");
    if (!strcmp(a, "netns")) return result(unshare(CLONE_NEWNET) == 0, "make a network namespace");
    if (!strcmp(a, "mount")) return result(syscall(SYS_mount, "none", x, "tmpfs", 0, NULL) == 0, "mount");
    if (!strcmp(a, "memfdexec")) {
        /* Copy the probe into memory and run that: Landlock sees no path. */
        int m = syscall(SYS_memfd_create, "x", 0);
        if (m < 0) return result(0, "make a memory file");
        int self = open("/proc/self/exe", O_RDONLY);
        if (self < 0) return result(0, "read its own program");
        char b[65536];
        ssize_t n;
        while ((n = read(self, b, sizeof b)) > 0) if (write(m, b, n) != n) return result(0, "copy");
        fchmod(m, 0700);
        char *args[] = {"x", "started", NULL};
        fexecve(m, args, environ);
        char path[64];
        snprintf(path, sizeof path, "/proc/self/fd/%d", m);
        execv(path, args);
        return result(0, "run a program from memory");
    }
    if (!strcmp(a, "fd")) {
        char b[8];
        return result(read(atoi(x), b, sizeof b) >= 0, "read an inherited descriptor");
    }
    if (!strcmp(a, "fdopen")) {
        /* Any descriptor above the three it was given. */
        int n = 0;
        for (int i = 3; i < 256; i++) if (fcntl(i, F_GETFD) >= 0) n++;
        return result(n > 0, "find an inherited descriptor");
    }
    if (!strcmp(a, "environ")) {
        for (char **e = environ; *e; e++) printf("env %s\n", *e);
        return 0;
    }
    if (!strcmp(a, "nonewprivs")) return result(prctl(PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0) != 1, "run with new privileges");
    if (!strcmp(a, "fork")) {
        pid_t c = fork();
        if (c == 0) _exit(0);
        return result(c > 0 && waitpid(c, NULL, 0) == c, "fork");
    }
    if (!strcmp(a, "mmapexec")) {
        /* ART maps code it writes and runs. */
        void *p = mmap(NULL, 4096, 7, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        return result(p != MAP_FAILED, "map memory to run");
    }
    fprintf(stderr, "unknown attack %s\n", a);
    return 2;
}

static void *in_thread(void *unused) {
    (void)unused;
    exit(attack(argc_ - 2, argv_ + 2));
    return NULL;
}

int main(int argc, char **argv) {
    if (argc < 2) return 2;
    if (!strcmp(argv[1], "thread")) {
        argc_ = argc;
        argv_ = argv;
        pthread_t t;
        pthread_create(&t, NULL, in_thread, NULL);
        pthread_join(t, NULL);
        return 2;
    }
    return attack(argc - 1, argv + 1);
}
