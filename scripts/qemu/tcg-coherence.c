// Stale translations: does the guest ever run or read what a mapping used to hold? A patch to
// TCG's soft TLB, jump cache, block lookup or page walk that forgets an invalidation gives wrong
// answers here (docs/research/tcg-performance.md).
//
//   gcc -O2 -static -o tcg-coherence tcg-coherence.c -lpthread
//   tcg-coherence [seconds per test, default 3] [test ...]
//
// Prints "<test> rounds <n> bad <n>" a line; exits 1 if any `bad` is not 0. The tests:
//   remap   another file page mapped over an address: its code and data, on this thread and another
//   smc     code rewritten in place, then run on this thread and another
//   alias   code rewritten through a second mapping of its page
//   protect mprotect: a page made read-only or no-exec must fault, and work again after
//   cow     fork: a child's writes to code and data stay its own
//   huge    a 2 MiB page dropped and filled again: every 4 KiB page of it runs its new code
//   switch  processes with other code and data at the same address, taking turns
//   tsc     the time stamp counter never runs back, from one thread to another
#define _GNU_SOURCE
#include <pthread.h>
#include <sched.h>
#include <setjmp.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define PAGE 4096
#define HUGE (2u << 20)
#define RWX (PROT_READ | PROT_WRITE | PROT_EXEC)
#define OK(p) ((p) == MAP_FAILED ? (perror("mmap"), exit(2)) : (void)0)

static double seconds = 3;
static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}
static void serialize(void) {
    unsigned a = 0, b, c = 0, d;
    __asm__ volatile("cpuid" : "+a"(a), "=b"(b), "+c"(c), "=d"(d));
}
// mov eax, value; ret, at offset 64; the data word at offset 0 holds the same value.
static void fill(volatile uint8_t *page, uint32_t v) {
    *(volatile uint32_t *)page = v;
    page[64] = 0xb8;
    for (int i = 0; i < 4; i++) page[65 + i] = v >> (8 * i);
    page[69] = 0xc3;
}
static uint32_t run(volatile uint8_t *page) {
    serialize();
    return ((uint32_t(*)(void))(uintptr_t)(page + 64))();
}
static int wrong(volatile uint8_t *page, uint32_t v) { return (run(page) != v) + (*(volatile uint32_t *)page != v); }

// A second thread, usually on another vCPU, that checks a page when asked: what a TLB shootdown must reach.
static struct {
    _Atomic uint32_t ask, done;
    volatile uint8_t *page;
    uint32_t value;
    _Atomic uint64_t bad;
} peer;
static void *peer_main(void *arg) {
    (void)arg;
    for (uint32_t seen = 0;;) {
        uint32_t a = atomic_load(&peer.ask);
        if (a == seen) {
            sched_yield();
            continue;
        }
        seen = a;
        atomic_fetch_add(&peer.bad, wrong(peer.page, peer.value));
        atomic_store(&peer.done, a);
    }
    return NULL;
}
static uint64_t both(volatile uint8_t *page, uint32_t v) {
    uint64_t before = atomic_load(&peer.bad);
    peer.page = page, peer.value = v;
    uint32_t a = atomic_fetch_add(&peer.ask, 1) + 1;
    uint64_t bad = wrong(page, v);
    while (atomic_load(&peer.done) != a) sched_yield();
    return bad + atomic_load(&peer.bad) - before;
}

static uint64_t t_remap(uint64_t *rounds) {
    enum { N = 16 };
    int fd = memfd_create("coherence", 0);
    if (fd < 0 || ftruncate(fd, N * PAGE)) exit(2);
    uint8_t *all = mmap(NULL, N * PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    OK(all);
    for (int i = 0; i < N; i++) fill(all + i * PAGE, 1000 + i);
    uint8_t *at = mmap(NULL, PAGE, PROT_READ | PROT_EXEC, MAP_SHARED, fd, 0);
    OK(at);
    uint64_t bad = 0;
    for (double end = now() + seconds; now() < end;)
        for (int i = 0; i < 64; i++, ++*rounds) {
            int k = (i * 5) % N;
            OK(mmap(at, PAGE, PROT_READ | PROT_EXEC, MAP_SHARED | MAP_FIXED, fd, k * PAGE));
            bad += both(at, 1000 + k);
        }
    return bad;
}
static uint64_t t_smc(uint64_t *rounds) {
    uint8_t *p = mmap(NULL, PAGE, RWX, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    OK(p);
    uint64_t bad = 0;
    for (double end = now() + seconds; now() < end;)
        for (int i = 0; i < 64; i++, ++*rounds) {
            fill(p, *rounds);
            bad += both(p, *rounds);
        }
    return bad;
}
static uint64_t t_alias(uint64_t *rounds) {
    int fd = memfd_create("alias", 0);
    if (fd < 0 || ftruncate(fd, PAGE)) exit(2);
    uint8_t *w = mmap(NULL, PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    uint8_t *x = mmap(NULL, PAGE, PROT_READ | PROT_EXEC, MAP_SHARED, fd, 0);
    OK(w);
    OK(x);
    uint64_t bad = 0;
    for (double end = now() + seconds; now() < end;)
        for (int i = 0; i < 64; i++, ++*rounds) {
            fill(w, *rounds);
            bad += both(x, *rounds);
        }
    return bad;
}

static sigjmp_buf env;
static void on_fault(int s) { siglongjmp(env, s); }
static int faults(int what, volatile uint8_t *p) {
    if (sigsetjmp(env, 1)) return 1;
    if (what == 0) p[128] = 1;
    if (what == 1) run(p);
    if (what == 2) (void)*p;
    return 0;
}
static uint64_t t_protect(uint64_t *rounds) {
    signal(SIGSEGV, on_fault);
    uint8_t *p = mmap(NULL, PAGE, RWX, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    OK(p);
    uint64_t bad = 0;
    for (double end = now() + seconds; now() < end;)
        for (int i = 0; i < 16; i++, ++*rounds) {
            fill(p, i);
            bad += both(p, i);
            if (mprotect(p, PAGE, PROT_READ | PROT_EXEC)) exit(2);
            bad += !faults(0, p) + faults(1, p);
            if (mprotect(p, PAGE, PROT_READ | PROT_WRITE)) exit(2);
            bad += !faults(1, p) + faults(0, p);
            if (mprotect(p, PAGE, PROT_NONE)) exit(2);
            bad += !faults(2, p);
            if (mprotect(p, PAGE, RWX)) exit(2);
        }
    signal(SIGSEGV, SIG_DFL);
    return bad;
}
static uint64_t t_cow(uint64_t *rounds) {
    enum { N = 32 };
    uint8_t *p = mmap(NULL, N * PAGE, RWX, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    OK(p);
    uint64_t bad = 0;
    for (double end = now() + seconds; now() < end; ++*rounds) {
        uint32_t v = *rounds * 100;
        for (int i = 0; i < N; i++) fill(p + i * PAGE, v + i), bad += wrong(p + i * PAGE, v + i);
        pid_t c = fork();
        if (c < 0) exit(2);
        if (c == 0) {
            int b = 0;
            for (int i = 0; i < N; i++) b += wrong(p + i * PAGE, v + i);
            for (int i = 0; i < N; i += 2) fill(p + i * PAGE, v + i + 50);
            for (int i = 0; i < N; i++) b += wrong(p + i * PAGE, v + i + (i % 2 ? 0 : 50));
            _exit(b != 0);
        }
        for (int i = 1; i < N; i += 2) fill(p + i * PAGE, v + i + 70);
        int st;
        waitpid(c, &st, 0);
        bad += st != 0;
        for (int i = 0; i < N; i++) bad += wrong(p + i * PAGE, v + i + (i % 2 ? 70 : 0));
    }
    return bad;
}
// Whether the 2 MiB at `p` is one huge page now.
static int is_huge(const uint8_t *p) {
    FILE *f = fopen("/proc/self/smaps", "r");
    char line[512];
    unsigned long lo, hi, kb;
    int in = 0, huge = 0;
    while (f && fgets(line, sizeof line, f)) {
        if (sscanf(line, "%lx-%lx ", &lo, &hi) == 2) in = lo <= (uintptr_t)p && (uintptr_t)p < hi;
        if (in && sscanf(line, "AnonHugePages: %lu", &kb) == 1) huge = kb >= HUGE / 1024;
    }
    if (f) fclose(f);
    return huge;
}
// The kernel drops a huge page with one INVLPG. A child keeps the old page alive: freed, it would
// come straight back and be written, which throws its blocks away whatever the INVLPG did.
// N pages, because more would push each other's blocks out of the jump cache before the check.
static uint64_t t_huge(uint64_t *rounds) {
    enum { N = 48 };
    uint8_t *m = mmap(NULL, 2 * HUGE, RWX, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    OK(m);
    uint8_t *p = (uint8_t *)(((uintptr_t)m + HUGE - 1) & ~(uintptr_t)(HUGE - 1));
    madvise(p, HUGE, MADV_HUGEPAGE);
    uint64_t bad = 0;
    for (double end = now() + seconds; now() < end; ++*rounds) {
        uint32_t v = (*rounds + 1) * 1000;
        for (int i = 0; i < N; i++) fill(p + i * PAGE, v + i);
        if (!*rounds) printf("huge: %s\n", is_huge(p) ? "a 2 MiB page" : "no 2 MiB page, so this checks small pages only");
        fflush(stdout);
        pid_t c = fork();
        if (c < 0) exit(2);
        if (!c)
            for (;;) pause();
        for (int k = 0; k < 2; k++)
            for (int i = 0; i < N; i++) bad += wrong(p + i * PAGE, v + i);
        if (madvise(p, HUGE, MADV_DONTNEED)) exit(2);
        for (int i = 0; i < N; i++) fill(p + i * PAGE, v + 500 + i);
        for (int i = 0; i < N; i++) bad += wrong(p + i * PAGE, v + 500 + i);
        bad += both(p + 7 * PAGE, v + 507);
        kill(c, SIGKILL);
        waitpid(c, NULL, 0);
        if (madvise(p, HUGE, MADV_DONTNEED)) exit(2);
    }
    return bad;
}
static uint64_t t_switch(uint64_t *rounds) {
    enum { P = 12, N = 8 };
    uint8_t *p = mmap(NULL, N * PAGE, RWX, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    uint64_t *shared = mmap(NULL, PAGE, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    OK(p);
    OK(shared);
    double end = now() + seconds;
    pid_t c[P];
    for (int k = 0; k < P; k++) {
        c[k] = fork();
        if (c[k] < 0) exit(2);
        if (c[k]) continue;
        uint64_t b = 0, n = 0;
        for (uint32_t v = (k + 1) * 1000000; now() < end; v += 100, n++) {
            for (int i = 0; i < N; i++) fill(p + i * PAGE, v + i);
            for (int j = 0; j < 4; j++) {
                sched_yield();
                for (int i = 0; i < N; i++) b += wrong(p + i * PAGE, v + i);
            }
        }
        __atomic_fetch_add(&shared[0], b, __ATOMIC_SEQ_CST);
        __atomic_fetch_add(&shared[1], n, __ATOMIC_SEQ_CST);
        _exit(0);
    }
    uint64_t died = 0;
    for (int k = 0; k < P; k++) {
        int st;
        waitpid(c[k], &st, 0);
        died += st != 0;
    }
    *rounds = shared[1];
    return shared[0] + died;
}

// Each thread publishes its last reading, so whoever reads the counter after seeing it must read no less.
static _Atomic uint64_t tsc_last, tsc_bad, tsc_rounds;
static double tsc_end;
static uint64_t tsc(void) {
    uint32_t lo, hi;
    __asm__ volatile("mfence; lfence; rdtsc; lfence" : "=a"(lo), "=d"(hi)::"memory");
    return (uint64_t)hi << 32 | lo;
}
static void *tsc_main(void *arg) {
    (void)arg;
    uint64_t n = 0, bad = 0;
    while (now() < tsc_end)
        for (int i = 0; i < 256; i++, n++) {
            uint64_t seen = atomic_load(&tsc_last), t = tsc();
            bad += t < seen;
            while (seen < t && !atomic_compare_exchange_weak(&tsc_last, &seen, t)) {
            }
        }
    atomic_fetch_add(&tsc_bad, bad);
    atomic_fetch_add(&tsc_rounds, n);
    return NULL;
}
static uint64_t t_tsc(uint64_t *rounds) {
    enum { T = 4 };
    pthread_t t[T];
    tsc_end = now() + seconds;
    for (int i = 0; i < T; i++)
        if (pthread_create(&t[i], NULL, tsc_main, NULL)) exit(2);
    for (int i = 0; i < T; i++) pthread_join(t[i], NULL);
    *rounds = tsc_rounds;
    return tsc_bad;
}

int main(int argc, char **argv) {
    static const struct {
        const char *name;
        uint64_t (*run)(uint64_t *);
    } tests[] = {{"remap", t_remap}, {"smc", t_smc}, {"alias", t_alias}, {"protect", t_protect}, {"cow", t_cow}, {"huge", t_huge}, {"switch", t_switch}, {"tsc", t_tsc}};
    if (argc > 1) seconds = atof(argv[1]);
    pthread_t t;
    if (pthread_create(&t, NULL, peer_main, NULL)) return 2;
    int failed = 0;
    for (unsigned i = 0; i < sizeof tests / sizeof *tests; i++) {
        int want = argc <= 2;
        for (int a = 2; a < argc; a++) want |= !strcmp(argv[a], tests[i].name);
        if (!want) continue;
        uint64_t rounds = 0, bad = tests[i].run(&rounds);
        printf("%s rounds %llu bad %llu\n", tests[i].name, (unsigned long long)rounds, (unsigned long long)bad);
        fflush(stdout);
        failed |= bad != 0 || rounds == 0;
    }
    return failed;
}
