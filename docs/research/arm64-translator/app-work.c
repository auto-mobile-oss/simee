/* Work for after a boot on simee's own arm64 CPU (#6235, scripts/soft-arm-apps.sh): each phase prints
 * `CHECK <name> <hex>`, which depends only on the instructions being executed right, and
 * `TIME <name> <seconds>`. The same static binary runs on the host for the values to compare with.
 *
 *   app-work <phase>   int, fp, simd, mem, atomics, smc, faults, syscalls
 */
#define _GNU_SOURCE
#include <arm_acle.h>
#include <arm_neon.h>
#include <fenv.h>
#include <math.h>
#include <pthread.h>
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

#define THREADS 4

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

static uint64_t mix(uint64_t h, uint64_t v) {
    h ^= v;
    h *= 0x100000001b3ull;
    return (h << 29) | (h >> 35);
}

static uint64_t next(uint64_t *x) {
    *x ^= *x << 13;
    *x ^= *x >> 7;
    *x ^= *x << 17;
    return *x;
}

static uint64_t bits(double d) {
    uint64_t u;
    memcpy(&u, &d, 8);
    return u;
}

static void die(const char *what) {
    perror(what);
    exit(2);
}

static void *map(size_t len, int prot) {
    void *p = mmap(NULL, len, prot, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (p == MAP_FAILED)
        die("mmap");
    return p;
}

/* Integer work: multiplies, both divides, bit counting and reversing, flags and conditional selects. */
static uint64_t work_int(void) {
    static uint64_t table[1 << 14];
    uint64_t x = 1, h = 0;
    for (int i = 0; i < 30000000; i++) {
        uint64_t v = next(&x), d = (v >> 40) | 1;
        h = mix(h, v / d);
        h = mix(h, (uint64_t)((int64_t)v / (int64_t)d));
        h = mix(h, (uint64_t)(((unsigned __int128)v * h) >> 64));
        h += __builtin_clzll(v | 1) + __builtin_ctzll(h | 1) + __builtin_bswap64(v) + __rbitll(v);
        uint64_t *slot = &table[v & 0x3fff];
        h += (int64_t)v < (int64_t)*slot ? *slot : ~v;
        *slot = h;
    }
    return h;
}

/* Scalar floating point: the four operations, roots, fused multiply-add, conversions, subnormals, NaN and the four
 * rounding modes. */
static uint64_t work_fp(void) {
    uint64_t x = 7, h = 0;
    static const int modes[] = {FE_TONEAREST, FE_UPWARD, FE_DOWNWARD, FE_TOWARDZERO};
    for (int m = 0; m < 4; m++) {
        fesetround(modes[m]);
        volatile double acc = 1.0;
        volatile float f = 1.0f;
        for (int i = 0; i < 1000000; i++) {
            uint64_t v = next(&x);
            double a = (double)(int64_t)v / 1e9, b = (double)(v >> 32) + 0.5;
            acc = fma(acc, 0.999999, a / b);
            double r = sqrt(fabs(a)) + a * b - b / (fabs(a) + 1.0);
            f = f * 1.0000001f + (float)r / 3.0f;
            h = mix(h, bits(r));
            h = mix(h, bits(acc));
            h = mix(h, bits((double)f));
            h = mix(h, (uint64_t)llrint(r / 1e3));
            h = mix(h, bits(rint(b / 7.0) + floor(a) + ceil(b) + trunc(a / 3.0) + round(a)));
            volatile double tiny = 4.9e-324 * (double)(v & 1023);
            h = mix(h, bits(tiny / 2.0));
        }
    }
    fesetround(FE_TONEAREST);
    volatile double zero = 0.0, inf = 1.0 / zero, nan = zero / zero;
    h = mix(h, bits(inf - inf) ^ bits(nan + 1.0) ^ bits(fmin(nan, 2.0)) ^ (uint64_t)(int64_t)inf);
    return h;
}

/* Advanced SIMD, CRC32, AES and SHA-256 instructions. */
__attribute__((target("+crc+crypto"))) static uint64_t work_simd(void) {
    uint64_t x = 3, h = 0;
    uint8x16_t a = vdupq_n_u8(1), b = vdupq_n_u8(0x5a);
    uint32x4_t acc = vdupq_n_u32(0), s0 = vdupq_n_u32(0x6a09e667), s1 = vdupq_n_u32(0xbb67ae85);
    float32x4_t f = vdupq_n_f32(1.0f);
    float64x2_t d = vdupq_n_f64(1.0);
    for (int i = 0; i < 9000000; i++) {
        uint64_t v = next(&x);
        uint8x16_t n = vreinterpretq_u8_u64(vcombine_u64(vcreate_u64(v), vcreate_u64(~v * 3)));
        a = vaddq_u8(a, n);
        b = veorq_u8(vqaddq_u8(b, a), vqsubq_u8(n, b));
        a = vqtbl1q_u8(a, vandq_u8(n, vdupq_n_u8(15)));
        a = vaddq_u8(a, vreinterpretq_u8_s16(vqdmulhq_s16(vreinterpretq_s16_u8(n), vreinterpretq_s16_u8(b))));
        a = vaddq_u8(a, vcombine_u8(vqmovn_u16(vreinterpretq_u16_u8(n)), vrshrn_n_u16(vreinterpretq_u16_u8(b), 3)));
        b = vaeseq_u8(b, a);
        b = vaesmcq_u8(b);
        s0 = vsha256hq_u32(s0, s1, vreinterpretq_u32_u8(a));
        s1 = vsha256h2q_u32(s1, s0, vreinterpretq_u32_u8(b));
        acc = vmlaq_u32(acc, vreinterpretq_u32_u8(a), vreinterpretq_u32_u8(b));
        acc = vaddq_u32(acc, vpaddlq_u16(vreinterpretq_u16_u8(vcntq_u8(n))));
        float32x4_t g = vcvtq_f32_s32(vshrq_n_s32(vreinterpretq_s32_u8(n), 8));
        f = vfmaq_f32(vmulq_n_f32(f, 0.5f), g, vrsqrteq_f32(vaddq_f32(vabsq_f32(g), vdupq_n_f32(1.0f))));
        d = vfmaq_f64(vmulq_n_f64(d, 0.25), vcvt_f64_f32(vget_low_f32(f)), vdupq_n_f64(1.5));
        h = mix(h, __crc32cd((uint32_t)h, v) ^ ((uint64_t)__crc32d((uint32_t)v, h) << 32));
        h = mix(h, vaddvq_u32(acc) ^ vaddvq_u32(vreinterpretq_u32_f32(f)) ^ vgetq_lane_u64(vreinterpretq_u64_f64(d), 1));
    }
    h = mix(h, vgetq_lane_u64(vreinterpretq_u64_u32(veorq_u32(s0, s1)), 0));
    return h;
}

/* The C library's copies and fills at every alignment, overlapping ones, and unaligned loads across pages. */
static uint64_t work_mem(void) {
    size_t len = 1 << 20;
    uint8_t *a = map(len + 4096, PROT_READ | PROT_WRITE), *b = map(len + 4096, PROT_READ | PROT_WRITE);
    uint64_t x = 11, h = 0;
    for (size_t i = 0; i < len; i += 8) {
        uint64_t v = next(&x);
        memcpy(a + i, &v, 8);
    }
    for (int i = 0; i < 400000; i++) {
        uint64_t v = next(&x);
        size_t n = v % ((i % 100) ? 600 : 100000), from = (v >> 20) % (len - n), to = (v >> 42) % (len - n);
        memcpy(b + to, a + from, n);
        memmove(a + to, a + from, n);
        if (i % 7 == 0)
            memset(b + from, (int)v, n / 3);
        uint64_t word;
        memcpy(&word, a + ((v % 250) * 4096 + 4093), 8);
        h = mix(h, word ^ (n ? b[to] : 0));
    }
    for (size_t i = 0; i < len; i += 8) {
        uint64_t p, q;
        memcpy(&p, a + i, 8);
        memcpy(&q, b + i, 8);
        h = mix(mix(h, p), q);
    }
    return h;
}

/* Four threads on the same words: exclusives, LSE atomics, a mutex, and a condition variable's queue. */
static _Atomic uint64_t added, exchanged;
static uint64_t under_lock, lse_added;
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t changed = PTHREAD_COND_INITIALIZER;
static uint64_t queued, taken, sum_taken;

__attribute__((target("+lse"))) static void lse_add(uint64_t *at, uint64_t n) {
    uint64_t old;
    __asm__ volatile("ldaddal %2, %0, %1" : "=r"(old), "+Q"(*at) : "r"(n));
}

static void *hammer(void *arg) {
    for (int i = 0; i < 300000; i++) {
        atomic_fetch_add(&added, 1);
        lse_add(&lse_added, 3);
        uint64_t seen = atomic_load(&exchanged);
        while (!atomic_compare_exchange_weak(&exchanged, &seen, seen + 5)) {
        }
        pthread_mutex_lock(&lock);
        under_lock += (uint64_t)(uintptr_t)arg;
        pthread_mutex_unlock(&lock);
    }
    for (int i = 0; i < 2000; i++) {
        pthread_mutex_lock(&lock);
        if ((uintptr_t)arg & 1) {
            queued++;
            pthread_cond_broadcast(&changed);
        } else {
            while (queued == taken)
                pthread_cond_wait(&changed, &lock);
            sum_taken += ++taken;
        }
        pthread_mutex_unlock(&lock);
    }
    return NULL;
}

static uint64_t work_atomics(void) {
    pthread_t t[THREADS];
    for (uintptr_t i = 0; i < THREADS; i++)
        if (pthread_create(&t[i], NULL, hammer, (void *)(i + 1)))
            die("pthread_create");
    for (int i = 0; i < THREADS; i++)
        pthread_join(t[i], NULL);
    return mix(mix(mix(mix(atomic_load(&added), atomic_load(&exchanged)), lse_added), under_lock), sum_taken);
}

/* Code written while it runs, as ART's JIT does: rewritten in place, behind mprotect, and by one thread for others
 * to call. A CPU that runs a stale translation returns the old number. */
typedef uint64_t (*code_fn)(void);

static void emit(uint32_t *at, uint32_t n) {
    at[0] = 0xd2800000u | ((n & 0xffff) << 5); /* movz x0, #n */
    at[1] = 0xd65f03c0u;                       /* ret */
    __builtin___clear_cache((char *)at, (char *)(at + 2));
}

static _Atomic uint32_t published;
static _Atomic uint32_t done_by[THREADS];
static uint32_t *shared_code;
static _Atomic uint64_t stale;

static void *caller(void *arg) {
    uintptr_t me = (uintptr_t)arg;
    for (uint32_t i = 1; i <= 2000; i++) {
        while (atomic_load(&published) < i)
            sched_yield();
        __asm__ volatile("isb");
        if (((code_fn)(void *)(shared_code + 16 * (i % 8)))() != i)
            atomic_fetch_add(&stale, 1);
        atomic_store(&done_by[me], i);
    }
    return NULL;
}

static uint64_t work_smc(void) {
    uint64_t h = 0, wrong = 0;
    uint32_t *code = map(1 << 16, PROT_READ | PROT_WRITE | PROT_EXEC);
    for (uint32_t i = 0; i < 20000; i++) {
        uint32_t *at = code + 1024 * (i % 4) + 2 * (i % 3);
        emit(at, i);
        uint64_t got = ((code_fn)(void *)at)();
        wrong += got != i;
        h = mix(h, got);
    }
    uint32_t *wx = map(4096, PROT_READ | PROT_WRITE);
    for (uint32_t i = 0; i < 3000; i++) {
        if (mprotect(wx, 4096, PROT_READ | PROT_WRITE))
            die("mprotect");
        emit(wx, i);
        if (mprotect(wx, 4096, PROT_READ | PROT_EXEC))
            die("mprotect");
        uint64_t got = ((code_fn)(void *)wx)();
        wrong += got != i;
        h = mix(h, got);
    }
    shared_code = code + 8192;
    pthread_t t[THREADS - 1];
    for (uintptr_t i = 0; i < THREADS - 1; i++)
        if (pthread_create(&t[i], NULL, caller, (void *)i))
            die("pthread_create");
    for (uint32_t i = 1; i <= 2000; i++) {
        emit(shared_code + 16 * (i % 8), i);
        atomic_store(&published, i);
        for (int k = 0; k < THREADS - 1; k++)
            while (atomic_load(&done_by[k]) < i)
                sched_yield();
    }
    for (int i = 0; i < THREADS - 1; i++)
        pthread_join(t[i], NULL);
    if (wrong || atomic_load(&stale))
        printf("WRONG smc: %llu own, %llu other threads'\n", (unsigned long long)wrong,
               (unsigned long long)atomic_load(&stale));
    return mix(mix(h, wrong), atomic_load(&stale));
}

/* Page faults: first touches, and a handler that opens a protected page. */
static uint8_t *guarded;
static volatile uint64_t caught;

static void on_fault(int sig, siginfo_t *info, void *context) {
    (void)sig;
    (void)context;
    caught++;
    if (mprotect((void *)((uintptr_t)info->si_addr & ~4095ull), 4096, PROT_READ | PROT_WRITE))
        _exit(3);
}

static uint64_t work_faults(void) {
    uint64_t h = 0;
    size_t len = 16 << 20;
    for (int r = 0; r < 3; r++) {
        uint8_t *p = map(len, PROT_READ | PROT_WRITE);
        for (size_t i = 0; i < len; i += 4096)
            p[i] = (uint8_t)(i >> 12);
        for (size_t i = 0; i < len; i += 4096)
            h = mix(h, p[i]);
        munmap(p, len);
    }
    struct sigaction sa = {.sa_sigaction = on_fault, .sa_flags = SA_SIGINFO};
    sigaction(SIGSEGV, &sa, NULL);
    guarded = map(1000 * 4096, PROT_NONE);
    for (int i = 0; i < 1000; i++)
        guarded[i * 4096] = (uint8_t)i;
    for (int i = 0; i < 1000; i++)
        h = mix(h, guarded[i * 4096]);
    return mix(h, caught);
}

/* Entries to the kernel: system calls, a pipe between two processes, and fork. */
static uint64_t work_syscalls(void) {
    uint64_t h = 0;
    pid_t self = getpid();
    for (int i = 0; i < 100000; i++)
        h += syscall(SYS_getpid) == self;
    int there[2], back[2];
    if (pipe(there) || pipe(back))
        die("pipe");
    pid_t child = fork();
    if (child < 0)
        die("fork");
    uint32_t v = 0;
    if (child == 0) {
        close(there[1]); /* so that the parent's close ends the read */
        while (read(there[0], &v, 4) == 4) {
            v = v * 3 + 1;
            if (v == 0 || write(back[1], &v, 4) != 4)
                break;
        }
        _exit(0);
    }
    close(there[0]);
    for (uint32_t i = 0; i < 5000; i++) {
        if (write(there[1], &i, 4) != 4 || read(back[0], &v, 4) != 4)
            die("ping");
        h = mix(h, v);
    }
    close(there[1]);
    waitpid(child, NULL, 0);
    for (int i = 0; i < 100; i++) {
        int status = 0;
        pid_t c = fork();
        if (c == 0)
            _exit(i);
        if (c < 0 || waitpid(c, &status, 0) != c)
            die("fork");
        h = mix(h, (uint64_t)WEXITSTATUS(status));
    }
    return h;
}

int main(int argc, char **argv) {
    static const struct {
        const char *name;
        uint64_t (*run)(void);
    } phases[] = {{"int", work_int},           {"fp", work_fp},   {"simd", work_simd},     {"mem", work_mem},
                  {"atomics", work_atomics},   {"smc", work_smc}, {"faults", work_faults}, {"syscalls", work_syscalls}};
    setvbuf(stdout, NULL, _IONBF, 0);
    for (size_t i = 0; argc == 2 && i < sizeof phases / sizeof *phases; i++)
        if (!strcmp(argv[1], phases[i].name)) {
            double start = now();
            uint64_t h = phases[i].run();
            double took = now() - start;
            printf("CHECK %s %016llx\n", phases[i].name, (unsigned long long)h);
            printf("TIME %s %.3f\n", phases[i].name, took);
            return 0;
        }
    fprintf(stderr, "usage: app-work int|fp|simd|mem|atomics|smc|faults|syscalls\n");
    return 1;
}
