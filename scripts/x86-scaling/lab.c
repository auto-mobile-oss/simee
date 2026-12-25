// What a guest gets out of 1, 2 and 4 vCPUs: small loads, each run by that many workers at once, one pinned to each CPU.
// Static, and `/init` of the lab's initramfs (`lab.py`); run as a plain program it measures the host itself.
//
//   LAB begin <load> <workers>
//   LAB end <load> <workers> <operations while measured, all workers>
//   LAB rate <load> <workers> <operations a second of each worker, ...>
//
// The environment (a kernel passes `name=value` of its command line on): lab_ms (how long each is measured), lab_only (loads, by
// commas), lab_workers (1,2,4 by default).
#define _GNU_SOURCE
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define PAGE 4096
#define MOST 8

typedef struct {
  _Alignas(128) volatile uint64_t ops, ns;
} Out;

typedef struct {
  _Alignas(128) volatile int phase;  // 0 warms up, 1 measures, 2 is over
  _Alignas(128) volatile int ready;
  _Alignas(128) volatile uint64_t line;
  _Alignas(128) volatile uint32_t ticket;
  _Alignas(128) volatile uint32_t serving;
  _Alignas(128) pthread_mutex_t mutex;
  _Alignas(128) volatile uint64_t guarded[8];
  _Alignas(128) Out out[MOST];
} Shared;

static Shared *sh;
static uint32_t *chase;  // read-only once made
#define CHASE (4 << 20)
static int code_fd = -1;
static uint64_t code_blocks;
static const char *self_path;

typedef struct {
  int me, workers;
  uint64_t x;
  uint64_t *mem;    // 16 KiB of its own
  uint32_t *own;    // 4 MiB of its own
  char *at;         // where the next fresh mapping goes
  int in, out;      // pipes
} Me;

static uint64_t now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec * 1000000000ull + t.tv_nsec;
}

static void die(const char *what) {
  perror(what);
  exit(1);
}

// Arithmetic, branches and 16 KiB of memory, in a loop that fits every cache.
static uint64_t compute(Me *m) {
  uint64_t x = m->x, *mem = m->mem;
  for (int i = 0; i < 1000; i++) {
    x = x * 6364136223846793005ull + 1442695040888963407ull;
    uint64_t *p = &mem[(x >> 40) & 2047];
    if (x & (1ull << 37)) *p += x; else *p ^= x >> 7;
    x ^= *p >> 11;
  }
  m->x = x;
  return 1000;
}

// 2,048 functions in a random order: about 200 KiB of the guest's code.
#define F(n)                                                                  \
  static __attribute__((noinline, aligned(16))) uint64_t f##n(uint64_t x, uint64_t *m) { \
    x ^= 0x9e3779b97f4a7c15ull * (0x##n + 1);                                 \
    if (x & 16) x += m[(x >> 5) & 1023]; else x = (x << 13 | x >> 51) - 0x##n; \
    m[0x##n & 1023] = x;                                                      \
    if (x & 512) m[(x >> 12) & 1023] ^= 0x1##n; else x += m[(x >> 23) & 1023] >> 3; \
    return x + 0x3##n;                                                        \
  }
#define F16(n) F(n##0) F(n##1) F(n##2) F(n##3) F(n##4) F(n##5) F(n##6) F(n##7) F(n##8) F(n##9) F(n##a) F(n##b) F(n##c) F(n##d) F(n##e) F(n##f)
#define F256(n) F16(n##0) F16(n##1) F16(n##2) F16(n##3) F16(n##4) F16(n##5) F16(n##6) F16(n##7) F16(n##8) F16(n##9) F16(n##a) F16(n##b) F16(n##c) F16(n##d) F16(n##e) F16(n##f)
F256(0) F256(1) F256(2) F256(3) F256(4) F256(5) F256(6) F256(7)
#define N(n) f##n,
#define N16(n) N(n##0) N(n##1) N(n##2) N(n##3) N(n##4) N(n##5) N(n##6) N(n##7) N(n##8) N(n##9) N(n##a) N(n##b) N(n##c) N(n##d) N(n##e) N(n##f)
#define N256(n) N16(n##0) N16(n##1) N16(n##2) N16(n##3) N16(n##4) N16(n##5) N16(n##6) N16(n##7) N16(n##8) N16(n##9) N16(n##a) N16(n##b) N16(n##c) N16(n##d) N16(n##e) N16(n##f)
static uint64_t (*const fs[2048])(uint64_t, uint64_t *) = {N256(0) N256(1) N256(2) N256(3) N256(4) N256(5) N256(6) N256(7)};

static void bigcode_some(Me *m, int n) {
  uint64_t x = m->x;
  uint32_t at = (uint32_t)x;
  for (int i = 0; i < n; i++) {
    at = at * 1664525 + 1013904223;
    x = fs[at >> 21](x, m->mem);
  }
  m->x = x;
}

static uint64_t bigcode(Me *m) {
  bigcode_some(m, 1000);
  return 1000;
}

// One chain through 16 MiB that all read.
static uint64_t readshared(Me *m) {
  uint32_t at = (uint32_t)m->x % CHASE;
  for (int i = 0; i < 1000; i++) at = chase[at];
  m->x = at;
  return 1000;
}

// Its own 4 MiB, a word of a random page each time: past the first TLB, and past the cores' own caches when several do it.
__attribute__((aligned(4096))) static uint64_t readown(Me *m) {
  uint64_t x = m->x, sum = 0;
  for (int i = 0; i < 1000; i++) {
    x = x * 6364136223846793005ull + 1;
    m->own[(x >> 40) & 0xfffff] += 1;
  }
  m->x = x + (sum & 1);
  return 1000;
}

// The same loop twice: with an instruction of it across the end of a page, and in the middle of one.
uint64_t loop_across(uint64_t n), loop_inside(uint64_t n);
__asm__(".text\n.p2align 12\n.skip 4096 - 3 - 3\nloop_across: xorl %eax, %eax; nop\n"
        "1: addq $0x1020304, %rax\n decq %rdi\n jnz 1b\n ret\n"
        ".p2align 6\nloop_inside: xorl %eax, %eax; nop\n"
        "1: addq $0x1020304, %rax\n decq %rdi\n jnz 1b\n ret\n");

static uint64_t across(Me *m) {
  m->x += loop_across(1000);
  return 1000;
}

static uint64_t inside(Me *m) {
  m->x += loop_inside(1000);
  return 1000;
}

static uint64_t atomicown(Me *m) {
  for (int i = 0; i < 1000; i++) __atomic_fetch_add(&m->mem[i & 63], 1, __ATOMIC_SEQ_CST);
  return 1000;
}

static uint64_t atomicshared(Me *m) {
  for (int i = 0; i < 100; i++) __atomic_fetch_add(&sh->line, 1, __ATOMIC_SEQ_CST);
  return 100;
}

static void work(Me *m, int n) {
  uint64_t x = m->x;
  for (int i = 0; i < n; i++) x = x * 6364136223846793005ull + (x >> 9);
  m->x = x;
}

// The C library's: a system call for who has to wait.
static uint64_t mutex(Me *m) {
  for (int i = 0; i < 100; i++) {
    pthread_mutex_lock(&sh->mutex);
    for (int j = 0; j < 8; j++) sh->guarded[j] += j;
    pthread_mutex_unlock(&sh->mutex);
    work(m, 200);
  }
  return 100;
}

// A lock whose waiters spin with a pause, in their order: a kernel's.
static uint64_t ticket(Me *m) {
  for (int i = 0; i < 100; i++) {
    uint32_t mine = __atomic_fetch_add(&sh->ticket, 1, __ATOMIC_SEQ_CST);
    while (sh->serving != mine) __builtin_ia32_pause();
    for (int j = 0; j < 8; j++) sh->guarded[j] += j;
    __atomic_store_n(&sh->serving, mine + 1, __ATOMIC_RELEASE);
    work(m, 200);
  }
  return 100;
}

static uint64_t syscalls(Me *m) {
  (void)m;
  for (int i = 0; i < 100; i++) syscall(SYS_getppid);
  return 100;
}

// 64 fresh pages, touched and given back. As threads of one process each munmap stops the others.
static uint64_t faults(Me *m) {
  (void)m;
  char *p = mmap(0, 64 * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  if (p == MAP_FAILED) die("mmap");
  for (int i = 0; i < 64; i++) p[i * PAGE] = 1;
  munmap(p, 64 * PAGE);
  return 64;
}

// One page's protection, off and on again, in one address space.
static uint64_t protect(Me *m) {
  for (int i = 0; i < 10; i++) {
    mprotect(m->mem, PAGE, PROT_READ);
    mprotect(m->mem, PAGE, PROT_READ | PROT_WRITE);
    m->mem[0]++;
  }
  return 20;
}

// The same 16 pages of code at an address where nothing ran: every block is translated anew.
static uint64_t firstcode(Me *m) {
  enum { PAGES = 16 };
  char *p = mmap(m->at, PAGES * PAGE, PROT_READ | PROT_EXEC, MAP_SHARED | MAP_FIXED_NOREPLACE, code_fd, (off_t)m->me * PAGES * PAGE);
  if (p == MAP_FAILED) die("mmap of code");
  for (int i = 0; i < PAGES; i++) ((void (*)(void))(p + i * PAGE))();
  munmap(p, PAGES * PAGE);
  m->at += PAGES * PAGE;
  return PAGES * code_blocks;
}

static uint64_t forkexec(Me *m) {
  (void)m;
  pid_t pid = vfork();
  if (pid == 0) {
    char *argv[] = {(char *)self_path, "leave", 0}, *envp[] = {0};
    execve(self_path, argv, envp);
    _exit(1);
  }
  if (pid < 0) die("fork");
  waitpid(pid, 0, 0);
  return 1;
}

// A byte there and back between two processes. The other one is made by `prepare`, on the same CPU or the next.
static uint64_t pingpong(Me *m) {
  char c = 0;
  for (int i = 0; i < 10; i++)
    if (write(m->out, &c, 1) != 1 || read(m->in, &c, 1) != 1) die("pipe");
  return 10;
}

// The same with work of its own for each: what a change of process loses.
static uint64_t turns(Me *m) {
  char c = 0;
  for (int i = 0; i < 10; i++) {
    bigcode_some(m, 200);
    if (write(m->out, &c, 1) != 1 || read(m->in, &c, 1) != 1) die("pipe");
  }
  return 10;
}

typedef struct {
  const char *name;
  uint64_t (*body)(Me *);
  int processes, partner;  // partner: 1 on the same CPU, 2 on the next, 3 as 1 but both work in between
  uint64_t (*beside)(Me *);  // what the first worker does when there are more. Its rate comes first, and isn't the load's.
} Load;

static const Load loads[] = {
    {"compute", compute, 1, 0},   {"bigcode", bigcode, 1, 0},     {"read-shared", readshared, 1, 0},
    {"write-own", readown, 1, 0}, {"loop-inside-a-page", inside, 1, 0}, {"loop-across-two-pages", across, 1, 0}, {"atomic-own", atomicown, 1, 0}, {"atomic-shared", atomicshared, 0, 0},
    {"mutex", mutex, 0, 0},       {"ticket", ticket, 0, 0},       {"syscall", syscalls, 1, 0},
    {"faults", faults, 1, 0},     {"faults-mt", faults, 0, 0},    {"mprotect-mt", protect, 0, 0},
    {"first-code", firstcode, 1, 0}, {"first-code-mt", firstcode, 0, 0}, {"fork-exec", forkexec, 1, 0},
    {"pingpong", pingpong, 1, 1}, {"pingpong-far", pingpong, 1, 2}, {"turns", turns, 1, 3},
    // Calls through pointers, while another vCPU translates; and while another thread unmaps.
    {"bigcode-beside-new-code", bigcode, 1, 0, firstcode}, {"bigcode-beside-unmap", bigcode, 0, 0, faults},
    {"write-own-beside-unmap", readown, 0, 0, faults},
};
static const Load *load;
static int online;

static void pin(int cpu) {
  // Run on the host itself, `taskset` says where.
  if (getenv("lab_nopin")) return;
  cpu_set_t set;
  CPU_ZERO(&set);
  CPU_SET(cpu % online, &set);
  sched_setaffinity(0, sizeof set, &set);
}

static void *fresh(size_t n) {
  void *p = mmap(0, n, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  if (p == MAP_FAILED) die("mmap");
  memset(p, 1, n);
  return p;
}

static void *worker(void *arg) {
  Me m = *(Me *)arg;
  m.x = 88172645463325252ull * (m.me + 1);
  m.mem = fresh(4 * PAGE);
  if (load->body == readown) m.own = fresh(4 << 20);
  static uint64_t places;
  m.at = (char *)0x100000000000 + ((uint64_t)m.me << 40) + (__atomic_fetch_add(&places, 1, __ATOMIC_SEQ_CST) << 36);
  pid_t partner = 0;
  if (load->partner) {
    int there[2], back[2];
    if (pipe(there) || pipe(back)) die("pipe");
    if ((partner = fork()) == 0) {
      pin(m.me + (load->partner == 2));
      close(there[1]);
      close(back[0]);
      char c;
      m.mem = fresh(4 * PAGE);
      while (read(there[0], &c, 1) == 1) {
        if (load->partner == 3) bigcode_some(&m, 200);
        if (write(back[1], &c, 1) != 1) break;
      }
      _exit(0);
    }
    close(there[0]);
    close(back[1]);
    m.out = there[1];
    m.in = back[0];
  }
  pin(m.me);
  __atomic_fetch_add(&sh->ready, 1, __ATOMIC_SEQ_CST);
  uint64_t n = 0, begin = 0;
  uint64_t (*body)(Me *) = load->beside && m.workers > 1 && m.me == 0 ? load->beside : load->body;
  for (int phase; (phase = sh->phase) != 2;) {
    if (phase == 1 && !begin) {
      begin = now();
      n = 0;
    }
    n += body(&m);
  }
  sh->out[m.me].ns = now() - begin;
  sh->out[m.me].ops = n;
  if (partner) {
    close(m.out);
    waitpid(partner, 0, 0);
  }
  return 0;
}

static void rest(int ms) {
  struct timespec t = {ms / 1000, ms % 1000 * 1000000l};
  nanosleep(&t, 0);
}

static void run(int workers, int ms) {
  memset((void *)sh, 0, sizeof *sh);
  pthread_mutexattr_t attr;
  pthread_mutexattr_init(&attr);
  pthread_mutexattr_setpshared(&attr, PTHREAD_PROCESS_SHARED);
  pthread_mutex_init(&sh->mutex, &attr);
  pthread_t threads[MOST];
  pid_t pids[MOST];
  Me me[MOST];
  fflush(stdout);
  for (int i = 0; i < workers; i++) {
    me[i] = (Me){.me = i, .workers = workers};
    if (!load->processes) {
      if (pthread_create(&threads[i], 0, worker, &me[i])) die("pthread_create");
    } else if ((pids[i] = fork()) == 0) {
      worker(&me[i]);
      _exit(0);
    } else if (pids[i] < 0) {
      die("fork");
    }
  }
  while (sh->ready < workers) rest(1);
  rest(ms / 3);
  printf("LAB begin %s %d\n", load->name, workers);
  fflush(stdout);
  sh->phase = 1;
  rest(ms);
  sh->phase = 2;
  for (int i = 0; i < workers; i++) {
    int status = 0;
    if (!load->processes) pthread_join(threads[i], 0);
    else if (waitpid(pids[i], &status, 0) != pids[i] || status) printf("LAB failed %s %d\n", load->name, workers);
  }
  uint64_t all = 0;
  for (int i = load->beside && workers > 1; i < workers; i++) all += sh->out[i].ops;
  printf("LAB end %s %d %llu\n", load->name, workers, (unsigned long long)all);
  printf("LAB rate %s %d", load->name, workers);
  for (int i = 0; i < workers; i++) printf(" %.0f", sh->out[i].ops * 1e9 / (sh->out[i].ns + 1.0));
  printf("\n");
  fflush(stdout);
}

// Blocks of five instructions, no two alike, each of which goes on to the next: page after page, each ends with a return.
static void write_code(void) {
  code_fd = memfd_create("lab", 0);
  if (code_fd < 0) die("memfd_create");
  uint32_t r = 1;
  for (int page = 0; page < 16 * MOST; page++) {
    uint8_t p[PAGE] = {0};
    size_t at = 0;
    code_blocks = 0;
    while (at + 24 < PAGE) {
      r = r * 1664525 + 1013904223;
      p[at] = 0x05;  // add eax, imm32
      memcpy(p + at + 1, &r, 4);
      p[at + 5] = 0x81;  // xor ecx, imm32
      p[at + 6] = 0xf1;
      memcpy(p + at + 7, &r, 4);
      p[at + 11] = 0x89;  // mov edx, eax
      p[at + 12] = 0xc2;
      p[at + 13] = 0x83;  // cmp eax, imm8
      p[at + 14] = 0xf8;
      p[at + 15] = r >> 24;
      p[at + 16] = 0x75;  // jne to the next, which is where it goes otherwise too
      p[at + 17] = 0;
      at += 18;
      code_blocks++;
    }
    p[at] = 0xc3;
    if (write(code_fd, p, PAGE) != PAGE) die("writing code");
  }
}

static int listed(const char *list, const char *name) {
  size_t n = strlen(name);
  for (const char *p = list; p && *p;) {
    const char *end = strchrnul(p, ',');
    if ((size_t)(end - p) == n && !memcmp(p, name, n)) return 1;
    p = *end ? end + 1 : end;
  }
  return 0;
}

int main(int argc, char **argv) {
  if (argc > 1 && !strcmp(argv[1], "leave")) return 0;
  int first = getpid() == 1;
  self_path = first ? "/init" : "/proc/self/exe";
  if (first) {
    mkdir("/proc", 0755);
    mount("proc", "/proc", "proc", 0, 0);
  }
  online = sysconf(_SC_NPROCESSORS_ONLN);
  sh = mmap(0, sizeof *sh, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  if (sh == MAP_FAILED) die("mmap");
  write_code();
  chase = fresh(CHASE * sizeof *chase);
  for (uint32_t i = 0; i < CHASE; i++) chase[i] = (i * 1664525u + 1013904223u) % CHASE;
  const char *ms = getenv("lab_ms"), *only = getenv("lab_only"), *workers = getenv("lab_workers");
  if (!workers) workers = "1,2,4";
  printf("LAB start %d CPUs\n", online);
  for (size_t i = 0; i < sizeof loads / sizeof *loads; i++) {
    load = &loads[i];
    if (only && !listed(only, load->name)) continue;
    for (int n = 1; n <= MOST; n++) {
      char name[4];
      snprintf(name, sizeof name, "%d", n);
      if (listed(workers, name) && (n <= online || getenv("lab_nopin"))) run(n, ms ? atoi(ms) : 400);
    }
  }
  printf("LAB done\n");
  fflush(stdout);
  if (first) {
    sleep(1);
    reboot(RB_AUTOBOOT);
    for (;;) pause();
  }
  return 0;
}
