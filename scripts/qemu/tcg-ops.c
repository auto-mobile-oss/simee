// What single guest operations cost under QEMU's TCG (docs/research/tcg-performance.md): each line
// isolates one path of the translator, so a QEMU change shows here before it shows in a boot.
//
//   gcc -O2 -static -fno-inline -o tcg-ops tcg-ops.c
//   tcg-ops [milliseconds per operation, default 300]
//
// Prints "<operation> <nanoseconds per operation>", the best of 3 passes each:
//   loop       a register loop: translated code alone, directly chained blocks
//   clock      clock_gettime(CLOCK_MONOTONIC): the guest's clock source
//   syscall    getppid(): kernel entry and exit
//   call-near  indirect calls to 16 functions on one page: the block lookup, jump cache warm
//   call-far   indirect calls to 2048 functions, 256 bytes apart: 128 pages of code
//   call-huge  indirect calls to 16384 functions: far more targets than the jump cache holds
//   load-near  a pointer chase through 16 pages: the soft TLB's inline hit
//   load-far   a pointer chase through 16384 pages (64 MiB): a refill with a page walk
//   copy       memcpy of 64 KiB, per KiB
//   fp         scalar double add and multiply
//   simd       four-lane float multiply and add
//   atomic     an uncontended locked add
//   fault      a first touch of an anonymous page (page fault, TLB fill, and its share of munmap)
#define _GNU_SOURCE
#include <emmintrin.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

static volatile uint64_t sink;

static uint64_t now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000000000ull + t.tv_nsec;
}

typedef uint64_t (*fn)(uint64_t);

// Functions of `add rdi, imm32; mov rax, rdi; ret`, `stride` bytes apart, in one mapping.
static fn *make_functions(size_t n, size_t stride) {
    uint8_t *code = mmap(NULL, n * stride, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    fn *table = malloc(n * sizeof *table);
    if (code == MAP_FAILED || !table) exit(1);
    for (size_t i = 0; i < n; i++) {
        uint8_t *p = code + i * stride;
        uint32_t imm = i;
        memcpy(p, "\x48\x81\xc7", 3);
        memcpy(p + 3, &imm, 4);
        memcpy(p + 7, "\x48\x89\xf8\xc3", 4);
        table[i] = (fn)p;
    }
    if (mprotect(code, n * stride, PROT_READ | PROT_EXEC)) exit(1);
    // A fixed shuffle: the order of the calls is not the order of the code.
    uint64_t r = 88172645463325252ull;
    for (size_t i = n - 1; i > 0; i--) {
        r ^= r << 13, r ^= r >> 7, r ^= r << 17;
        size_t j = r % (i + 1);
        fn t = table[i];
        table[i] = table[j], table[j] = t;
    }
    return table;
}

static void **make_chain(size_t pages) {
    char *m = mmap(NULL, pages * 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    size_t *order = malloc(pages * sizeof *order);
    if (m == MAP_FAILED || !order) exit(1);
    madvise(m, pages * 4096, MADV_NOHUGEPAGE);
    for (size_t i = 0; i < pages; i++) order[i] = i;
    uint64_t r = 88172645463325252ull;
    for (size_t i = pages - 1; i > 0; i--) {
        r ^= r << 13, r ^= r >> 7, r ^= r << 17;
        size_t j = r % (i + 1), t = order[i];
        order[i] = order[j], order[j] = t;
    }
#define AT(i) (m + order[i] * 4096 + (order[i] * 64) % 4096)
    for (size_t i = 0; i < pages; i++) *(void **)AT(i) = AT((i + 1) % pages);
    void **first = (void **)AT(0);
    free(order);
    return first;
}

static uint64_t op_loop(uint64_t n, void *p) {
    (void)p;
    uint64_t x = n;
    for (uint64_t i = 0; i < n; i++) __asm__ volatile("lea 7(%0,%0,2), %0" : "+r"(x));
    return x;
}
static uint64_t op_clock(uint64_t n, void *p) {
    (void)p;
    uint64_t x = 0;
    for (uint64_t i = 0; i < n; i++) x += now();
    return x;
}
static uint64_t op_syscall(uint64_t n, void *p) {
    (void)p;
    uint64_t x = 0;
    for (uint64_t i = 0; i < n; i++) x += syscall(SYS_getppid);
    return x;
}
struct calls {
    fn *table;
    size_t mask;
};
static uint64_t op_call(uint64_t n, void *p) {
    struct calls *c = p;
    uint64_t x = 0;
    for (uint64_t i = 0; i < n; i++) x = c->table[i & c->mask](x);
    return x;
}
static uint64_t op_load(uint64_t n, void *p) {
    void **q = *(void ***)p;
    for (uint64_t i = 0; i < n; i++) q = (void **)*(void *volatile *)q;
    *(void ***)p = q;
    return (uint64_t)q;
}
static uint64_t op_copy(uint64_t n, void *p) {
    char *b = p;
    for (uint64_t i = 0; i < n; i += 64) {
        memcpy(b, b + 65536, 65536);
        __asm__ volatile("" : : "r"(b) : "memory");
    }
    return b[0];
}
static uint64_t op_fp(uint64_t n, void *p) {
    (void)p;
    volatile double k = 1.0000001;
    double x = 1.5, m = k;
    for (uint64_t i = 0; i < n; i++) x = x * m + 0.25;
    return (uint64_t)x;
}
static uint64_t op_simd(uint64_t n, void *p) {
    (void)p;
    __m128 x = _mm_set1_ps(1.5f), m = _mm_set1_ps(0.999f), a = _mm_set1_ps(0.25f);
    for (uint64_t i = 0; i < n; i++) x = _mm_add_ps(_mm_mul_ps(x, m), a);
    return (uint64_t)_mm_cvtss_f32(x);
}
static uint64_t op_atomic(uint64_t n, void *p) {
    uint64_t *v = p;
    for (uint64_t i = 0; i < n; i++) __atomic_fetch_add(v, 1, __ATOMIC_SEQ_CST);
    return *v;
}
static uint64_t op_fault(uint64_t n, void *p) {
    (void)p;
    for (uint64_t i = 0; i < n; i += 256) {
        char *m = mmap(NULL, 256 * 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (m == MAP_FAILED) exit(1);
        madvise(m, 256 * 4096, MADV_NOHUGEPAGE);
        for (int j = 0; j < 256; j++) m[j * 4096] = 1;
        munmap(m, 256 * 4096);
    }
    return 0;
}

static uint64_t budget_ns = 300000000;
static void run(const char *name, uint64_t (*op)(uint64_t, void *), void *arg, uint64_t unit) {
    uint64_t n = unit, t;
    for (;;) { // the count that fills a third of the budget
        uint64_t t0 = now();
        sink += op(n, arg);
        t = now() - t0;
        if (t >= budget_ns / 12) break;
        n *= 2;
    }
    n = n * (budget_ns / 3) / t / unit * unit + unit;
    double best = 1e18;
    for (int i = 0; i < 3; i++) {
        uint64_t t0 = now();
        sink += op(n, arg);
        double ns = (double)(now() - t0) / n;
        if (ns < best) best = ns;
    }
    printf("%s %.2f\n", name, best);
    fflush(stdout);
}

int main(int argc, char **argv) {
    if (argc > 1) budget_ns = strtoull(argv[1], NULL, 10) * 1000000ull;
    static char buf[131072] __attribute__((aligned(4096)));
    memset(buf, 1, sizeof buf);
    uint64_t counter = 0;
    struct calls near_ = {make_functions(16, 256), 15}, far_ = {make_functions(2048, 256), 2047}, huge = {make_functions(16384, 256), 16383};
    void **small = make_chain(16), **big = make_chain(16384);
    run("loop", op_loop, NULL, 1024);
    run("clock", op_clock, NULL, 64);
    run("syscall", op_syscall, NULL, 64);
    run("call-near", op_call, &near_, 16);
    run("call-far", op_call, &far_, 2048);
    run("call-huge", op_call, &huge, 16384);
    run("load-near", op_load, &small, 1024);
    run("load-far", op_load, &big, 16384);
    run("copy", op_copy, buf, 64);
    run("fp", op_fp, NULL, 1024);
    run("simd", op_simd, NULL, 1024);
    run("atomic", op_atomic, &counter, 1024);
    run("fault", op_fault, NULL, 256);
    return 0;
}
