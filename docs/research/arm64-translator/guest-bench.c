/* What guest user code costs on simee's own arm64 CPU, interpreted and natively (#6234,
 * scripts/soft-arm-bench.sh). Static; it runs as a guest's /init, and on a host as an ordinary
 * program, for the same work's time there.
 *
 *   SCALE=<n>         the CPU phase's work, in units of the same size
 *   CALLS=<n>         how many system calls the system call phase makes
 *   FAULT_ROUNDS=<n>  how many times the fault phase touches its 8,192 pages
 *   ONLY=trap         the system call and first touch phases alone (scripts/bench/arm64-trap.sh)
 */
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

static void say(const char *what, const char *which) {
    printf("BENCH %s %s\n", what, which);
    fflush(stdout);
    /* The host reads its own counters when it sees the line. */
    usleep(200000);
}

/* One unit: a generator's walk over 1 MiB, read, mixed and written back. */
static uint64_t unit(uint64_t *table, uint64_t x) {
    for (int i = 0; i < 2000000; i++) {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        uint64_t *slot = &table[x & 0x1ffff];
        x += *slot * 0x9e3779b97f4a7c15ull;
        *slot = x;
    }
    return x;
}

static void result(const char *name, double value, const char *unit_name) {
    printf("RESULT %s %.3f %s\n", name, value, unit_name);
    fflush(stdout);
}

static void cpu(int scale) {
    uint64_t *table = calloc(0x20000, 8), x = 1;
    x = unit(table, x);
    say("begin", "cpu");
    double start = now();
    for (int i = 0; i < scale; i++)
        x = unit(table, x);
    double took = now() - start;
    say("end", "cpu");
    result("cpu_ms_a_unit", took / scale * 1e3, "ms");
    if (x == 42)
        puts("unlikely");
    free(table);
}

static void calls(int n) {
    say("begin", "syscall");
    double start = now();
    for (int i = 0; i < n; i++)
        syscall(SYS_getpid);
    double took = now() - start;
    say("end", "syscall");
    result("syscall_us", took / n * 1e6, "us");
}

static void faults(int rounds) {
    size_t len = 32 << 20, page = 4096;
    say("begin", "fault");
    double start = now();
    for (int r = 0; r < rounds; r++) {
        volatile char *at = mmap(NULL, len, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        for (size_t i = 0; i < len; i += page)
            at[i] = 1;
        munmap((void *)at, len);
    }
    double took = now() - start;
    say("end", "fault");
    result("fault_us_a_page", took / rounds / (len / page) * 1e6, "us");
}

static void protects(int n) {
    volatile char *at = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    double start = now();
    for (int i = 0; i < n; i++) {
        mprotect((void *)at, 4096, PROT_READ);
        mprotect((void *)at, 4096, PROT_READ | PROT_WRITE);
        at[0] = 1;
    }
    result("mprotect_pair_and_write_us", (now() - start) / n * 1e6, "us");
}

static void forks(int n) {
    double start = now();
    for (int i = 0; i < n; i++) {
        pid_t child = fork();
        if (child == 0)
            _exit(0);
        waitpid(child, NULL, 0);
    }
    result("fork_exit_wait_ms", (now() - start) / n * 1e3, "ms");
}

static void switches(int n) {
    int there[2], back[2];
    char byte = 0;
    if (pipe(there) || pipe(back))
        return;
    pid_t child = fork();
    if (child == 0) {
        for (int i = 0; i < n; i++)
            if (read(there[0], &byte, 1) != 1 || write(back[1], &byte, 1) != 1)
                break;
        _exit(0);
    }
    double start = now();
    for (int i = 0; i < n; i++)
        if (write(there[1], &byte, 1) != 1 || read(back[0], &byte, 1) != 1)
            break;
    result("pipe_round_trip_us", (now() - start) / n * 1e6, "us");
    waitpid(child, NULL, 0);
}

static int number(const char *name, int otherwise) {
    const char *value = getenv(name);
    return value ? atoi(value) : otherwise;
}

static void idle(int seconds) {
    say("begin", "idle");
    sleep(seconds);
    say("end", "idle");
}

int main(void) {
    int init = getpid() == 1;
    if (init) {
        mount("devtmpfs", "/dev", "devtmpfs", 0, NULL);
        int console = open("/dev/console", O_RDWR);
        if (console >= 0) {
            dup2(console, 0);
            dup2(console, 1);
            dup2(console, 2);
        }
    }
    const char *only = getenv("ONLY");
    int trap = only && !strcmp(only, "trap");
    if (!trap)
        cpu(number("SCALE", 20));
    calls(number("CALLS", 20000));
    faults(number("FAULT_ROUNDS", 2));
    if (!trap) {
        protects(2000);
        forks(20);
        switches(2000);
        idle(10);
    }
    puts("BENCH done all");
    fflush(stdout);
    if (init) {
        sync();
        reboot(RB_POWER_OFF);
    }
    return 0;
}
