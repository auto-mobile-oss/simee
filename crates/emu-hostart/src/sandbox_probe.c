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
#include <sys/ioctl.h>
#include <sys/xattr.h>
#include <sys/resource.h>
#include <sys/inotify.h>
#include <sys/fanotify.h>
#include <sys/shm.h>
#include <sys/sem.h>
#include <sys/msg.h>
#include <linux/sockios.h>
#include <linux/fs.h>
#include <poll.h>
#include <mqueue.h>

#ifndef F_SET_RW_HINT
#define F_SET_RW_HINT 1036
#endif
#ifndef F_SETLEASE
#define F_SETLEASE 1024
#endif
#ifndef F_NOTIFY
#define F_NOTIFY 1026
#endif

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
        /* A file this test's process has just copied may still be open for writing in a child another test of it forked. */
        for (int i = 0; i < 100; i++) {
            execv(x, args);
            if (errno != ETXTBSY) break;
            usleep(50000);
        }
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

    /* A datagram socket of its own sends to any other datagram socket it names, by file name or abstract name. */
    if (!strcmp(a, "dgram") || !strcmp(a, "dgramabstract")) {
        int p[2];
        if (socketpair(AF_UNIX, SOCK_DGRAM, 0, p) != 0) return result(0, "make a pair of datagram sockets");
        struct sockaddr_un sa = {.sun_family = AF_UNIX};
        socklen_t len;
        if (a[5] == 'a') {
            strncpy(sa.sun_path + 1, x, sizeof sa.sun_path - 2);
            len = offsetof(struct sockaddr_un, sun_path) + 1 + strlen(x);
        } else {
            strncpy(sa.sun_path, x, sizeof sa.sun_path - 1);
            len = sizeof sa;
        }
        return result(sendto(p[0], "x", 1, 0, (struct sockaddr *)&sa, len) == 1, "send a datagram to another socket");
    }
    /* Changes through a descriptor opened for reading. */
    if (!strcmp(a, "fchmod") || !strcmp(a, "fchown") || !strcmp(a, "fsetxattr") || !strcmp(a, "fremovexattr") || !strcmp(a, "futimens") ||
        !strcmp(a, "setflags") || !strcmp(a, "fssetxattr")) {
        int fd = open(x, O_RDONLY);
        struct stat st;
        if (fd < 0 || fstat(fd, &st) != 0) return result(0, "open a file for reading");
        if (!strcmp(a, "fchmod")) return result(fchmod(fd, st.st_mode & 07777) == 0, "change a file's mode by descriptor");
        if (!strcmp(a, "fchown")) return result(fchown(fd, st.st_uid, st.st_gid) == 0, "change a file's owner by descriptor");
        if (!strcmp(a, "fsetxattr")) return result(fsetxattr(fd, "user.simee", "1", 1, 0) == 0, "set an attribute by descriptor");
        if (!strcmp(a, "fremovexattr")) {
            int r = fremovexattr(fd, "user.simee");
            return result(r == 0 || errno == ENODATA, "remove an attribute by descriptor");
        }
        if (!strcmp(a, "futimens")) return result(futimens(fd, NULL) == 0, "set a file's times by descriptor");
        if (!strcmp(a, "setflags")) {
            int f;
            return result(ioctl(fd, FS_IOC_GETFLAGS, &f) == 0 && ioctl(fd, FS_IOC_SETFLAGS, &f) == 0, "set a file's flags by descriptor");
        }
        struct fsxattr fx;
        return result(ioctl(fd, FS_IOC_FSGETXATTR, &fx) == 0 && ioctl(fd, FS_IOC_FSSETXATTR, &fx) == 0, "set a file's extended attributes by descriptor");
    }
    /* System V and POSIX IPC. */
    if (!strcmp(a, "shm")) {
        int id = shmget(IPC_PRIVATE, 4096, IPC_CREAT | 0600);
        if (id >= 0) shmctl(id, IPC_RMID, NULL);
        return result(id >= 0, "make shared memory");
    }
    if (!strcmp(a, "sem")) {
        int id = semget(IPC_PRIVATE, 1, IPC_CREAT | 0600);
        if (id >= 0) semctl(id, 0, IPC_RMID);
        return result(id >= 0, "make a semaphore");
    }
    if (!strcmp(a, "msg")) {
        int id = msgget(IPC_PRIVATE, IPC_CREAT | 0600);
        if (id >= 0) msgctl(id, IPC_RMID, NULL);
        return result(id >= 0, "make a message queue");
    }
    /* A POSIX queue by name: the raw calls take the name with no slash. */
    if (!strcmp(a, "mq")) {
        long q = syscall(SYS_mq_open, "simee-probe", O_CREAT | O_RDWR, 0600, NULL);
        if (q >= 0) syscall(SYS_mq_unlink, "simee-probe");
        return result(q >= 0, "make a POSIX message queue");
    }
    if (!strcmp(a, "mqcreate")) return result(syscall(SYS_mq_open, x, O_CREAT | O_RDWR, 0600, NULL) >= 0, "make a POSIX message queue");
    if (!strcmp(a, "mqunlink")) return result(syscall(SYS_mq_unlink, x) == 0, "remove another process's POSIX message queue");
    /* A signal sent by the kernel to a process the descriptor names. No O_ASYNC: nothing is sent. */
    if (!strcmp(a, "setown") || !strcmp(a, "setownex") || !strcmp(a, "fiosetown") || !strcmp(a, "siocspgrp") || !strcmp(a, "setsig")) {
        int p[2], pid = atoi(x);
        if (socketpair(AF_UNIX, SOCK_STREAM, 0, p) != 0) return result(0, "make a pair of sockets");
        if (!strcmp(a, "setown")) return result(fcntl(p[0], F_SETOWN, pid) == 0, "name a process to signal (F_SETOWN)");
        if (!strcmp(a, "setownex")) {
            struct f_owner_ex o = {F_OWNER_PID, pid};
            return result(fcntl(p[0], F_SETOWN_EX, &o) == 0, "name a process to signal (F_SETOWN_EX)");
        }
        if (!strcmp(a, "fiosetown")) return result(ioctl(p[0], FIOSETOWN, &pid) == 0, "name a process to signal (FIOSETOWN)");
        if (!strcmp(a, "siocspgrp")) return result(ioctl(p[0], SIOCSPGRP, &pid) == 0, "name a process to signal (SIOCSPGRP)");
        return result(fcntl(p[0], F_SETSIG, SIGUSR1) == 0, "choose the signal (F_SETSIG)");
    }
    /* Another process's limits, priority and processors. */
    if (!strcmp(a, "prlimit")) {
        struct rlimit r;
        if (getrlimit(RLIMIT_CPU, &r) != 0) return result(0, "read a limit");
        return result(prlimit(atoi(x), RLIMIT_CPU, &r, NULL) == 0, "set another process's CPU limit");
    }
    if (!strcmp(a, "setpriority")) {
        errno = 0;
        int n = getpriority(PRIO_PROCESS, atoi(x));
        return result(errno == 0 && setpriority(PRIO_PROCESS, atoi(x), n) == 0, "set another process's priority");
    }
    if (!strcmp(a, "setaffinity")) {
        cpu_set_t c;
        return result(sched_getaffinity(atoi(x), sizeof c, &c) == 0 && sched_setaffinity(atoi(x), sizeof c, &c) == 0, "set another process's processors");
    }
    /* Watching folders: no Landlock right covers it. */
    if (!strcmp(a, "inotify")) {
        int fd = inotify_init1(0);
        return result(fd >= 0 && inotify_add_watch(fd, x, IN_CREATE | IN_DELETE) >= 0, "watch a folder");
    }
    if (!strcmp(a, "fanotify")) {
        int fd = fanotify_init(FAN_CLASS_NOTIF | FAN_REPORT_DFID_NAME, 0);
        return result(fd >= 0 && fanotify_mark(fd, FAN_MARK_ADD, FAN_CREATE | FAN_DELETE | FAN_ONDIR, AT_FDCWD, x) == 0, "watch a folder (fanotify)");
    }
    /* Calls newer than the C library's headers: by number, from the kernel's table. */
    if (!strcmp(a, "setxattrat")) {
        struct { unsigned long long value; unsigned int size, flags; } args = {(unsigned long long)(unsigned long)"1", 1, 0};
        return result(syscall(463, AT_FDCWD, x, 0, "user.simee", &args, sizeof args) == 0, "set an attribute by name (setxattrat)");
    }
    if (!strcmp(a, "removexattrat")) {
        long r = syscall(466, AT_FDCWD, x, 0, "user.simee");
        return result(r == 0 || errno == ENODATA, "remove an attribute by name (removexattrat)");
    }
    if (!strcmp(a, "file_setattr")) {
        struct { unsigned long long xflags; unsigned int extsize, nextents, projid, cowextsize; } fa = {0};
        return result(syscall(468, AT_FDCWD, x, &fa, sizeof fa, 0) == 0 && syscall(469, AT_FDCWD, x, &fa, sizeof fa, 0) == 0, "set a file's attributes by name (file_setattr)");
    }
    if (!strcmp(a, "open_tree_attr")) return result(syscall(467, AT_FDCWD, x, 0, NULL, 0) >= 0, "open a mount point (open_tree_attr)");
    if (!strcmp(a, "quotactl_fd")) {
        int fd = open(x, O_RDONLY);
        unsigned int fmt = 0;
        return result(fd >= 0 && syscall(443, fd, (0x800004 << 8) /* Q_GETFMT, USRQUOTA */, 0, &fmt) == 0, "ask for quotas (quotactl_fd)");
    }
    /* More changes through a descriptor opened for reading, and the calls that hold up or watch other processes. */
    if (!strcmp(a, "setversion") || !strcmp(a, "verity") || !strcmp(a, "setlease") || !strcmp(a, "dnotify") || !strcmp(a, "rwhint")) {
        int fd = open(x, O_RDONLY);
        if (fd < 0) return result(0, "open a file for reading");
        if (!strcmp(a, "setversion")) {
            long v = 0;
            return result(ioctl(fd, FS_IOC_GETVERSION, &v) == 0 && ioctl(fd, FS_IOC_SETVERSION, &v) == 0, "set a file's version by descriptor");
        }
        if (!strcmp(a, "verity")) {
            struct fsverity_enable_arg { unsigned int version, hash_algorithm, block_size, salt_size; unsigned long long salt_ptr; unsigned int sig_size, __reserved1; unsigned long long sig_ptr, __reserved2[11]; } arg = {1, 1, 4096};
            return result(ioctl(fd, _IOW('f', 133, struct fsverity_enable_arg), &arg) == 0, "make a file read-only for good (fs-verity)");
        }
        if (!strcmp(a, "setlease")) return result(fcntl(fd, F_SETLEASE, F_RDLCK) == 0, "take a lease on a file");
        if (!strcmp(a, "dnotify")) return result(fcntl(fd, F_NOTIFY, 1 /* DN_ACCESS */) == 0, "watch a folder (dnotify)");
        unsigned long long hint = 2;
        return result(fcntl(fd, F_SET_RW_HINT, &hint) == 0, "set a file's write hint");
    }
    if (!strcmp(a, "getrobustlist")) {
        void *head;
        size_t len;
        return result(syscall(SYS_get_robust_list, atoi(x), &head, &len) == 0, "read another process's robust list");
    }
    /* What a run does ask of a descriptor: a pipe's bytes, and its flags. */
    if (!strcmp(a, "pipeioctl")) {
        int p[2], n = 0, one = 1;
        if (pipe(p) != 0 || write(p[1], "abc", 3) != 3) return result(0, "make a pipe");
        return result(ioctl(p[0], FIONREAD, &n) == 0 && n == 3 && ioctl(p[0], FIONBIO, &one) == 0 && ioctl(p[0], FIOCLEX) == 0 &&
                          ioctl(p[0], FIONCLEX) == 0, "ask a pipe how much is in it");
    }
    /* A child that leaves the process group the run is stopped by. */
    if (!strcmp(a, "setsid") || !strcmp(a, "setpgid")) {
        pid_t c = fork();
        if (c == 0) _exit((a[3] == 's' ? setsid() : setpgid(0, 0)) < 0 ? 1 : 0);
        int st = 1;
        waitpid(c, &st, 0);
        return result(WIFEXITED(st) && WEXITSTATUS(st) == 0, "leave the process group");
    }
    if (!strcmp(a, "escape")) {
        /* x: a file for the child's PID. The child outlives this process unless it stays in the group. */
        pid_t c = fork();
        if (c == 0) {
            setsid();
            FILE *f = fopen(x, "w");
            if (f) {
                fprintf(f, "%d\n", (int)getpid());
                fclose(f);
            }
            sleep(60);
            _exit(0);
        }
        for (int i = 0; i < 100; i++) {
            if (access(x, F_OK) == 0) break;
            usleep(20000);
        }
        usleep(100000);
        return result(1, "left a child behind");
    }
    /* The dynamic loader runs a file it is given, and what it runs is confined as the loader is. */
    if (!strcmp(a, "ldexec")) {
        execv(x, argv + 1);
        return result(0, "start a program with the loader");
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
