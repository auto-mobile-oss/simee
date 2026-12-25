// CPU loads for a guest, of simee's own (work/x86-use-bench): each prints "name<TAB>ns an operation" by CLOCK_MONOTONIC, the median of
// five tries of about 0.1 s each. Built with the NDK, so memcpy, strlen, qsort and sin are the guest's own bionic, which picks by CPUID.
//   load [name...]      those named, or all
//   load fresh LIB      first, second and later runs of LIB's functions (fresh.py), and their calls after the pages are in memory
#define _GNU_SOURCE
#include <dlfcn.h>
#include <math.h>
#include <pthread.h>
#include <sched.h>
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

#define KEEP __attribute__((noinline))
static volatile uint64_t sink;
static uint64_t now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return (uint64_t)t.tv_sec * 1000000000u + (uint64_t)t.tv_nsec;
}
static uint64_t rng(uint64_t *s) {
  *s ^= *s >> 12;
  *s ^= *s << 25;
  *s ^= *s >> 27;
  return *s * 0x2545F4914F6CDD1Dull;
}

// Each load does `n` operations.
KEEP static void int_alu(uint64_t n) {
  uint64_t s = 88172645463325252ull, x = 0;
  while (n--) x += rng(&s);
  sink += x;
}
KEEP static void int_div(uint64_t n) {
  uint64_t s = 1234567, x = 0;
  while (n--) {
    s = s * 6364136223846793005ull + 1;
    x += s / ((s >> 40) | 1);
  }
  sink += x;
}
static uint32_t words[1 << 17];
static void fill(size_t n) {
  uint64_t s = 42;
  for (size_t i = 0; i < n; i++) words[i] = (uint32_t)rng(&s);
}
KEEP static void quick(uint32_t *a, long lo, long hi) {
  while (lo < hi) {
    uint32_t p = a[(lo + hi) / 2];
    long i = lo, j = hi;
    while (i <= j) {
      while (a[i] < p) i++;
      while (a[j] > p) j--;
      if (i <= j) {
        uint32_t t = a[i];
        a[i++] = a[j];
        a[j--] = t;
      }
    }
    quick(a, lo, j);
    lo = i;
  }
}
// An operation is an element of 32,768.
KEEP static void sort_own(uint64_t n) {
  for (; n >= 32768; n -= 32768) {
    fill(32768);
    quick(words, 0, 32767);
  }
}
static int by_value(const void *a, const void *b) {
  uint32_t x = *(const uint32_t *)a, y = *(const uint32_t *)b;
  return (x > y) - (x < y);
}
KEEP static void sort_libc(uint64_t n) {
  for (; n >= 32768; n -= 32768) {
    fill(32768);
    qsort(words, 32768, 4, by_value);
  }
}
KEEP static uint64_t fib(uint64_t n) {
  __asm__ volatile("" : "+r"(n)); // Or the compiler works it out.
  return n < 2 ? n : fib(n - 1) + fib(n - 2);
}
// An operation is a call: fib(20) makes 21,891.
KEEP static void calls(uint64_t n) {
  for (; n >= 21891; n -= 21891) sink += fib(20);
}
#define F(k) KEEP static uint64_t f##k(uint64_t x) { return x * (2 * k + 3) + k; }
F(0) F(1) F(2) F(3) F(4) F(5) F(6) F(7) F(8) F(9) F(10) F(11) F(12) F(13) F(14) F(15)
static uint64_t (*volatile table[16])(uint64_t) = {f0, f1, f2, f3, f4, f5, f6, f7, f8, f9, f10, f11, f12, f13, f14, f15};
KEEP static void indirect(uint64_t n) {
  uint64_t x = 1;
  while (n--) x = table[(x >> 7) & 15](x);
  sink += x;
}
// A bytecode interpreter: a jump through a table for each operation.
KEEP static void bytecode(uint64_t n) {
  static const uint8_t code[32] = {0, 1, 2, 3, 4, 5, 6, 7, 1, 3, 5, 7, 0, 2, 4, 6, 7, 6, 5, 4, 3, 2, 1, 0, 2, 5, 1, 7, 3, 0, 6, 4};
  static const void *const go[8] = {&&add, &&xor, &&shl, &&shr, &&mul, &&load, &&store, &&neg};
  uint64_t a = 1, b = 3, m[16] = {0}, pc = 0;
#define NEXT                     \
  if (!n--) goto out;            \
  goto *go[code[pc++ & 31]]
  NEXT;
add: a += b; NEXT;
xor: a ^= b << 1; NEXT;
shl: a = a << 3 | a >> 61; NEXT;
shr: b += a >> 5; NEXT;
mul: a *= 7; NEXT;
load: b = m[a & 15]; NEXT;
store: m[b & 15] = a; NEXT;
neg: b = -b; NEXT;
out:
  sink += a + b;
}
// The same with each operation in a 32 byte line of its own.
KEEP static void bytecode_apart(uint64_t n) {
  static const uint8_t code[32] = {0, 1, 2, 3, 4, 5, 6, 7, 1, 3, 5, 7, 0, 2, 4, 6, 7, 6, 5, 4, 3, 2, 1, 0, 2, 5, 1, 7, 3, 0, 6, 4};
  // The compiler may not merge or move what has the address of a label in it, so the operations are in assembly.
  uint64_t a = 1, b = 3, m[16] = {0}, pc = 0, t;
  __asm__ volatile(
      "jmp 90f\n"
#define OP(k, what) ".p2align 5\n" #k ": " what "\n jmp 90f\n"
      OP(10, "add %[b], %[a]")
      OP(11, "lea (%[b],%[b]), %[t]\n xor %[t], %[a]")
      OP(12, "rol $3, %[a]")
      OP(13, "mov %[a], %[t]\n shr $5, %[t]\n add %[t], %[b]")
      OP(14, "imul $7, %[a], %[a]")
      OP(15, "mov %k[a], %k[t]\n and $15, %k[t]\n mov (%[m],%[t],8), %[b]")
      OP(16, "mov %k[b], %k[t]\n and $15, %k[t]\n mov %[a], (%[m],%[t],8)")
      OP(17, "neg %[b]")
      ".p2align 5\n"
      "90: sub $1, %[n]\n jb 99f\n mov %k[pc], %k[t]\n and $31, %k[t]\n movzbl (%[code],%[t]), %k[t]\n inc %[pc]\n"
      "shl $5, %[t]\n lea 10b(%%rip), %%r11\n add %[t], %%r11\n jmp *%%r11\n"
      "99:\n"
      : [a] "+r"(a), [b] "+r"(b), [pc] "+r"(pc), [n] "+r"(n), [t] "=&r"(t)
      : [m] "r"(m), [code] "r"(code)
      : "r11", "memory", "cc");
  sink += a + b;
}
// What ART's String.compareTo and String.equals are made of: 16 characters, all the same.
KEEP static void rep_cmps(uint64_t n) {
  static uint16_t a[16], b[16];
  while (n--) {
    const void *x = a, *y = b;
    uint64_t c = 16;
    __asm__ volatile("repe cmpsw" : "+S"(x), "+D"(y), "+c"(c) : : "memory", "cc");
    sink += c;
  }
}
// The same in a loop.
KEEP static void loop_cmps(uint64_t n) {
  static uint16_t a[16], b[16];
  while (n--) {
    const void *x = a, *y = b;
    uint64_t c = 16, t;
    __asm__ volatile("1: movzwl (%0), %k3\n cmpw (%1), %w3\n jne 2f\n add $2, %0\n add $2, %1\n dec %2\n jnz 1b\n2:"
                     : "+r"(x), "+r"(y), "+r"(c), "=&r"(t) : : "memory", "cc");
    sink += c;
  }
}
KEEP static void sha256ish(uint64_t n) {
  uint32_t h[8] = {1, 2, 3, 4, 5, 6, 7, 8};
#define R(x, k) (x >> k | x << (32 - k))
  while (n--) {
    uint32_t t1 = h[7] + (R(h[4], 6) ^ R(h[4], 11) ^ R(h[4], 25)) + ((h[4] & h[5]) ^ (~h[4] & h[6])) + (uint32_t)n;
    uint32_t t2 = (R(h[0], 2) ^ R(h[0], 13) ^ R(h[0], 22)) + ((h[0] & h[1]) ^ (h[0] & h[2]) ^ (h[1] & h[2]));
    h[7] = h[6]; h[6] = h[5]; h[5] = h[4]; h[4] = h[3] + t1; h[3] = h[2]; h[2] = h[1]; h[1] = h[0]; h[0] = t1 + t2;
  }
  sink += h[0];
}
KEEP static void fp_scalar(uint64_t n) {
  double x = 1, y = 0, vx = 0, vy = 1;
  while (n--) {
    double r2 = x * x + y * y, inv = 1 / (r2 * sqrt(r2));
    vx -= 0.001 * x * inv;
    vy -= 0.001 * y * inv;
    x += 0.001 * vx;
    y += 0.001 * vy;
  }
  sink += (uint64_t)(x * 1000);
}
// An operation is one multiply and add of floats, four to an SSE register.
KEEP static void fp_vector(uint64_t n) {
  static float a[64][64], b[64][64], c[64][64];
  for (int i = 0; i < 64; i++)
    for (int j = 0; j < 64; j++) a[i][j] = (float)(i + j), b[i][j] = (float)(i - j);
  for (; n >= 262144; n -= 262144) {
    memset(c, 0, sizeof c);
    for (int i = 0; i < 64; i++)
      for (int k = 0; k < 64; k++) {
        float v = a[i][k];
        for (int j = 0; j < 64; j++) c[i][j] += v * b[k][j];
      }
    sink += (uint64_t)c[3][5];
  }
}
KEEP static void fp_libm(uint64_t n) {
  double x = 0.5, s = 0;
  while (n--) {
    s += sin(x) * exp(-x) + pow(x, 1.5);
    x = x < 3 ? x + 0.01 : 0.5;
  }
  sink += (uint64_t)s;
}
static char *from, *to;
enum { BIG = 32 << 20 };
// Of the copies an operation is a KiB, but of the 64 byte ones, where it is a copy.
KEEP static void copy_big(uint64_t n) {
  for (; n >= BIG / 1024; n -= BIG / 1024) memcpy(to, from, BIG);
}
KEEP static void copy_4k(uint64_t n) {
  for (uint64_t i = 0; i < n / 4; i++) memcpy(to + (i & 15) * 4096, from + (i & 7) * 4096, 4096);
}
KEEP static void copy_64(uint64_t n) {
  size_t (*volatile len)(const char *) = strlen;
  size_t k = len("0123456789012345678901234567890123456789012345678901234567890123");
  for (uint64_t i = 0; i < n; i++) memcpy(to + (i & 255) * 64, from + (i & 127) * 64, k);
}
KEEP static void set_big(uint64_t n) {
  for (; n >= BIG / 1024; n -= BIG / 1024) memset(to, (int)n, BIG);
}
KEEP static void strings(uint64_t n) {
  static char s[1024];
  memset(s, 'a', 1023);
  while (n--) {
    __asm__ volatile("" : : "r"(s) : "memory"); // The string may have changed: look again.
    sink += strlen(s) + (uint64_t)(strchr(s, 'b') != 0);
  }
}
static uint32_t *ring;
static void chain(size_t n) {
  // One cycle through all lines in a random order (Sattolo).
  uint64_t s = 7;
  uint32_t *order = malloc(n * 4);
  for (size_t i = 0; i < n; i++) order[i] = (uint32_t)i;
  for (size_t i = n - 1; i > 0; i--) {
    size_t j = rng(&s) % i;
    uint32_t t = order[i];
    order[i] = order[j];
    order[j] = t;
  }
  for (size_t i = 0; i < n; i++) ring[order[i] * 16] = order[(i + 1) % n] * 16;
  free(order);
}
KEEP static void chase(uint64_t n) {
  uint32_t at = 0;
  while (n--) at = ring[at];
  sink += at;
}
KEEP static void syscalls(uint64_t n) {
  while (n--) sink += (uint64_t)syscall(SYS_getppid);
}
KEEP static void clocks(uint64_t n) {
  while (n--) sink += now();
}
// Two processes, an operation is there and back.
KEEP static void pipes(uint64_t n) {
  int a[2], b[2];
  char c = 0;
  if (pipe(a) || pipe(b)) exit(1);
  pid_t pid = fork();
  if (!pid) {
    for (uint64_t i = 0; i < n; i++)
      if (read(a[0], &c, 1) != 1 || write(b[1], &c, 1) != 1) _exit(1);
    _exit(0);
  }
  for (uint64_t i = 0; i < n; i++)
    if (write(a[1], &c, 1) != 1 || read(b[0], &c, 1) != 1) exit(1);
  waitpid(pid, 0, 0);
  close(a[0]), close(a[1]), close(b[0]), close(b[1]);
}
KEEP static void faults(uint64_t n) {
  for (; n >= 1024; n -= 1024) {
    char *p = mmap(0, 4 << 20, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    madvise(p, 4 << 20, MADV_NOHUGEPAGE);
    for (int i = 0; i < 1024; i++) p[i * 4096] = 1;
    munmap(p, 4 << 20);
  }
}
KEEP static void protects(uint64_t n) {
  char *p = mmap(0, 65536, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  while (n--) {
    mprotect(p, 65536, PROT_READ);
    mprotect(p, 65536, PROT_READ | PROT_WRITE);
    p[n & 65535] = 1;
  }
  munmap(p, 65536);
}
KEEP static void forks(uint64_t n) {
  while (n--) {
    pid_t pid = fork();
    if (!pid) _exit(0);
    waitpid(pid, 0, 0);
  }
}
KEEP static void execs(uint64_t n) {
  while (n--) {
    pid_t pid = fork();
    if (!pid) {
      execl("/system/bin/true", "true", (char *)0);
      _exit(1);
    }
    waitpid(pid, 0, 0);
  }
}
static atomic_ulong shared;
KEEP static void atomics(uint64_t n) {
  while (n--) atomic_fetch_add(&shared, 1);
}
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
KEEP static void locks(uint64_t n) {
  while (n--) {
    pthread_mutex_lock(&lock);
    sink++;
    pthread_mutex_unlock(&lock);
  }
}

struct load {
  const char *name;
  void (*run)(uint64_t);
  uint64_t step; // The least number of operations.
  int threads;
};
struct part {
  void (*run)(uint64_t);
  uint64_t n;
};
static void *one(void *p) {
  struct part *a = p;
  a->run(a->n);
  return 0;
}
static uint64_t timed(const struct load *l, uint64_t n) {
  uint64_t t = now();
  if (l->threads == 1) {
    l->run(n);
  } else {
    pthread_t t4[8];
    struct part p = {l->run, n};
    for (int i = 0; i < l->threads; i++) pthread_create(&t4[i], 0, one, &p);
    for (int i = 0; i < l->threads; i++) pthread_join(t4[i], 0);
  }
  return now() - t;
}
static int by_double(const void *a, const void *b) {
  double x = *(const double *)a, y = *(const double *)b;
  return (x > y) - (x < y);
}
static void run(const struct load *l) {
  uint64_t n = l->step, t;
  // The first runs also translate it; what is timed comes after 0.05 s of them.
  while ((t = timed(l, n)) < 50000000u && n < 1ull << 40) n *= 2;
  double each[5];
  uint64_t want = (uint64_t)((double)n * 100e6 / (double)t);
  n = want / l->step * l->step;
  if (n < l->step) n = l->step;
  for (int i = 0; i < 5; i++) each[i] = (double)timed(l, n) / (double)n;
  qsort(each, 5, sizeof each[0], by_double);
  printf("%s\t%.3f\n", l->name, each[2]);
  fflush(stdout);
}
static const struct load loads[] = {
    {"integer: xorshift and multiply", int_alu, 1024, 1},
    {"integer: the same on 4 threads", int_alu, 1024, 4},
    {"integer: 64 bit division", int_div, 1024, 1},
    {"integer: quicksort, an element", sort_own, 32768, 1},
    {"integer: libc's qsort, an element", sort_libc, 32768, 1},
    {"integer: a call and return", calls, 21891, 1},
    {"integer: a call through a table", indirect, 1024, 1},
    {"integer: a bytecode interpreter's step", bytecode, 1024, 1},
    {"integer: a bytecode step, operations 32 bytes apart", bytecode_apart, 1024, 1},
    {"strings: repe cmpsw of 16 characters", rep_cmps, 64, 1},
    {"strings: the same in a loop", loop_cmps, 64, 1},
    {"integer: a SHA-256 round in C", sha256ish, 1024, 1},
    {"floating point: scalar, a step of an orbit", fp_scalar, 1024, 1},
    {"floating point: SSE matrix product, a multiply-add", fp_vector, 262144, 1},
    {"floating point: the same on 4 threads", fp_vector, 262144, 4},
    {"floating point: libm's sin, exp and pow", fp_libm, 1024, 1},
    {"memory: copy 32 MiB, a KiB", copy_big, BIG / 1024, 1},
    {"memory: copy 4 KiB, a KiB", copy_4k, 1024, 1},
    {"memory: copy 64 bytes", copy_64, 1024, 1},
    {"memory: set 32 MiB, a KiB", set_big, BIG / 1024, 1},
    {"memory: strlen and strchr of 1 KiB", strings, 64, 1},
    {"kernel: a system call", syscalls, 64, 1},
    {"kernel: clock_gettime", clocks, 64, 1},
    {"kernel: a byte through a pipe to a process and back", pipes, 16, 1},
    {"kernel: a page fault, new page", faults, 1024, 1},
    {"kernel: mprotect twice", protects, 16, 1},
    {"kernel: fork and exit", forks, 1, 1},
    {"kernel: fork and exec of true", execs, 1, 1},
    {"threads: an atomic add, alone", atomics, 1024, 1},
    {"threads: an atomic add, 4 at once", atomics, 1024, 4},
    {"threads: a mutex, 4 at once", locks, 1024, 4},
};

// Times in ns an operation of a pass over all functions, each called once.
static int fresh(const char *path) {
  uint64_t t = now();
  void *lib = dlopen(path, RTLD_NOW);
  if (!lib) return fprintf(stderr, "%s\n", dlerror()), 1;
  uint64_t opened = now() - t;
  uint64_t (*const *f)(uint64_t) = dlsym(lib, "fresh");
  const int *count = dlsym(lib, "fresh_count");
  if (!f || !count) return 1;
  // The pages are there and mapped before the first call, so the first pass is about translating.
  for (int i = 0; i < *count; i++) sink += *(volatile const uint8_t *)f[i];
  double each[20];
  for (int pass = 0; pass < 20; pass++) {
    t = now();
    uint64_t x = 1;
    for (int i = 0; i < *count; i++) x = f[i](x);
    each[pass] = (double)(now() - t) / *count;
    sink += x;
  }
  printf("new code: dlopen, ms\t%.3f\n", (double)opened / 1e6);
  printf("new code: first run, a function, ns\t%.1f\n", each[0]);
  printf("new code: second run, ns\t%.1f\n", each[1]);
  qsort(each + 10, 10, sizeof each[0], by_double);
  printf("new code: later runs, ns\t%.1f\n", each[15]);
  return 0;
}

int main(int argc, char **argv) {
  if (argc == 3 && !strcmp(argv[1], "fresh")) return fresh(argv[2]);
  from = mmap(0, BIG, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  to = mmap(0, BIG, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  memset(from, 1, BIG), memset(to, 2, BIG);
  uint64_t began = now();
  for (size_t i = 0; i < sizeof loads / sizeof *loads; i++) {
    int want = argc < 2;
    for (int a = 1; a < argc; a++) want |= strstr(loads[i].name, argv[a]) != 0;
    if (want) run(&loads[i]);
  }
  // Chains of cache lines: 256 KiB fits a TLB's reach and an L2, 64 MiB neither.
  ring = mmap(0, 64 << 20, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  static const struct { const char *name; size_t lines; } rings[] = {
      {"memory: a random load in 256 KiB", 4096}, {"memory: a random load in 4 MiB", 65536}, {"memory: a random load in 64 MiB", 1 << 20}};
  for (int i = 0; i < 3; i++) {
    int want = argc < 2;
    for (int a = 1; a < argc; a++) want |= strstr(rings[i].name, argv[a]) != 0;
    if (!want) continue;
    chain(rings[i].lines);
    run(&(struct load){rings[i].name, chase, 1024, 1});
  }
  // For the host to compare with its own clock.
  printf("clock\t%.0f\n", (double)(now() - began) / 1e6);
  return 0;
}
