// netshape.c as `host_app`'s shaper (simee#6177): one library in ART's own process on this host, so java.net, java.nio
// and the app's native libraries see one profile. A Mac inserts it with DYLD_INSERT_LIBRARIES, Linux with LD_PRELOAD; the
// profile is the file SIMEE_NETSHAPE names. Built by emu-hostart (app.rs), never for a simulator.
//
// What differs from the simulator's: a server on this host's loopback stands for a remote one, so loopback peers are
// shaped, except the ports this process listens on itself; a stream cut by going offline ends rather than fails; and the
// program asks for a lookup, or a reload, by the functions at the end.
#define NETSHAPE_HOST_APP 1
#include <arpa/inet.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <netdb.h>
#include <netinet/in.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <sys/uio.h>
#include <time.h>
#include <unistd.h>

#define EXPORT __attribute__((visibility("default")))
#define LISTEN_FDS 8192

// How many of this process's sockets listen on each TCP port, and the port each descriptor listens on.
static _Atomic unsigned char g_listening[65536];
static _Atomic unsigned short g_listens[LISTEN_FDS];

static void netshape_closed(int fd) {
    if (fd < 0 || fd >= LISTEN_FDS) return;
    unsigned short port = atomic_exchange(&g_listens[fd], 0);
    if (port) atomic_fetch_sub(&g_listening[port], 1);
}

/// Whether the loopback peer `sa` is another process's.
static int netshape_other(const struct sockaddr *sa) {
    in_port_t port = sa->sa_family == AF_INET ? ((const struct sockaddr_in *)sa)->sin_port : ((const struct sockaddr_in6 *)sa)->sin6_port;
    return !atomic_load(&g_listening[ntohs(port)]);
}

/// An IPv4 address written as IPv6 has it (Java's sockets are IPv6 ones), as IPv4, which names and rules are written in.
static const struct sockaddr *netshape_plain(const struct sockaddr *sa) {
    static __thread struct sockaddr_in plain;
    const struct sockaddr_in6 *in6 = (const struct sockaddr_in6 *)sa;
    if (sa->sa_family != AF_INET6 || !IN6_IS_ADDR_V4MAPPED(&in6->sin6_addr)) return sa;
    memset(&plain, 0, sizeof plain);
    plain.sin_family = AF_INET;
#ifdef __APPLE__
    plain.sin_len = sizeof plain;
#endif
    plain.sin_port = in6->sin6_port;
    memcpy(&plain.sin_addr, &in6->sin6_addr.s6_addr[12], 4);
    return (const struct sockaddr *)&plain;
}

// No process is told it has no network path here (the path hooks are the simulator's), so none is told it is back.
#define NETSHAPE_SAID() 0
#define NETSHAPE_SAY() 1
#define NETSHAPE_CLOSED(fd) netshape_closed(fd)
#define NETSHAPE_CUT_ERRNO ECONNABORTED // what an emulator in flight mode fails them with
#define NETSHAPE_LOOPBACK(sa) netshape_other(sa)
#define NETSHAPE_ADDR(sa) netshape_plain(sa)
#define NETSHAPE_OWN_NAME(name) (!strcasecmp(name, "localhost") || !strcasecmp(name, "ip6-localhost"))
#define NETSHAPE_ASKS_NOBODY(hints) ((hints) && ((hints)->ai_flags & AI_NUMERICHOST))

#ifdef __APPLE__
#define NETSHAPE_NO_NAME 7 // EAI_NODATA, which a phone in flight mode says
#else
#define NETSHAPE_NO_NAME (-5) // EAI_NODATA, which glibc declares for _GNU_SOURCE only

// glibc before 2.36 has no arc4random_uniform.
static unsigned netshape_roll(unsigned n) {
    static _Atomic uint64_t state;
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    uint64_t x = atomic_fetch_add(&state, 0x9e3779b97f4a7c15ULL) + 0x9e3779b97f4a7c15ULL + (uint64_t)ts.tv_nsec;
    x = (x ^ (x >> 30)) * 0xbf58476d1ce4e5b9ULL;
    x = (x ^ (x >> 27)) * 0x94d049bb133111ebULL;
    return (unsigned)((x ^ (x >> 31)) % n);
}
#define NETSHAPE_RANDOM(n) netshape_roll(n)

// Preloaded, a hook has the C library's name, so what it and the core call is looked up behind it.
#define NEXT ((void *)-1L) // RTLD_NEXT, which dlfcn.h declares for _GNU_SOURCE only
static void *netshape_real(const char *name, void *_Atomic *kept) {
    void *found = atomic_load_explicit(kept, memory_order_relaxed);
    if (!found) {
        found = dlsym(NEXT, name);
        atomic_store_explicit(kept, found, memory_order_relaxed);
    }
    return found;
}
#define REAL(name)                                                                                                    \
    ({                                                                                                                \
        static void *_Atomic kept_;                                                                                   \
        (__typeof__(&name))netshape_real(#name, &kept_);                                                              \
    })
#define accept(...) REAL(accept)(__VA_ARGS__)
#define close(...) REAL(close)(__VA_ARGS__)
#define connect(...) REAL(connect)(__VA_ARGS__)
#define dup(...) REAL(dup)(__VA_ARGS__)
#define dup2(...) REAL(dup2)(__VA_ARGS__)
#define getaddrinfo(...) REAL(getaddrinfo)(__VA_ARGS__)
#define listen(...) REAL(listen)(__VA_ARGS__)
#define read(...) REAL(read)(__VA_ARGS__)
#define readv(...) REAL(readv)(__VA_ARGS__)
#define recv(...) REAL(recv)(__VA_ARGS__)
#define recvfrom(...) REAL(recvfrom)(__VA_ARGS__)
#define recvmsg(...) REAL(recvmsg)(__VA_ARGS__)
#define send(...) REAL(send)(__VA_ARGS__)
#define sendmsg(...) REAL(sendmsg)(__VA_ARGS__)
#define sendto(...) REAL(sendto)(__VA_ARGS__)
#define socket(...) REAL(socket)(__VA_ARGS__)
#define write(...) REAL(write)(__VA_ARGS__)
#define writev(...) REAL(writev)(__VA_ARGS__)
#endif

#include "netshape.c"

static int my_listen(int fd, int backlog) {
    int r = listen(fd, backlog);
    struct sockaddr_storage at;
    socklen_t len = sizeof at;
    if (r != 0 || fd < 0 || fd >= LISTEN_FDS || atomic_load(&g_listens[fd]) || getsockname(fd, (struct sockaddr *)&at, &len) != 0) return r;
    if (at.ss_family != AF_INET && at.ss_family != AF_INET6) return r;
    unsigned short port = ntohs(at.ss_family == AF_INET ? ((struct sockaddr_in *)&at)->sin_port : ((struct sockaddr_in6 *)&at)->sin6_port);
    atomic_store(&g_listens[fd], port);
    if (port) atomic_fetch_add(&g_listening[port], 1);
    return r;
}
DYLD_INTERPOSE(my_listen, listen)

__attribute__((constructor)) static void netshape_host_init(void) {
    pthread_atfork(NULL, NULL, after_fork);
    atomic_store_explicit(&g_ready, 1, memory_order_release);
}

/// Picks up the profile file as it is now, and ends the streams to hosts that are offline in it, before returning.
EXPORT void simee_netshape_reload(void) {
    // A write on a stream that was ended must answer an error, not end the process.
    struct sigaction pipe;
    if (!sigaction(SIGPIPE, NULL, &pipe) && pipe.sa_handler == SIG_DFL) signal(SIGPIPE, SIG_IGN);
    reload_now();
    sweep();
}

/// A lookup of `name` that doesn't go through getaddrinfo (the run's own `dns`): waits its round trip, and returns
/// whether the profile fails it.
EXPORT int simee_netshape_lookup(const char *name) {
    return name && !is_literal(name) && !NETSHAPE_OWN_NAME(name) && lookup_fails(name);
}

/// That `name` has the address `address`, as such a lookup found, so rules by name match connections to it.
EXPORT void simee_netshape_learn(const char *name, const char *address) {
    struct sockaddr_storage at;
    memset(&at, 0, sizeof at);
    struct sockaddr_in *a4 = (struct sockaddr_in *)&at;
    struct sockaddr_in6 *a6 = (struct sockaddr_in6 *)&at;
    if (inet_pton(AF_INET, address, &a4->sin_addr) == 1) a4->sin_family = AF_INET;
    else if (inet_pton(AF_INET6, address, &a6->sin6_addr) == 1) a6->sin6_family = AF_INET6;
    else return;
    learn(name, (struct sockaddr *)&at);
}

#ifndef __APPLE__
#undef accept
#undef close
#undef connect
#undef dup
#undef dup2
#undef getaddrinfo
#undef listen
#undef read
#undef readv
#undef recv
#undef recvfrom
#undef recvmsg
#undef send
#undef sendmsg
#undef sendto
#undef socket
#undef write
#undef writev
EXPORT int accept(int fd, struct sockaddr *a, socklen_t *len) { return my_accept(fd, a, len); }
EXPORT int close(int fd) { return my_close(fd); }
EXPORT int connect(int fd, const struct sockaddr *a, socklen_t len) { return my_connect(fd, a, len); }
EXPORT int dup(int fd) { return my_dup(fd); }
EXPORT int dup2(int fd, int to) { return my_dup2(fd, to); }
EXPORT int getaddrinfo(const char *node, const char *service, const struct addrinfo *hints, struct addrinfo **res) {
    return my_getaddrinfo(node, service, hints, res);
}
EXPORT int listen(int fd, int backlog) { return my_listen(fd, backlog); }
EXPORT ssize_t read(int fd, void *b, size_t n) { return my_read(fd, b, n); }
EXPORT ssize_t readv(int fd, const struct iovec *v, int c) { return my_readv(fd, v, c); }
EXPORT ssize_t recv(int fd, void *b, size_t n, int fl) { return my_recv(fd, b, n, fl); }
EXPORT ssize_t recvfrom(int fd, void *b, size_t n, int fl, struct sockaddr *from, socklen_t *len) {
    return my_recvfrom(fd, b, n, fl, from, len);
}
EXPORT ssize_t recvmsg(int fd, struct msghdr *m, int fl) { return my_recvmsg(fd, m, fl); }
EXPORT ssize_t send(int fd, const void *b, size_t n, int fl) { return my_send(fd, b, n, fl); }
EXPORT ssize_t sendmsg(int fd, const struct msghdr *m, int fl) { return my_sendmsg(fd, m, fl); }
EXPORT ssize_t sendto(int fd, const void *b, size_t n, int fl, const struct sockaddr *to, socklen_t len) {
    return my_sendto(fd, b, n, fl, to, len);
}
EXPORT int socket(int domain, int type, int protocol) { return my_socket(domain, type, protocol); }
EXPORT ssize_t write(int fd, const void *b, size_t n) { return my_write(fd, b, n); }
EXPORT ssize_t writev(int fd, const struct iovec *v, int c) { return my_writev(fd, v, c); }

// Their fortified forms, which a library built with _FORTIFY_SOURCE calls instead.
EXPORT ssize_t __read_chk(int fd, void *b, size_t n, size_t room) {
    if (n > room) abort();
    return my_read(fd, b, n);
}
EXPORT ssize_t __recv_chk(int fd, void *b, size_t n, size_t room, int fl) {
    if (n > room) abort();
    return my_recv(fd, b, n, fl);
}
EXPORT ssize_t __recvfrom_chk(int fd, void *b, size_t n, size_t room, int fl, struct sockaddr *from, socklen_t *len) {
    if (n > room) abort();
    return my_recvfrom(fd, b, n, fl, from, len);
}

// Descriptors made by the calls glibc has beside those above start unshaped too.
EXPORT int accept4(int fd, struct sockaddr *a, socklen_t *len, int flags) {
    static void *_Atomic kept;
    int c = ((int (*)(int, struct sockaddr *, socklen_t *, int))netshape_real("accept4", &kept))(fd, a, len, flags);
    fd_reset(c);
    return c;
}
EXPORT int dup3(int fd, int to, int flags) {
    static void *_Atomic kept;
    int r = ((int (*)(int, int, int))netshape_real("dup3", &kept))(fd, to, flags);
    if (r >= 0) fd_reset(to);
    return r;
}
#endif
