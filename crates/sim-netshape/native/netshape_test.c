// Host tests and microbenchmarks for netshape.c's portable core: profile parsing, the published
// profile, rule matching and its cache, per-fd state and the I/O gates, on real host sockets.
// tests/native.rs builds and runs it with the host C compiler:
//
//   cc -std=gnu11 -O2 -pthread -o netshape_test native/netshape_test.c
//   ./netshape_test                          # tests; exit status 0 when all pass
//   ./netshape_test bench                    # ns per call of the hot paths
//   ./netshape_test effective <conf> <host>  # the effective profile per host (compared with Rust's)
#define NETSHAPE_HOST_TEST 1
static unsigned test_roll = 99;               // what NETSHAPE_RANDOM(100) returns
#define NETSHAPE_RANDOM(n) (test_roll % (n))
static _Atomic unsigned long test_matches, test_sockopts;
#define NETSHAPE_COUNT(what) atomic_fetch_add_explicit(&test_##what, 1, memory_order_relaxed)
static int test_peername(int fd, void *sa, void *len);
#define NETSHAPE_PEERNAME(fd, sa, len) test_peername(fd, sa, len)
static _Atomic int test_posts; // how often the shaper said the network changed
static _Atomic int test_say_fails;   // how many posts fail first
#define NETSHAPE_SAY() (atomic_fetch_sub(&test_say_fails, 1) > 0 ? 0 : (atomic_store(&test_say_fails, 0), atomic_fetch_add(&test_posts, 1), 1))
static _Atomic long long test_said; // when another process last did
#define NETSHAPE_SAID() atomic_load(&test_said)
#include "netshape.c"

#include <netinet/tcp.h>
#include <poll.h>
#include <sys/resource.h>
#include <sys/select.h>
#include <sys/wait.h>
#ifdef __APPLE__
#include <sys/event.h>
#endif

static int failures;
#define CHECK(cond)                                                                                                    \
    do {                                                                                                               \
        if (!(cond)) {                                                                                                 \
            fprintf(stderr, "%s:%d: CHECK(%s) failed\n", __FILE__, __LINE__, #cond);                                   \
            failures++;                                                                                                \
        }                                                                                                              \
    } while (0)

static char conf_path[256];

/// Writes the profile file and makes the next reload read it (a new mtime, the check due now).
static void set_conf(const char *text) {
    static long stamp = 1000;
    FILE *f = fopen(conf_path, "w");
    fputs(text, f);
    fclose(f);
    struct timespec times[2] = {{stamp, 0}, {stamp, 0}};
    stamp++;
    utimensat(AT_FDCWD, conf_path, times, 0);
    atomic_store(&g_next_check, 0);
    reload();
}

static struct sockaddr_storage addr(const char *text, int port) {
    struct sockaddr_storage ss;
    memset(&ss, 0, sizeof ss);
    struct sockaddr_in *a4 = (struct sockaddr_in *)&ss;
    struct sockaddr_in6 *a6 = (struct sockaddr_in6 *)&ss;
    if (inet_pton(AF_INET, text, &a4->sin_addr) == 1) {
        a4->sin_family = AF_INET;
        a4->sin_port = htons((uint16_t)port);
    } else if (inet_pton(AF_INET6, text, &a6->sin6_addr) == 1) {
        a6->sin6_family = AF_INET6;
        a6->sin6_port = htons((uint16_t)port);
    }
    return ss;
}

static int match(const char *text) {
    struct sockaddr_storage ss = addr(text, 443);
    return match_rule((struct sockaddr *)&ss);
}

// What the shaper takes for a loopback socket's peer (family 0: the real one), and how long asking takes.
static struct sockaddr_storage test_peers[MAX_FD];
static int64_t test_peername_ns;
static int test_peername(int fd, void *sa, void *len) {
    if (!test_peers[fd].ss_family) return getpeername(fd, sa, len);
    memcpy(sa, &test_peers[fd], sizeof test_peers[fd]);
    sleep_ns(test_peername_ns);
    return 0;
}

static double elapsed_ms(int64_t since) { return (double)(now_ns() - since) / 1e6; }

// ---- tests ----

static void test_parse(void) {
    parser_t ps;
    parse_begin(&ps);
    const char *text = "offline=0\nlatency_ms = 250\ndown_kbps=800\nup_kbps=80\nloss_pct=5\nport_base=41000\nport_count=10\n"
                       "rule 10.0.0.0/8 latency_ms=7\n"
                       "rule 2001:db8::/32 offline=1\n"
                       "rule example.com down_kbps=8 up_kbps=16 loss_pct=1\n"
                       "rule * offline=1\n"
                       "rule 192.168.1.5\n"
                       "rule 10.0.0.0/x\n"
                       "rule 10.0.0.0/40\n"
                       "rule\n"
                       "garbage\n";
    parse_feed(&ps, text, strlen(text));
    parse_end(&ps);
    CHECK(ps.base.latency_ms == 250 && ps.base.down_bps == 100000 && ps.base.up_bps == 10000 && ps.base.loss_pct == 5);
    CHECK(ps.base.port_base == 41000 && ps.base.port_count == 10 && !ps.base.offline);
    CHECK(ps.nrules == 7);
    CHECK(ps.rules[0].family == AF_INET && ps.rules[0].bits == 8 && ps.rules[0].set_latency && ps.rules[0].latency_ms == 7);
    CHECK(ps.rules[1].family == AF_INET6 && ps.rules[1].bits == 32 && ps.rules[1].set_offline && ps.rules[1].offline);
    CHECK(ps.rules[2].family == 0 && ps.rules[2].down_bps == 1000 && ps.rules[2].up_bps == 2000 && ps.rules[2].set_loss);
    CHECK(ps.rules[3].any && !ps.rules[2].any);
    CHECK(ps.rules[4].family == AF_INET && ps.rules[4].bits == 32);
    CHECK(ps.rules[5].bits == 0);  // atoi("x"), as the per-call parser read it
    CHECK(ps.rules[6].bits == 32); // out of range: the whole address

    // At most MAX_RULES rules; lines are cut at 511 bytes (fgets with a 512-byte buffer).
    parse_begin(&ps);
    for (int i = 0; i < MAX_RULES + 5; i++) {
        char line[64];
        int n = snprintf(line, sizeof line, "rule host%d.test latency_ms=%d\n", i, i);
        parse_feed(&ps, line, (size_t)n);
    }
    CHECK(ps.nrules == MAX_RULES && ps.rules[MAX_RULES - 1].latency_ms == MAX_RULES - 1);
    parse_begin(&ps);
    char longline[600];
    memset(longline, 'x', 511);
    strcpy(longline + 511, "latency_ms=9\n");
    for (size_t i = 0; i < strlen(longline); i++) parse_feed(&ps, longline + i, 1); // fed byte by byte
    parse_feed(&ps, "up_kbps=8", 9);                                               // no final newline
    parse_end(&ps);
    CHECK(ps.base.latency_ms == 9 && ps.base.up_bps == 1000);
}

static void test_reload_and_effective(void) {
    set_conf("latency_ms=100\ndown_kbps=800\nrule 10.0.0.0/8 latency_ms=5 offline=1\nrule slow.test up_kbps=8\n");
    profile_t p = effective(0);
    CHECK(p.latency_ms == 100 && p.down_bps == 100000 && !p.offline);
    p = effective(1);
    CHECK(p.latency_ms == 5 && p.offline && p.down_bps == 100000);
    p = effective(2);
    CHECK(p.latency_ms == 100 && p.up_bps == 1000);
    CHECK(effective(3).latency_ms == 100);  // past the rules: the base profile
    CHECK(effective(-1).latency_ms == 100);

    // An unchanged file isn't re-read; a changed one is, once the check is due.
    unsigned seq = atomic_load(&g_pub_seq);
    atomic_store(&g_next_check, 0);
    reload();
    CHECK(atomic_load(&g_pub_seq) == seq);
    set_conf("latency_ms=7\n");
    CHECK(effective(0).latency_ms == 7 && atomic_load(&g_nrules_hint) == 0);
    CHECK(effective(1).latency_ms == 7);

    // Not due yet: the published profile stands.
    FILE *f = fopen(conf_path, "w");
    fputs("latency_ms=8\n", f);
    fclose(f);
    atomic_store(&g_next_check, now_ns() + CHECK_NS);
    CHECK(effective(0).latency_ms == 7);

    // No file: the base profile is cleared and the rules stay (as before).
    set_conf("latency_ms=9\nrule * latency_ms=3\n");
    unlink(conf_path);
    atomic_store(&g_next_check, 0);
    CHECK(effective(0).latency_ms == 0 && effective(1).latency_ms == 3);
    set_conf("");
}

/// Lines for one app reach its process and its extensions', and no other's (#4969).
static void test_app(void) {
    const char *conf = "app com.example.app offline=1\napp com.example.app rule 10.0.0.0/8 latency_ms=5\n"
                       "app com.example.app fail dns fail.test 0 0 9\n";
    const char *own[] = {"UIKitApplication:com.example.app[1234][rb-legacy]", "com.example.app.widget", "UIKitApplication:com.example.app"};
    for (size_t i = 0; i < sizeof own / sizeof *own; i++) {
        setenv("XPC_SERVICE_NAME", own[i], 1);
        set_conf(conf);
        CHECK(effective(0).offline == 1 && effective(1).latency_ms == 5 && atomic_load(&g_fail_kind) == FAIL_DNS);
        set_conf("");
    }
    const char *others[] = {"UIKitApplication:com.example.app2[1][rb-legacy]", "UIKitApplication:com.example.app.beta[1][rb-legacy]",
                            "UIKitApplication:com.example[1][rb-legacy]", "com.example.application", "com.apple.WebKit.Networking", "0", ""};
    for (size_t i = 0; i < sizeof others / sizeof *others; i++) {
        setenv("XPC_SERVICE_NAME", others[i], 1);
        set_conf(conf);
        CHECK(effective(0).offline == 0 && atomic_load(&g_nrules_hint) == 0 && atomic_load(&g_fail_kind) == FAIL_NONE);
        set_conf("");
    }
    unsetenv("XPC_SERVICE_NAME");
    set_conf(conf);
    CHECK(effective(0).offline == 0);
    set_conf("app com.example.app\napp\n"); // malformed
    CHECK(effective(0).offline == 0);
    set_conf("");
}

/// Opens (making it) a file at `rel` under the test's scratch directory.
static int open_under(const char *rel) {
    char path[PATH_MAX];
    snprintf(path, sizeof path, "%s.d/%s", conf_path, rel);
    for (char *c = path + strlen(conf_path); (c = strchr(c + 1, '/'));) {
        *c = 0;
        mkdir(path, 0700);
        *c = '/';
    }
    return open(path, O_CREAT | O_RDWR, 0600);
}

/// WebKit's networking process belongs to the app whose website data it has open (#5209).
static void test_web_app(void) {
#define BOX "data/Containers/Data/Application/0A1B/Library/"
    const struct { const char *path, *id; int extension; } files[] = {
        {"/d/" BOX "WebKit/com.example.app/WebsiteData/ResourceLoadStatistics/observations.db", "com.example.app", 0},
        {"/d/" BOX "Caches/com.example.app/WebKit/AlternativeServices/AlternativeService.sqlite-wal", "com.example.app", 0},
        {"/d/data/Containers/Data/PluginKitPlugin/0A/Library/WebKit/com.example.app.share/WebsiteData/x", "com.example.app.share", 1},
        {"/d/" BOX "Caches/com.example.app/Cache.db", NULL, 0},
        {"/d/" BOX "WebKit/WebsiteData/LocalStorage/x", NULL, 0},
        {"/d/" BOX "WebKit/com.example.app", NULL, 0},
        {"/d/data/Library/WebKit/com.example.app/x", NULL, 0},
        {"/dev/null", NULL, 0},
    };
    for (size_t i = 0; i < sizeof files / sizeof *files; i++) {
        web_app_t a;
        int is = web_app_of(files[i].path, &a);
        CHECK(is == (files[i].id != NULL));
        if (is && files[i].id) CHECK(!strcmp(a.id, files[i].id) && a.extension == files[i].extension);
    }

    const char *conf = "app com.example.app offline=1\n";
    setenv("XPC_SERVICE_NAME", "com.apple.WebKit.Networking", 1);
    set_conf(conf);
    CHECK(effective(0).offline == 0); // its app isn't known yet
    int fd = open_under(BOX "WebKit/com.example.app/WebsiteData/observations.db");
    CHECK(fd >= 0);
    atomic_store(&g_next_check, 0); // the profile is the same file: only the app is new
    CHECK(effective(0).offline == 1);
    close(fd);
    set_conf("app com.example.app latency_ms=3\n"); // known from then on
    CHECK(effective(0).latency_ms == 3);
    set_conf("app com.example latency_ms=3\n");
    CHECK(effective(0).latency_ms == 0);
    set_conf("app com.example.app.beta latency_ms=3\n");
    CHECK(effective(0).latency_ms == 0);

    memset(&g_web_app, 0, sizeof g_web_app);
    fd = open_under("data/Containers/Data/PluginKitPlugin/0A/Library/WebKit/com.example.app.share/WebsiteData/x");
    set_conf(conf);
    CHECK(effective(0).offline == 1); // an extension's web view goes with its app
    close(fd);
    memset(&g_web_app, 0, sizeof g_web_app);
    unsetenv("XPC_SERVICE_NAME");
    set_conf("");
#undef BOX
}

static void test_fail(void) {
    char hits[320];
    snprintf(hits, sizeof hits, "%s.hits", conf_path);
    unlink(hits);
    struct sockaddr_in a = {.sin_family = AF_INET}, b = a, other = a;
    inet_pton(AF_INET, "192.0.2.1", &a.sin_addr);
    inet_pton(AF_INET, "192.0.2.2", &b.sin_addr);
    inet_pton(AF_INET, "192.0.2.9", &other.sin_addr);
    const struct sockaddr *sa = (struct sockaddr *)&a, *sb = (struct sockaddr *)&b, *so = (struct sockaddr *)&other;
    learn("api.fail.test", sa);
    learn("api.fail.test", sb);
    set_conf("fail refused fail.test 2 0 1\n");
    CHECK(!refused(so, 0) && !failing(FAIL_DNS, "api.fail.test", NULL, "1"));
    CHECK(refused(sa, 0) && refused(sb, 0)); // one call, both its addresses
    CHECK(!refused(sa, 1));                  // UDP, but not HTTP/3's port
    a.sin_port = htons(443);
    CHECK(refused(sa, 1)); // still that call
    CHECK(refused(sa, 0) && refused(sb, 0)); // the second
    CHECK(!refused(sa, 0));               // past the limit
    struct stat st;
    CHECK(stat(hits, &st) == 0 && st.st_size == 3);
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    unlink(hits);
    set_conf("fail refused 192.0.2.1 0 0 2\n");
    errno = 0;
    CHECK(admit(fd, sa) == -1 && errno == ECONNREFUSED);
    close(fd);

    unlink(hits);
    set_conf("fail dns fail.test 1 0 3\n");
    struct addrinfo *res = NULL;
    CHECK(my_getaddrinfo("api.fail.test", NULL, NULL, &res) == EAI_NONAME);
    CHECK(!failing(FAIL_DNS, "api.fail.test.", NULL, "all")); // the same lookup again is the next call
    CHECK(!refused(sa, 0));
    set_conf("fail dns * 0 1000 4\n"); // ended in 1970
    CHECK(!failing(FAIL_DNS, "a.test", NULL, "all"));
    set_conf("fail dns * 0\nfail reset * 0 0 5\n"); // malformed, and an unknown kind
    CHECK(!failing(FAIL_DNS, "a.test", NULL, "all") && !refused(sa, 0));
    unlink(hits);
    set_conf("");
}

static void test_match(void) {
    set_conf("rule 10.0.0.0/8 latency_ms=1\n"
             "rule 2001:db8::/32 latency_ms=2\n"
             "rule 192.168.1.5 latency_ms=3\n"
             "rule 172.16.0.0/12 latency_ms=4\n"
             "rule Example.COM latency_ms=5\n"
             "rule 0.0.0.0/0 latency_ms=6\n");
    CHECK(match("10.2.3.4") == 1);
    CHECK(match("2001:db8:1::5") == 2);
    CHECK(match("2001:db9::5") == 0);
    CHECK(match("192.168.1.5") == 3);
    CHECK(match("192.168.1.6") == 6);
    CHECK(match("172.31.255.255") == 4 && match("172.32.0.0") == 6);
    CHECK(match("::ffff:10.1.1.1") == 0); // a mapped address isn't an IPv4 CIDR's, as before
    CHECK(match_rule(NULL) == 0);

    // Hostname rules match addresses through learned names, case-insensitively, by suffix.
    struct sockaddr_storage v6 = addr("2001:db9::7", 443);
    CHECK(match_rule((struct sockaddr *)&v6) == 0);
    learn("API.example.com.", (struct sockaddr *)&v6);
    CHECK(match_rule((struct sockaddr *)&v6) == 5);
    learn("badexample.com", (struct sockaddr *)&v6);
    CHECK(match_rule((struct sockaddr *)&v6) == 0);
    CHECK(match_rule_name("www.example.com.") == 5 && match_rule_name("example.org") == 0 && match_rule_name(NULL) == 0);

    set_conf("rule * latency_ms=1\n");
    CHECK(match("8.8.8.8") == 1 && match("2001:db8::1") == 1 && match_rule_name("x.y") == 1);
    set_conf("");
    unsigned long before = atomic_load(&test_matches);
    CHECK(match("10.0.0.1") == 0 && match_rule_name("example.com") == 0);
    CHECK(atomic_load(&test_matches) == before); // no rules: nothing scanned
}

static int udp_socket(int family) { return my_socket(family, SOCK_DGRAM, 0); }

/// Whether this host can open an IPv6 socket and bind it to ::1. A container without IPv6 can't: the
/// IPv6 cases are skipped there, with the reason printed, and the IPv4 cases still run.
static int ipv6_usable(const char *what) {
    int fd = socket(AF_INET6, SOCK_DGRAM, 0);
    int err = fd < 0 ? errno : 0;
    if (fd >= 0) {
        struct sockaddr_in6 lo = {0};
        lo.sin6_family = AF_INET6;
        lo.sin6_addr = in6addr_loopback;
        if (bind(fd, (struct sockaddr *)&lo, sizeof lo) != 0) err = errno;
        close(fd);
    }
    if (err == 0) return 1;
    if (err != EAFNOSUPPORT && err != EADDRNOTAVAIL && err != EPROTONOSUPPORT) {
        errno = err;
        CHECK(!"IPv6 probe failed for a reason other than missing IPv6 support");
        return 0;
    }
    fprintf(stderr, "SKIPPED: %s: IPv6 is not available on this host (%s)\n", what, strerror(err));
    return 0;
}

static void test_fd_state(void) {
    set_conf("loss_pct=0\nrule 198.51.100.0/24 latency_ms=40\n");
    struct sockaddr_storage remote = addr("198.51.100.7", 53), other = addr("203.0.113.9", 53), local = addr("127.0.0.1", 53);

    int u = udp_socket(AF_INET);
    CHECK(u >= 0 && fd_get(u) == 0);
    CHECK(admit(u, (struct sockaddr *)&remote) == 0);
    uint32_t st = fd_get(u);
    CHECK((st & (FD_SHAPED | FD_TYPED | FD_DGRAM)) == (FD_SHAPED | FD_TYPED | FD_DGRAM) && fd_rule(st) == 1);
    CHECK(admit(u, (struct sockaddr *)&other) == 0 && fd_rule(fd_get(u)) == 0);
    fd_update(u, 0, FD_TSTAMP | FD_DEBT);
    CHECK(admit(u, (struct sockaddr *)&local) == 0 && fd_get(u) == FD_TSTAMP); // loopback: unshaped (timestamps stay on)
    CHECK(admit(u, (struct sockaddr *)&remote) == 0);
    CHECK(my_close(u) == 0 && fd_get(u) == 0); // close clears everything, SO_TIMESTAMP's flag included

    int t = my_socket(AF_INET, SOCK_STREAM, 0);
    set_conf("loss_pct=0\nlatency_ms=0\n");
    CHECK(admit(t, (struct sockaddr *)&remote) == 0);
    CHECK((fd_get(t) & (FD_SHAPED | FD_TYPED | FD_DGRAM)) == (FD_SHAPED | FD_TYPED));

    // A number closed where we can't see it comes back clear from socket(), accept(), dup and dup2.
    atomic_store(&g_fd[t], FD_SHAPED | FD_DGRAM | FD_TSTAMP);
    close(t);
    int again = my_socket(AF_INET, SOCK_STREAM, 0);
    CHECK(again == t && fd_get(again) == 0);
    int pipefd[2];
    CHECK(pipe(pipefd) == 0);
    atomic_store(&g_fd[pipefd[1]], FD_SHAPED);
    CHECK(my_dup2(pipefd[0], pipefd[1]) == pipefd[1] && fd_get(pipefd[1]) == 0);
    atomic_store(&g_fd[pipefd[1]], FD_SHAPED);
    CHECK(my_dup2(-1, pipefd[1]) == -1 && fd_get(pipefd[1]) == FD_SHAPED); // a failed dup2 closes nothing
    CHECK(my_dup2(pipefd[1], pipefd[1]) == pipefd[1] && fd_get(pipefd[1]) == FD_SHAPED);
    int d = dup(pipefd[0]);
    close(d);
    atomic_store(&g_fd[d], FD_SHAPED);
    CHECK(my_dup(pipefd[0]) == d && fd_get(d) == 0);
    my_close(d);
    my_close(pipefd[0]);
    my_close(pipefd[1]);
    my_close(again);

    // Offline refuses remote connects only.
    set_conf("offline=1\n");
    int o = my_socket(AF_INET, SOCK_STREAM, 0);
    errno = 0;
    CHECK(admit(o, (struct sockaddr *)&remote) == -1 && errno == ENETUNREACH);
    CHECK(admit(o, (struct sockaddr *)&local) == 0);
    my_close(o);
    set_conf("");
}

static void test_datagram_gate_and_cache(void) {
    set_conf("rule 198.51.100.0/24 offline=1\n"
             "rule 203.0.113.0/24 loss_pct=50\n"
             "rule cached.test latency_ms=9\n");
    struct sockaddr_storage off = addr("198.51.100.7", 53), lossy = addr("203.0.113.9", 53), plain = addr("192.0.2.1", 53),
                            v6 = addr("2001:db8::1", 53), local = addr("127.0.0.1", 53);
    int u = udp_socket(AF_INET);
    errno = 0;
    CHECK(send_gate(u, (struct sockaddr *)&off, "x", 1) == -1 && errno == ENETUNREACH);
    test_roll = 10;
    CHECK(send_gate(u, (struct sockaddr *)&lossy, "x", 1) == 1);
    test_roll = 90;
    CHECK(send_gate(u, (struct sockaddr *)&lossy, "x", 1) == 0);
    test_roll = 99;
    CHECK(send_gate(u, (struct sockaddr *)&plain, "x", 1) == 0 && fd_rule(fd_get(u)) == 0);
    // A loopback destination leaves the socket's state alone; a connected (NULL) send uses it.
    CHECK(send_gate(u, (struct sockaddr *)&local, "x", 1) == 0 && (fd_get(u) & FD_SHAPED));

    // One match per destination while rules and names stay the same; one socket-type read per socket.
    unsigned long m0 = atomic_load(&test_matches), s0 = atomic_load(&test_sockopts);
    for (int i = 0; i < 100; i++) CHECK(send_gate(u, (struct sockaddr *)&plain, "x", 1) == 0);
    CHECK(atomic_load(&test_matches) - m0 == 0 && atomic_load(&test_sockopts) == s0);
    CHECK(send_gate(u, (struct sockaddr *)&lossy, "x", 1) == 0);
    CHECK(send_gate(u, (struct sockaddr *)&lossy, "x", 1) == 0 && fd_rule(fd_get(u)) == 2);
    CHECK(atomic_load(&test_matches) - m0 == 1);
    // A name learned for the address can change its rule: the cache misses once.
    learn("a.cached.test", (struct sockaddr *)&lossy);
    CHECK(send_gate(u, (struct sockaddr *)&lossy, "x", 1) == 0 && atomic_load(&test_matches) - m0 == 2 && fd_rule(fd_get(u)) == 2);
    learn("a.cached.test", (struct sockaddr *)&lossy); // the same name again: nothing changes
    CHECK(send_gate(u, (struct sockaddr *)&lossy, "x", 1) == 0 && atomic_load(&test_matches) - m0 == 2);
    learn("a.cached.test", (struct sockaddr *)&plain);
    CHECK(send_gate(u, (struct sockaddr *)&plain, "x", 1) == 0 && fd_rule(fd_get(u)) == 3);
    // New rules: matched again under them.
    set_conf("rule 192.0.2.0/24 latency_ms=1\n");
    CHECK(send_gate(u, (struct sockaddr *)&plain, "x", 1) == 0 && fd_rule(fd_get(u)) == 1);
    // IPv6 destinations are cached by their whole address.
    if (ipv6_usable("IPv6 destination cache cases")) {
        int u6 = udp_socket(AF_INET6);
        set_conf("rule 2001:db8::1 latency_ms=1\n");
        struct sockaddr_storage v6b = addr("2001:db8::2", 53);
        CHECK(send_gate(u6, (struct sockaddr *)&v6, "x", 1) == 0 && fd_rule(fd_get(u6)) == 1);
        CHECK(send_gate(u6, (struct sockaddr *)&v6b, "x", 1) == 0 && fd_rule(fd_get(u6)) == 0);
        CHECK(send_gate(u6, (struct sockaddr *)&v6, "x", 1) == 0 && fd_rule(fd_get(u6)) == 1);
        my_close(u6);
    }
    my_close(u);
    set_conf("");
}

static void test_unshaped_paths(void) {
    set_conf("latency_ms=500\nup_kbps=8\ndown_kbps=8\nrule * latency_ms=500\n");
    int sp[2];
    CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, sp) == 0);
    unsigned long m0 = atomic_load(&test_matches), s0 = atomic_load(&test_sockopts);
    int64_t t0 = now_ns();
    char buf[4096] = {0};
    for (int i = 0; i < 100; i++) {
        CHECK(my_send(sp[0], buf, 1000, 0) == 1000 && my_recv(sp[1], buf, sizeof buf, 0) == 1000);
        CHECK(my_write(sp[1], buf, 10) == 10 && my_read(sp[0], buf, sizeof buf) == 10);
        struct iovec v = {buf, 5};
        CHECK(my_writev(sp[0], &v, 1) == 5 && my_readv(sp[1], &v, 1) == 5);
        struct msghdr m = {0};
        m.msg_iov = &v;
        m.msg_iovlen = 1;
        CHECK(my_sendmsg(sp[0], &m, 0) == 5 && my_recvmsg(sp[1], &m, 0) == 5);
        CHECK(my_sendto(sp[0], buf, 3, 0, NULL, 0) == 3 && my_recvfrom(sp[1], buf, 3, 0, NULL, NULL) == 3);
    }
    // Unshaped: no rule matched, no getsockopt, no state, no shaping delay.
    CHECK(atomic_load(&test_matches) == m0 && atomic_load(&test_sockopts) == s0);
    CHECK(fd_get(sp[0]) == 0 && fd_get(sp[1]) == 0);
    CHECK(elapsed_ms(t0) < 400);
    my_close(sp[0]);
    my_close(sp[1]);
    set_conf("");
}

/// Before the constructor has run (libSystem may still be initializing), every hook calls the real
/// function and touches neither the thread-local depth nor any shaper state.
static void test_not_ready(void) {
    set_conf("latency_ms=500\nup_kbps=8\ndown_kbps=8\nrule * latency_ms=500\n");
    int sp[2];
    CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, sp) == 0);
    atomic_store(&g_fd[sp[0]], FD_SHAPED | FD_TYPED | FD_DGRAM); // would be gated, delayed and paced if ready
    atomic_store(&g_ready, 0);
    g_depth = 7; // a poisoned depth: a hook that read or wrote it would change it or skip the real call
    unsigned long m0 = atomic_load(&test_matches), s0 = atomic_load(&test_sockopts);
    int64_t t0 = now_ns();
    char buf[4096] = {0};
    struct iovec v = {buf, 5};
    struct msghdr m = {0};
    m.msg_iov = &v;
    m.msg_iovlen = 1;
    CHECK(my_send(sp[0], buf, 1000, 0) == 1000 && my_recv(sp[1], buf, sizeof buf, 0) == 1000);
    CHECK(my_sendto(sp[0], buf, 3, 0, NULL, 0) == 3 && my_recvfrom(sp[1], buf, 3, 0, NULL, NULL) == 3);
    CHECK(my_sendmsg(sp[0], &m, 0) == 5 && my_recvmsg(sp[1], &m, 0) == 5);
    CHECK(my_write(sp[1], buf, 10) == 10 && my_read(sp[0], buf, sizeof buf) == 10);
    CHECK(my_writev(sp[0], &v, 1) == 5 && my_readv(sp[1], &v, 1) == 5);
    CHECK(g_depth == 7);
    CHECK(atomic_load(&test_matches) == m0 && atomic_load(&test_sockopts) == s0);
    CHECK(elapsed_ms(t0) < 400);
    g_depth = 0;
    atomic_store(&g_ready, 1);
    my_close(sp[0]);
    my_close(sp[1]);
    set_conf("");
}

/// A connected TCP pair over loopback, the client end marked shaped as if its peer were remote.
static void tcp_pair(int *client, int *server) {
    int l = my_socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_storage any = addr("127.0.0.1", 0);
    socklen_t len = sizeof(struct sockaddr_in);
    CHECK(bind(l, (struct sockaddr *)&any, len) == 0 && listen(l, 1) == 0);
    CHECK(getsockname(l, (struct sockaddr *)&any, &len) == 0);
    *client = my_socket(AF_INET, SOCK_STREAM, 0);
    CHECK(my_connect(*client, (struct sockaddr *)&any, len) == 0);
    *server = my_accept(l, NULL, NULL);
    my_close(l);
    int one = 1;
    setsockopt(*client, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one);
    CHECK(fd_get(*client) == 0); // loopback isn't shaped
    atomic_store(&g_fd[*client], FD_SHAPED | FD_TYPED);
}

static void test_bucket(void) {
    // The link is shared: bytes queue behind the ones already in flight (100 KB/s, 50 ms booked).
    _Atomic int64_t free_at = now_ns() + 50000000;
    int64_t t0 = now_ns();
    bucket_wait(&free_at, 1000, 100000);
    CHECK(elapsed_ms(t0) >= 58);
    CHECK(atomic_load(&free_at) - t0 >= 59000000);
}

static void test_tcp_pacing(void) {
    int c, s;
    char buf[16384] = {0};
    tcp_pair(&c, &s);
    // Upload at 800 kbit/s (100 KB/s): 10 KB takes at least 100 ms.
    set_conf("up_kbps=800\n");
    int64_t t0 = now_ns();
    CHECK(my_send(c, buf, 10000, 0) == 10000);
    CHECK(elapsed_ms(t0) >= 95);
    CHECK(recv(s, buf, 10000, MSG_WAITALL) == 10000);
    // Latency: a receive after a send owes one round trip; a second receive doesn't.
    set_conf("latency_ms=60\n");
    CHECK(my_send(c, "ping", 4, 0) == 4 && (fd_get(c) & FD_SENT));
    CHECK(send(s, "pong", 4, 0) == 4 && send(s, "more", 4, 0) == 4);
    t0 = now_ns();
    CHECK(my_recv(c, buf, 4, MSG_WAITALL) == 4);
    CHECK(elapsed_ms(t0) >= 55 && !(fd_get(c) & FD_SENT));
    // The round-trip debt a renamed connection owes is paid once, too.
    fd_update(c, 0, FD_DEBT);
    t0 = now_ns();
    CHECK(my_read(c, buf, 4) == 4 && elapsed_ms(t0) >= 55 && !(fd_get(c) & FD_DEBT));
    // Loss stalls a TCP stream (200 ms plus a round trip) instead of dropping bytes.
    set_conf("loss_pct=50\n");
    test_roll = 10;
    t0 = now_ns();
    CHECK(my_write(c, "x", 1) == 1 && elapsed_ms(t0) >= 195);
    test_roll = 99;
    CHECK(recv(s, buf, 1, 0) == 1);
    my_close(c);
    my_close(s);
    set_conf("");
}

static size_t client_hello(unsigned char *b, const char *host) {
    size_t n = strlen(host), i = 0;
    b[i++] = 0x16, b[i++] = 0x03, b[i++] = 0x01, b[i++] = 0, b[i++] = 0; // record header (length unchecked)
    b[i++] = 0x01, b[i++] = 0, b[i++] = 0, b[i++] = 0;                   // ClientHello
    b[i++] = 0x03, b[i++] = 0x03;
    memset(b + i, 0, 32), i += 32;                                       // random
    b[i++] = 0;                                                          // session id
    b[i++] = 0, b[i++] = 2, b[i++] = 0x13, b[i++] = 0x01;                // cipher suites
    b[i++] = 1, b[i++] = 0;                                              // compression
    size_t ext = 4 + 5 + n;
    b[i++] = (unsigned char)(ext >> 8), b[i++] = (unsigned char)ext;
    b[i++] = 0, b[i++] = 0;                                              // server_name
    b[i++] = (unsigned char)((5 + n) >> 8), b[i++] = (unsigned char)(5 + n);
    b[i++] = (unsigned char)((3 + n) >> 8), b[i++] = (unsigned char)(3 + n);
    b[i++] = 0;
    b[i++] = (unsigned char)(n >> 8), b[i++] = (unsigned char)n;
    memcpy(b + i, host, n);
    return i + n;
}

static void test_inspect_first(void) {
    unsigned char hello[256];
    char name[128];
    size_t n = client_hello(hello, "api.slow.test");
    CHECK(tls_sni(hello, n, name, sizeof name) && !strcmp(name, "api.slow.test"));
    const char *req = "GET / HTTP/1.1\r\nHost: www.example.com:8080\r\n\r\n";
    CHECK(http_host((const unsigned char *)req, strlen(req), name, sizeof name) && !strcmp(name, "www.example.com"));
    CHECK(!http_host((const unsigned char *)"BREW / HTCPCP\r\n", 15, name, sizeof name));

    // The SNI names the connection: its rule changes, and the handshake's round trip is owed.
    set_conf("rule slow.test latency_ms=10\nrule blocked.test offline=1\n");
    int c, s;
    tcp_pair(&c, &s);
    CHECK(my_send(c, hello, n, 0) == (ssize_t)n);
    uint32_t st = fd_get(c);
    CHECK(fd_rule(st) == 1 && (st & FD_DEBT) && (st & FD_SEEN));
    CHECK(my_send(c, hello, n, 0) == (ssize_t)n); // only the first bytes are inspected
    my_close(c);
    my_close(s);
    tcp_pair(&c, &s);
    n = client_hello(hello, "www.blocked.test");
    errno = 0;
    CHECK(my_send(c, hello, n, 0) == -1 && errno == ECONNRESET);
    my_close(c);
    my_close(s);
    set_conf("");
}

static void test_udp_delay(void) {
    // A shaped datagram socket with latency turns SO_TIMESTAMP on once and delays delivery.
    set_conf("latency_ms=50\n");
    int a = udp_socket(AF_INET), b = udp_socket(AF_INET);
    struct sockaddr_storage any = addr("127.0.0.1", 0);
    socklen_t len = sizeof(struct sockaddr_in);
    CHECK(bind(b, (struct sockaddr *)&any, len) == 0 && getsockname(b, (struct sockaddr *)&any, &len) == 0);
    atomic_store(&g_fd[b], FD_SHAPED | FD_TYPED | FD_DGRAM);
    profile_t p;
    CHECK(udp_delayed(b, &p) && p.latency_ms == 50 && (fd_get(b) & FD_TSTAMP));
    CHECK(sendto(a, "x", 1, 0, (struct sockaddr *)&any, len) == 1);
    int64_t t0 = now_ns();
    char buf[8];
    CHECK(my_recv(b, buf, sizeof buf, 0) == 1 && elapsed_ms(t0) >= 45);
    my_close(a);
    my_close(b);
    set_conf("");
}

static _Atomic int stop;

// ---- going offline with streams open (#4102) ----

/// A connected pair whose client end connected, as far as the shaper knows, to `text`.
static void remote_pair(int *c, int *s, const char *text) {
    tcp_pair(c, s);
    test_peers[*c] = addr(text, 443);
    CHECK(admit(*c, (struct sockaddr *)&test_peers[*c]) == 0);
    watch_open(*c); // what my_connect does after a remote connect
}

static void close_pair(int c, int s) {
    my_close(c);
    memset(&test_peers[c], 0, sizeof test_peers[c]);
    my_close(s);
}

/// Replaces the profile as simee does (a rename) and leaves noticing it to the shaper.
static void swap_conf(const char *text) {
    char tmp[300];
    snprintf(tmp, sizeof tmp, "%s.new", conf_path);
    FILE *f = fopen(tmp, "w");
    fputs(text, f);
    fclose(f);
    CHECK(rename(tmp, conf_path) == 0);
}

/// Two profiles written in one tick of the filesystem's clock have one mtime: the second is still read.
static void test_same_mtime(void) {
    const struct timespec times[2] = {{500, 0}, {500, 0}};
    for (int ms = 1; ms <= 2; ms++) {
        char tmp[300], text[32];
        snprintf(tmp, sizeof tmp, "%s.new", conf_path);
        snprintf(text, sizeof text, "latency_ms=%d\n", ms); // the same length, too
        FILE *f = fopen(tmp, "w");
        fputs(text, f);
        fclose(f);
        CHECK(utimensat(AT_FDCWD, tmp, times, 0) == 0 && rename(tmp, conf_path) == 0);
        reload_now();
        CHECK(effective(0).latency_ms == ms);
    }
    unsigned seq = atomic_load(&g_pub_seq);
    reload_now();
    CHECK(atomic_load(&g_pub_seq) == seq); // unchanged: not read again
    set_conf("");
}

/// A profile that can't be opened, as the app has no descriptor left, isn't taken for an empty one: the last stays
/// in force and the new one is read once it can be.
static void test_no_descriptor_left(void) {
    set_conf("offline=1\n");
    swap_conf("latency_ms=6\n");
    struct rlimit was, none;
    CHECK(getrlimit(RLIMIT_NOFILE, &was) == 0);
    none = was;
    none.rlim_cur = 0;
    CHECK(setrlimit(RLIMIT_NOFILE, &none) == 0);
    reload_now();
    CHECK(effective(0).offline);
    CHECK(setrlimit(RLIMIT_NOFILE, &was) == 0);
    reload_now();
    CHECK(!effective(0).offline && effective(0).latency_ms == 6);
    set_conf("");
}

/// A profile file that goes away and comes back as it was is read again.
static void test_file_comes_back(void) {
    char away[300];
    snprintf(away, sizeof away, "%s.away", conf_path);
    set_conf("latency_ms=6\n");
    CHECK(rename(conf_path, away) == 0);
    reload_now();
    CHECK(effective(0).latency_ms == 0);
    CHECK(rename(away, conf_path) == 0);
    reload_now();
    CHECK(effective(0).latency_ms == 6);
    set_conf("");
}

/// Waits until the shaper has picked up a profile with `rules` rules that is offline or not.
static void picked_up(int offline, int rules) {
    int64_t t0 = now_ns();
    while ((effective(0).offline != offline || atomic_load(&g_nrules_hint) != rules) && elapsed_ms(t0) < 10000) sleep_ns(5000000);
    CHECK(effective(0).offline == offline && atomic_load(&g_nrules_hint) == rules);
}

enum { WAIT_READ, WAIT_RECV, WAIT_RECVMSG, WAIT_POLL, WAIT_SELECT, WAIT_KEVENT, WAIT_WRITE, WAITS };
typedef struct {
    int kind, fd, err;
    ssize_t r;
    _Atomic int done;
} waiter_t;

/// Blocks on `fd` one way with no call of its own that would notice a profile change.
static void *waiter(void *arg) {
    waiter_t *w = arg;
    static char big[1 << 16];
    char b[8];
    struct iovec v = {b, sizeof b};
    struct msghdr m = {0};
    m.msg_iov = &v;
    m.msg_iovlen = 1;
    errno = 0;
    if (w->kind == WAIT_POLL) {
        struct pollfd p = {w->fd, POLLIN, 0};
        poll(&p, 1, 30000);
    } else if (w->kind == WAIT_SELECT) {
        fd_set set;
        FD_ZERO(&set);
        FD_SET(w->fd, &set);
        struct timeval tv = {30, 0};
        select(w->fd + 1, &set, NULL, NULL, &tv);
#ifdef __APPLE__
    } else if (w->kind == WAIT_KEVENT) {
        int kq = kqueue();
        struct kevent ev;
        struct timespec ts = {30, 0};
        EV_SET(&ev, w->fd, EVFILT_READ, EV_ADD, 0, 0, NULL);
        kevent(kq, &ev, 1, &ev, 1, &ts);
        close(kq);
#endif
    }
    if (w->kind == WAIT_WRITE) while ((w->r = my_write(w->fd, big, sizeof big)) > 0) {}
    else if (w->kind == WAIT_RECV) w->r = my_recv(w->fd, b, sizeof b, 0);
    else if (w->kind == WAIT_RECVMSG) w->r = my_recvmsg(w->fd, &m, 0);
    else w->r = my_read(w->fd, b, sizeof b);
    w->err = errno;
    atomic_store(&w->done, 1);
    return NULL;
}

/// Whether a request and its answer get through.
static int echoes(int c, int s) {
    char b[8];
    return my_send(c, "ping", 4, 0) == 4 && recv(s, b, 4, MSG_WAITALL) == 4 && send(s, "pong", 4, 0) == 4 && my_recv(c, b, 4, MSG_WAITALL) == 4;
}

/// Waits up to 10 s for the stream on `fd` to be cut; returns whether it was.
static int cut_soon(int fd) {
    for (int64_t t0 = now_ns(); elapsed_ms(t0) < 10000; sleep_ns(5000000))
        if (fd_get(fd) & FD_CUT) return 1;
    return 0;
}

static void test_offline_cuts_open_streams(void) {
#ifndef SO_NOSIGPIPE
    signal(SIGPIPE, SIG_IGN); // elsewhere the shaper sets the option itself
#endif
    char b[8];
    set_conf("rule 203.0.113.0/24 offline=0\n");
    int c[WAITS], s[WAITS], keep, keep_s, local, local_s;
    waiter_t w[WAITS];
    pthread_t t[WAITS];
    for (int i = 0; i < WAITS; i++) {
        remote_pair(&c[i], &s[i], "198.51.100.7");
        CHECK(echoes(c[i], s[i]));
        w[i] = (waiter_t){.kind = i, .fd = c[i]};
        pthread_create(&t[i], NULL, waiter, &w[i]);
    }
    remote_pair(&keep, &keep_s, "203.0.113.9");
    // A number closed and reused where the shaper couldn't see it: marked shaped, its peer loopback.
    tcp_pair(&local, &local_s);
    sleep_s(0.3);
    for (int i = 0; i < WAITS; i++) CHECK(!atomic_load(&w[i].done));

    // The whole profile goes offline; the one host's rule keeps it online.
    int64_t t0 = now_ns();
    swap_conf("offline=1\nrule 203.0.113.0/24 offline=0\n");
    for (int i = 0; i < WAITS; i++) {
        while (!atomic_load(&w[i].done) && elapsed_ms(t0) < 10000) sleep_ns(5000000);
        if (!atomic_load(&w[i].done)) {
            fprintf(stderr, "waiter %d still blocked after 10 s offline\n", i);
            failures++;
            shutdown(c[i], SHUT_RDWR);
        }
        pthread_join(t[i], NULL);
        CHECK(w[i].r == -1 && w[i].err == ECONNRESET);
        // The next request fails in every form, and none reaches the server.
        struct iovec v = {b, 1};
        struct msghdr m = {0};
        m.msg_iov = &v;
        m.msg_iovlen = 1;
#define FAILS(call) CHECK((errno = 0, (call)) == -1 && errno == ECONNRESET)
        FAILS(my_send(c[i], "x", 1, 0));
        FAILS(my_sendto(c[i], "x", 1, 0, NULL, 0));
        FAILS(my_sendmsg(c[i], &m, 0));
        FAILS(my_write(c[i], "x", 1));
        FAILS(my_writev(c[i], &v, 1));
        FAILS(my_recv(c[i], b, 1, 0));
        FAILS(my_recvfrom(c[i], b, 1, 0, NULL, NULL));
        FAILS(my_recvmsg(c[i], &m, 0));
        FAILS(my_read(c[i], b, 1));
        FAILS(my_readv(c[i], &v, 1));
        close_pair(c[i], s[i]);
    }
    sleep_s(0.6); // two more sweeps
    CHECK(echoes(keep, keep_s) && echoes(local, local_s) && !(fd_get(local) & FD_CUT));
    close_pair(local, local_s);

    // A rule added later cuts the host it names, and only it: `keep` matched rule 1 when it
    // connected, which is now the offline rule of another host.
    int other, other_s;
    swap_conf("");
    picked_up(0, 0);
    remote_pair(&other, &other_s, "192.0.2.8");
    CHECK(echoes(other, other_s)); // back online, new streams work
    swap_conf("rule 192.0.2.8 offline=1\n");
    CHECK(cut_soon(other));
    FAILS(my_read(other, b, 1));
    CHECK(echoes(keep, keep_s));
    close_pair(other, other_s);
    close_pair(keep, keep_s);

    // Two hosts at one address: each stream goes by the name it gave.
    unsigned char hello[256];
    int a, a_s;
    swap_conf("");
    picked_up(0, 0);
    remote_pair(&a, &a_s, "192.0.2.9");
    remote_pair(&other, &other_s, "192.0.2.9");
    size_t n = client_hello(hello, "a.shared.test");
    CHECK(my_send(a, hello, n, 0) == (ssize_t)n && recv(a_s, hello, n, MSG_WAITALL) == (ssize_t)n);
    n = client_hello(hello, "b.shared.test");
    CHECK(my_send(other, hello, n, 0) == (ssize_t)n && recv(other_s, hello, n, MSG_WAITALL) == (ssize_t)n);
    swap_conf("rule b.shared.test offline=1\n");
    CHECK(cut_soon(other) && echoes(a, a_s));
    close_pair(other, other_s);
    close_pair(a, a_s);

    // The same for sockets that give no name: each goes by the one its address had when it connected.
    int quic = udp_socket(AF_INET), was_offline = 0;
    test_peers[quic] = addr("192.0.2.11", 443);
    swap_conf("");
    picked_up(0, 0);
    learn("a.shared.test", (struct sockaddr *)&test_peers[quic]);
    remote_pair(&a, &a_s, "192.0.2.11");
    CHECK(admit(quic, (struct sockaddr *)&test_peers[quic]) == 0);
    watch_open(quic);
    learn("b.shared.test", (struct sockaddr *)&test_peers[quic]);
    remote_pair(&other, &other_s, "192.0.2.11");
    swap_conf("rule b.shared.test offline=1\n");
    CHECK(cut_soon(other));
    sleep_s(0.6); // two more sweeps
    CHECK(echoes(a, a_s) && send_gate(quic, NULL, "x", 1) == 0);
    swap_conf("rule 203.0.113.1 latency_ms=1\nrule a.shared.test offline=1\n");
    CHECK(cut_soon(a));
    for (t0 = now_ns(); !was_offline && elapsed_ms(t0) < 10000; sleep_ns(5000000)) was_offline = send_gate(quic, NULL, "x", 1) == -1;
    CHECK(was_offline);
    close_pair(other, other_s);
    close_pair(a, a_s);
    my_close(quic);
    memset(&test_peers[quic], 0, sizeof test_peers[quic]);

    // A connected datagram socket (HTTP/3) of a host whose rule goes offline can't send.
    swap_conf("");
    picked_up(0, 0);
    int u = udp_socket(AF_INET);
    test_peers[u] = addr("192.0.2.10", 443);
    CHECK(admit(u, (struct sockaddr *)&test_peers[u]) == 0 && send_gate(u, NULL, "x", 1) == 0);
    watch_open(u);
    swap_conf("rule 203.0.113.1 latency_ms=1\nrule 192.0.2.10 offline=1\n");
    t0 = now_ns();
    while (send_gate(u, NULL, "x", 1) == 0 && elapsed_ms(t0) < 10000) sleep_ns(5000000);
    errno = 0;
    CHECK(send_gate(u, NULL, "x", 1) == -1 && errno == ENETUNREACH);
    my_close(u);
    memset(&test_peers[u], 0, sizeof test_peers[u]);
}

// ---- the network path (#5005) ----

/// Whether a routing socket lookup of `text`, of message type `type`, is refused.
static int no_route(const char *text, int type) {
    struct sockaddr_storage dst = addr(text, 0);
    size_t len = dst.ss_family == AF_INET6 ? sizeof(struct sockaddr_in6) : sizeof(struct sockaddr_in);
    unsigned char m[92 + sizeof dst] = {0};
    m[2] = 5; // RTM_VERSION
    m[3] = (unsigned char)type;
    int32_t has_dst = 1; // RTA_DST
    memcpy(m + 12, &has_dst, sizeof has_dst);
    memcpy(m + 92, &dst, len);
    errno = 0;
    int refused = route_refused(m, 92 + len);
    CHECK(!refused || errno == ESRCH);
    CHECK(!route_refused(m, 92)); // no destination in it: the kernel's to refuse
    return refused;
}

/// Waits until the shaper has said the network changed `n` times since `from`, and that it then stops.
static void told_back(int from, int n) {
    int64_t t0 = now_ns();
    while (atomic_load(&test_posts) < from + n && elapsed_ms(t0) < 10000) sleep_ns(5000000);
    sleep_ns(3 * CHECK_NS);
    CHECK(atomic_load(&test_posts) == from + n);
    CHECK(!atomic_load(&g_told_off));
}

static void test_path(void) {
    enum { GET = 4, SILENT = 0x11, ADD = 1 };
    // Nothing would tell this process that the path is back: it is never told there is none.
    atomic_store(&g_hears_nwi, 0);
    swap_conf("offline=1\n");
    CHECK(!no_route("0.0.0.0", SILENT) && !atomic_load(&g_told_off));
    atomic_store(&g_hears_nwi, 1);
    // The lookup reads the profile itself, however recently it was checked.
    swap_conf("latency_ms=1\n");
    reload();
    CHECK(!no_route("0.0.0.0", SILENT) && !no_route("93.184.215.14", GET));
    swap_conf("offline=1\n");
    CHECK(no_route("0.0.0.0", SILENT) && no_route("::", SILENT) && no_route("93.184.215.14", GET) && no_route("2606:4700::1", GET));
    // Offline, a lookup of local names only stays one: it finds nothing, as on an offline device.
    CHECK(dns_scope(LOCAL_ONLY) == LOCAL_ONLY && dns_scope(0) == 0 && dns_scope(4) == 4);
    // Loopback stays reachable, and only lookups are refused.
    CHECK(!no_route("127.0.0.1", SILENT) && !no_route("::1", SILENT) && !no_route("0.0.0.0", ADD));
    // While offline nothing is posted; back online it is, twice, whoever wrote the profile.
    int posts = atomic_load(&test_posts);
    sleep_ns(3 * CHECK_NS);
    CHECK(atomic_load(&test_posts) == posts && atomic_load(&g_told_off));
    swap_conf("latency_ms=1\n");
    // Back, it asks every interface, before the thread has seen the change and for a while after.
    CHECK(dns_scope(LOCAL_ONLY) == 0);
    told_back(posts, 2);
    CHECK(dns_scope(LOCAL_ONLY) == 0 && dns_scope(4) == 4);
    atomic_fetch_sub(&g_back, 11000000000LL);
    CHECK(dns_scope(LOCAL_ONLY) == LOCAL_ONLY);
    // A rule that keeps a host online: the app must still try it.
    swap_conf("offline=1\nrule 203.0.113.0/24 offline=0\n");
    CHECK(!no_route("0.0.0.0", SILENT) && !no_route("203.0.113.1", SILENT));
    // Such a rule added while the app is offline, and a profile that is simply gone.
    swap_conf("offline=1\n");
    CHECK(no_route("0.0.0.0", SILENT));
    posts = atomic_load(&test_posts);
    swap_conf("offline=1\nrule 203.0.113.0/24 offline=0\n");
    told_back(posts, 2);
    swap_conf("offline=1\n");
    CHECK(no_route("::", SILENT));
    posts = atomic_load(&test_posts);
    unlink(conf_path);
    told_back(posts, 2);
    // What another process said before the last refusal doesn't count; what it says after does, for the
    // first post only when it is no newer than this process's first look.
    atomic_store(&test_said, now_ns());
    for (int newer = 0; newer <= 2; newer++) {
        swap_conf("offline=1\n");
        CHECK(no_route("0.0.0.0", SILENT));
        posts = atomic_load(&test_posts);
        if (newer) atomic_store(&test_said, newer == 1 ? now_ns() : INT64_MAX);
        swap_conf("latency_ms=1\n");
        sleep_ns(4 * CHECK_NS);
        told_back(posts, 2 - newer);
    }
    atomic_store(&test_said, 0);
    // Posts that fail are made again.
    swap_conf("offline=1\n");
    CHECK(no_route("0.0.0.0", SILENT));
    posts = atomic_load(&test_posts);
    atomic_store(&test_say_fails, 2);
    swap_conf("latency_ms=1\n");
    told_back(posts, 2);
    // Code that asks for the path's state: "offline" is followed by a post too, and with a host kept
    // online it isn't the answer, as nothing would follow it.
    swap_conf("offline=1\nrule 203.0.113.0/24 offline=0\n");
    picked_up(1, 1);
    CHECK(!answers_offline() && !atomic_load(&g_told_off));
    swap_conf("offline=1\n");
    picked_up(1, 0);
    posts = atomic_load(&test_posts);
    CHECK(answers_offline() && atomic_load(&g_told_off));
    swap_conf("latency_ms=1\n");
    told_back(posts, 2);
    CHECK(!answers_offline());
    // A process that hears of no change has to ask again anyway.
    swap_conf("offline=1\n");
    picked_up(1, 0);
    atomic_store(&g_hears_nwi, 0);
    CHECK(answers_offline() && !atomic_load(&g_told_off));
    atomic_store(&g_hears_nwi, 1);
    // Off and on faster than the thread looks: the refused lookup is still answered.
    swap_conf("offline=1\n");
    CHECK(no_route("0.0.0.0", SILENT));
    posts = atomic_load(&test_posts);
    swap_conf("latency_ms=2\n");
    CHECK(!no_route("0.0.0.0", SILENT));
    told_back(posts, 2);
}

/// Waits up to 10 s for the socket on `fd` to go by rule `rule`; returns whether it does.
static int rule_soon(int fd, int rule) {
    for (int64_t t0 = now_ns(); elapsed_ms(t0) < 10000; sleep_ns(5000000))
        if (fd_rule(fd_get(fd)) == rule) return 1;
    return 0;
}

/// #4979: new rules give an index to another host; an open connection keeps its own host's rule.
static void test_open_streams_follow_their_rule(void) {
    int a, a_s, b, b_s, u = udp_socket(AF_INET);
    char x[8];
    swap_conf("rule a.order.test latency_ms=1\n");
    picked_up(0, 1);
    struct sockaddr_storage at_a = addr("192.0.2.21", 443), at_b = addr("192.0.2.22", 443);
    learn("a.order.test", (struct sockaddr *)&at_a);
    learn("b.order.test", (struct sockaddr *)&at_b);
    remote_pair(&a, &a_s, "192.0.2.21");
    remote_pair(&b, &b_s, "192.0.2.22");
    test_peers[u] = at_a;
    CHECK(admit(u, (struct sockaddr *)&test_peers[u]) == 0);
    watch_open(u);
    CHECK(fd_rule(fd_get(a)) == 1 && fd_rule(fd_get(b)) == 0 && fd_rule(fd_get(u)) == 1);

    // b's rule first: nothing is offline, and each goes by its own host's.
    swap_conf("rule b.order.test latency_ms=300\nrule a.order.test latency_ms=1\n");
    picked_up(0, 2);
    CHECK(rule_soon(a, 2) && rule_soon(b, 1) && rule_soon(u, 2));
    int64_t t0 = now_ns();
    CHECK(echoes(a, a_s) && elapsed_ms(t0) < 250);
    t0 = now_ns();
    CHECK(my_send(b, "ping", 4, 0) == 4 && recv(b_s, x, 4, MSG_WAITALL) == 4 && send(b_s, "pong", 4, 0) == 4);
    CHECK(my_recv(b, x, 4, MSG_WAITALL) == 4 && elapsed_ms(t0) >= 290);

    // A rule that is gone shapes nothing.
    swap_conf("rule b.order.test latency_ms=1\n");
    picked_up(0, 1);
    CHECK(rule_soon(a, 0) && rule_soon(b, 1) && rule_soon(u, 0) && echoes(a, a_s));
    close_pair(a, a_s);
    close_pair(b, b_s);
    my_close(u);
    memset(&test_peers[u], 0, sizeof test_peers[u]);
}

static const char *dns_told; // the host the app's own reply was given
static void on_dns(DNSServiceRef ref, uint32_t flags, uint32_t ifi, int32_t err, const char *host, const struct sockaddr *sa, uint32_t ttl, void *ctx) {
    (void)ref, (void)flags, (void)ifi, (void)err, (void)sa, (void)ttl;
    dns_told = host;
    ++*(int *)ctx;
}

/// #5072: an alias's addresses come under the name it leads to; rules name the one the app asked for.
static void test_dns_alias(void) {
    int replies = 0;
    set_conf("offline=1\nrule www.alias.test offline=0\nrule cdn.test latency_ms=1\n");
    struct sockaddr_storage at = addr("192.0.2.31", 443), direct = addr("192.0.2.32", 443), failed = addr("192.0.2.33", 443);
    char asked[] = "www.alias.test";
    dns_ctx_t *c = dns_ask(asked, on_dns, &replies, 0);
    memset(asked, 'x', sizeof asked - 1); // the caller's string needn't outlive its call
    dns_reply(NULL, 0, 0, 0, "e1.cdn.test.", (struct sockaddr *)&at, 60, c);
    CHECK(match_rule((struct sockaddr *)&at) == 1);
    CHECK(replies == 1 && !strcmp(dns_told, "e1.cdn.test.")); // the app is told what it always was
    dns_reply(NULL, 0, 0, -65554, "e1.cdn.test.", (struct sockaddr *)&failed, 60, c); // no such record
    CHECK(match_rule((struct sockaddr *)&failed) == 0 && replies == 2);
    free(c);
    // No name asked for: the answer's is all there is.
    c = dns_ask(NULL, on_dns, &replies, 0);
    dns_reply(NULL, 0, 0, 0, "e2.cdn.test.", (struct sockaddr *)&direct, 60, c);
    CHECK(match_rule((struct sockaddr *)&direct) == 2 && replies == 3);
    free(c);
    CHECK(!dns_ask("www.alias.test", NULL, NULL, 0));
}

/// A child forked while other threads hold the shaper's locks and a socket can still use both.
static void test_fork_while_sweeping(void) {
    int fd = udp_socket(AF_INET);
    pthread_mutex_lock(&g_reload_lock);
    pthread_mutex_lock(&g_lock);
    pthread_mutex_lock(&g_names_lock);
    pthread_mutex_lock(&g_watch_lock);
    atomic_store(&g_fd[fd], FD_SHAPED | FD_HELD);
    pid_t child = fork();
    if (child == 0) {
        int free = !(fd_get(fd) & FD_HELD) && !pthread_mutex_trylock(&g_reload_lock) && !pthread_mutex_trylock(&g_lock) &&
                   !pthread_mutex_trylock(&g_names_lock) && !pthread_mutex_trylock(&g_watch_lock);
        _exit(free ? 0 : 1);
    }
    atomic_store(&g_fd[fd], 0);
    pthread_mutex_unlock(&g_watch_lock);
    pthread_mutex_unlock(&g_names_lock);
    pthread_mutex_unlock(&g_lock);
    pthread_mutex_unlock(&g_reload_lock);
    int status = -1;
    CHECK(child > 0 && waitpid(child, &status, 0) == child && status == 0);
    close(fd);
}

/// Closing a stream while the sweep looks at it: whatever takes its number next is left alone.
static void *sweeper(void *arg) {
    while (!atomic_load(&stop)) sweep();
    return arg;
}

static void test_close_while_sweeping(void) {
    swap_conf("offline=1\n");
    picked_up(1, 0);
    test_peername_ns = 200000; // the sweep is between looking and shutting down most of the time
    atomic_store(&stop, 0);
    pthread_t t;
    pthread_create(&t, NULL, sweeper, NULL);
    int reused = 0;
    for (int i = 0; i < 200; i++) {
        int c, s, c2, s2, sp[2];
        tcp_pair(&c, &s);
        tcp_pair(&c2, &s2);
        atomic_store(&g_fd[c2], 0);
        test_peers[c] = addr("198.51.100.7", 443);
        sleep_ns(100000 + i * 1000);
        // Even rounds close it and open another; odd ones replace it with dup2.
        if (i % 2) {
            CHECK(my_dup2(c2, c) == c);
            memset(&test_peers[c], 0, sizeof test_peers[c]);
            sp[0] = c, sp[1] = s2;
        } else {
            my_close(c);
            memset(&test_peers[c], 0, sizeof test_peers[c]);
            CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, sp) == 0);
        }
        reused += sp[0] == c;
        sleep_ns(400000);
        char b[4];
        CHECK(send(sp[1], "ok", 2, 0) == 2 && my_read(sp[0], b, 2) == 2 && fd_get(sp[0]) == 0);
        if (!(i % 2)) my_close(sp[0]), my_close(sp[1]);
        else my_close(c);
        my_close(c2), my_close(s), my_close(s2);
    }
    CHECK(reused >= 100);
    atomic_store(&stop, 1);
    pthread_join(t, NULL);
    test_peername_ns = 0;
}

// ---- concurrency ----

static void *publisher(void *arg) {
    (void)arg;
    profile_t a = {1, 1, 1, 1, 1, 1, 1}, b = {0, 2, 2, 2, 2, 2, 2};
    rule_t rule = {.set_latency = 1, .latency_ms = 1};
    for (int i = 0; !atomic_load(&stop); i++) {
        rule.latency_ms = i % 2 ? 1 : 2;
        publish(i % 2 ? &a : &b, &rule, 1);
    }
    return NULL;
}

static void *profile_reader(void *arg) {
    long torn = 0;
    while (!atomic_load(&stop)) {
        for (int rule = 0; rule <= 1; rule++) {
            profile_t p = effective(rule);
            long v = p.latency_ms; // every field of one publish carries the same value
            if (p.down_bps != v || p.up_bps != v || p.loss_pct != v || p.port_base != v || p.port_count != v ||
                p.offline != (v == 1))
                torn++;
        }
    }
    *(long *)arg = torn;
    return NULL;
}

static void test_latch(void) {
    atomic_store(&g_next_check, INT64_MAX); // no file reloads: only the publisher writes
    atomic_store(&stop, 0);
    pthread_t w, r[3];
    long torn[3] = {0};
    pthread_create(&w, NULL, publisher, NULL);
    for (int i = 0; i < 3; i++) pthread_create(&r[i], NULL, profile_reader, &torn[i]);
    struct timespec ts = {0, 100000000};
    nanosleep(&ts, NULL);
    atomic_store(&stop, 1);
    pthread_join(w, NULL);
    for (int i = 0; i < 3; i++) {
        pthread_join(r[i], NULL);
        CHECK(torn[i] == 0);
    }
    set_conf("");
}

static void *dst_hammer(void *arg) {
    long id = (long)arg, wrong = 0;
    for (unsigned i = 0; !atomic_load(&stop); i++) {
        uint32_t key[5] = {AF_INET6, i % 7, (uint32_t)id, i % 7, 0};
        int want = (int)(i % 7 + (unsigned)id * 10); // each key's rule is a function of the key
        if (i % 3 == 0) dst_store(5, key, 1, want);
        int got = dst_lookup(5, key, 1);
        if (got != -1 && got != want) wrong++;
    }
    return (void *)wrong;
}

static void test_dst_concurrency(void) {
    atomic_store(&stop, 0);
    pthread_t t[4];
    for (long i = 0; i < 4; i++) pthread_create(&t[i], NULL, dst_hammer, (void *)i);
    struct timespec ts = {0, 100000000};
    nanosleep(&ts, NULL);
    atomic_store(&stop, 1);
    for (int i = 0; i < 4; i++) {
        void *wrong;
        pthread_join(t[i], &wrong);
        CHECK(wrong == NULL);
    }
}

// ---- benchmarks ----

static double bench_ns(const char *label, long iters, void (*body)(void)) {
    for (long i = 0; i < iters / 10; i++) body(); // warm up
    int64_t t0 = now_ns();
    for (long i = 0; i < iters; i++) body();
    double ns = (double)(now_ns() - t0) / (double)iters;
    printf("%-58s %9.1f ns\n", label, ns);
    return ns;
}

static int b_sp[2], b_tcp, b_udp;
static struct sockaddr_storage b_to;
static char b_buf[64];
static void b_raw_send_recv(void) { send(b_sp[0], b_buf, 64, 0), recv(b_sp[1], b_buf, 64, 0); }
static void b_my_send_recv(void) { my_send(b_sp[0], b_buf, 64, 0), my_recv(b_sp[1], b_buf, 64, 0); }
static void b_raw_write_read(void) {
    if (write(b_sp[0], b_buf, 64) == 64) (void)!read(b_sp[1], b_buf, 64);
}
static void b_my_write_read(void) { my_write(b_sp[0], b_buf, 64), my_read(b_sp[1], b_buf, 64); }
static void b_getsockopt(void) { (void)sock_type(b_sp[0]); }
// The shaper's own work around an unshaped socket's send (what my_send adds besides the syscall).
static void b_unshaped_gate(void) { (void)send_gate(b_sp[0], NULL, b_buf, 64), pace(b_sp[0], 64, 1); }
static void b_effective(void) { (void)effective(1); }
static void b_gate_shaped_tcp(void) { (void)send_gate(b_tcp, NULL, b_buf, 64), pace(b_tcp, 64, 1), pace(b_tcp, 64, 0); }
static void b_gate_udp_to(void) { (void)send_gate(b_udp, (struct sockaddr *)&b_to, b_buf, 64); }
static void b_match(void) { (void)match_rule((struct sockaddr *)&b_to); }

static void bench(void) {
    printf("netshape hot paths (64-byte messages; host %s)\n", __VERSION__);
    set_conf("");
    CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, b_sp) == 0);
    long n = 400000;
    double raw = bench_ns("unshaped send+recv: raw syscalls", n, b_raw_send_recv);
    double mine = bench_ns("unshaped send+recv: through the shaper", n, b_my_send_recv);
    printf("%-58s %9.1f ns\n", "  shaper overhead per send+recv pair", mine - raw);
    raw = bench_ns("unshaped write+read: raw syscalls", n, b_raw_write_read);
    mine = bench_ns("unshaped write+read: through the shaper", n, b_my_write_read);
    printf("%-58s %9.1f ns\n", "  shaper overhead per write+read pair", mine - raw);
    bench_ns("unshaped socket: send gate + pace, no syscall", 4 * n, b_unshaped_gate);
    bench_ns("getsockopt(SO_TYPE) (what each send used to pay)", n, b_getsockopt);

    // Shaped paths without the syscalls: a shaped TCP socket's send gate and pacing (no limits set),
    // and a UDP send to a remote destination under 8 CIDR/name rules.
    set_conf("rule 10.0.0.0/8 latency_ms=1\nrule 2001:db8::/32 latency_ms=1\nrule a.test latency_ms=1\nrule b.test latency_ms=1\n"
             "rule 172.16.0.0/12 latency_ms=1\nrule c.test latency_ms=1\nrule 192.168.0.0/16 latency_ms=1\nrule d.test latency_ms=1\n");
    b_tcp = my_socket(AF_INET, SOCK_STREAM, 0);
    atomic_store(&g_fd[b_tcp], FD_SHAPED | FD_TYPED | FD_SEEN);
    b_udp = udp_socket(AF_INET);
    b_to = addr("198.51.100.7", 53);
    for (int i = 0; i < 64; i++) {
        char name[32];
        snprintf(name, sizeof name, "host%d.example", i);
        struct sockaddr_storage a = addr("192.0.2.1", 0);
        ((struct sockaddr_in *)&a)->sin_addr.s_addr = htonl(0xc0000200u + (unsigned)i);
        learn(name, (struct sockaddr *)&a);
    }
    atomic_store(&g_next_check, now_ns() + 3600LL * 1000000000);
    n = 2000000;
    bench_ns("effective(rule)", n, b_effective);
    bench_ns("shaped TCP: send gate + pace(send) + pace(recv)", n, b_gate_shaped_tcp);
    bench_ns("UDP sendto remote, 8 rules: gate (cached match)", n, b_gate_udp_to);
    bench_ns("UDP sendto remote, 8 rules: match_rule (uncached)", n / 4, b_match);
    my_close(b_tcp);
    my_close(b_udp);
    my_close(b_sp[0]);
    my_close(b_sp[1]);
}

/// Prints the effective profile for each host: `offline latency_ms down_bps up_bps loss_pct`.
static int print_effective(const char *path, char **hosts, int n) {
    setenv("SIMEE_NETSHAPE", path, 1);
    for (int i = 0; i < n; i++) {
        struct sockaddr_storage ss = addr(hosts[i], 443);
        int rule = ss.ss_family ? match_rule((struct sockaddr *)&ss) : match_rule_name(hosts[i]);
        profile_t p = effective(rule);
        printf("%s %d %d %ld %ld %d\n", hosts[i], p.offline, p.latency_ms, p.down_bps, p.up_bps, p.loss_pct);
    }
    return 0;
}

int main(int argc, char **argv) {
    if (argc >= 3 && !strcmp(argv[1], "effective")) return print_effective(argv[2], argv + 3, argc - 3);
    const char *tmp = getenv("TMPDIR");
    snprintf(conf_path, sizeof conf_path, "%s/netshape-test-%d.conf", tmp && *tmp ? tmp : "/tmp", getpid());
    setenv("SIMEE_NETSHAPE", conf_path, 1);
    pthread_atfork(NULL, NULL, after_fork); // what the injected build's constructor does
    atomic_store(&g_ready, 1);
    if (argc >= 2 && !strcmp(argv[1], "bench")) {
        bench();
    } else {
        test_parse();
        test_reload_and_effective();
        test_same_mtime();
        test_no_descriptor_left();
        test_file_comes_back();
        test_fail();
        test_app();
    test_web_app();
        test_match();
        test_dns_alias();
        test_fd_state();
        test_datagram_gate_and_cache();
        test_unshaped_paths();
        test_not_ready();
        test_bucket();
        test_tcp_pacing();
        test_inspect_first();
        test_udp_delay();
        test_latch();
        test_dst_concurrency();
        test_fork_while_sweeping();
        // Last: they leave the shaper's own thread running, which reads the profile when it likes.
        test_offline_cuts_open_streams();
        test_path();
        test_open_streams_follow_their_rule();
        test_close_while_sweeping();
    }
    unlink(conf_path);
    if (failures) fprintf(stderr, "%d check(s) failed\n", failures);
    else printf("netshape core: all checks passed\n");
    return failures != 0;
}
