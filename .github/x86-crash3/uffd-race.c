// Throwaway (#5377). The protocol with which ART's concurrent compaction (Apache-2.0, runtime/gc/collector/mark_compact.cc, read in
// android-15.0.0_r1: MapUpdatedLinearAllocPages, CopyIoctl, ConcurrentlyProcessLinearAllocPage) puts linear-alloc pages back, written anew.
// Every word of the space is nonzero all the time. A reader that finds 0 has what an ArtMethod without an entry point would be.
//   uffd-race <page size> <seconds> <readers> <pages in a range> <fix 0|1>
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/userfaultfd.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>
#ifndef UFFD_USER_MODE_ONLY
#define UFFD_USER_MODE_ONLY 1
#endif
#ifndef MREMAP_DONTUNMAP
#define MREMAP_DONTUNMAP 4
#endif
enum { UNPROCESSED, PROCESSING, PROCESSED, MAPPED = 6 };
#define PAGES 512
static size_t P, RANGE;
static int fix, fd;
static uint8_t *space, *shadow;
static _Atomic uint8_t state[PAGES];
static atomic_int in_handler, done = 1, stop, pause_wanted, paused;
static atomic_long zeros, wrong, eexist_first, eexist_inside, faults, reads;
static atomic_long first_bad_at;
static int readers;

static void die(const char *what) { perror(what); _exit(2); }
static void backoff(int i) {
  if (i < 5) sched_yield();
  else { struct timespec t = {0, 10000L * (i > 100 ? 100 : i)}; nanosleep(&t, 0); }
}
// CopyIoctl
static size_t copy(uint8_t *to, uint8_t *from, size_t len) {
  size_t did = 0;
  for (;;) {
    struct uffdio_copy c = {.dst = (uintptr_t)to + did, .src = (uintptr_t)from + did, .len = len - did};
    if (!ioctl(fd, UFFDIO_COPY, &c)) return len;
    if (errno == EAGAIN) { if (c.copy > 0) return did + c.copy; continue; }
    if (errno != EEXIST) { fprintf(stderr, "copy: %s, copied %lld of %zu\n", strerror(errno), (long long)c.copy, len); _exit(3); }
    size_t got = did + (c.copy > 0 ? c.copy : 0);
    atomic_fetch_add(got % P ? &eexist_inside : &eexist_first, 1);
    if (!fix) return got + P;
    // The kernel's page is there, the rest of ours may not be.
    did = got + 4096;
    if (did % P == 0) return did;
  }
}
// MapUpdatedLinearAllocPages
static int map_pages(size_t i, size_t n, int release, int single) {
  size_t first = i, all = n, end = i + n;
  int check = 0;
  while (i < end) {
    size_t run = 0;
    while (run < n && atomic_load(&state[i + run]) == PROCESSED) run++;
    if (!run) {
      if (single) return atomic_load(&state[i]) == MAPPED;
      while (n) {
        int s = atomic_load(&state[i]);
        if (s == PROCESSED) break;
        check |= s > UNPROCESSED && s < MAPPED;
        i++, n--;
      }
    } else {
      size_t got = (copy(space + i * P, shadow + i * P, run * P) + P - 1) / P;
      for (size_t k = 0; k < got; k++) atomic_store(&state[i + k], MAPPED);
      if (single) break;
      i += got, n -= got;
    }
  }
  if (release) {
    if (check)
      for (size_t k = 0; k < all; k++)
        for (int b = 0, s; (s = atomic_load(&state[first + k])) > UNPROCESSED && s < MAPPED;) backoff(b++);
    if (madvise(shadow + first * P, all * P, MADV_DONTNEED)) die("madvise");
  }
  return 1;
}
static void process(size_t i) { // The updater: reads and writes the shadow page.
  for (size_t k = 0; k < P / 8; k += 8) { volatile uint64_t *w = (uint64_t *)(shadow + i * P) + k; *w = *w; }
}
static void fault(size_t i) { // ConcurrentlyProcessLinearAllocPage
  for (int b = 0;;) {
    uint8_t s = atomic_load(&state[i]);
    if (s == MAPPED) return;
    if (s == UNPROCESSED) {
      if (atomic_compare_exchange_strong(&state[i], &s, PROCESSING)) { process(i); atomic_store(&state[i], PROCESSED); }
      continue;
    }
    if (s == PROCESSED && map_pages(i, PAGES - i, 0, 1)) return;
    backoff(b++);
  }
}
static void on_bus(int sig, siginfo_t *info, void *c) {
  (void)c;
  int saved = errno;
  uint8_t *at = info->si_addr;
  if (at < space || at >= space + PAGES * P) { signal(sig, SIG_DFL); return; }
  atomic_fetch_add(&faults, 1);
  atomic_fetch_add(&in_handler, 1);
  if (!atomic_load(&done)) fault((at - space) / P);
  atomic_fetch_sub(&in_handler, 1);
  errno = saved;
}
static uint64_t word(size_t k) { return (k * 0x9e3779b97f4a7c15u) | 1; }
static void *reader(void *arg) {
  uint64_t r = (uintptr_t)arg * 77777 + 1;
  long n = 0;
  while (!atomic_load(&stop)) {
    if (atomic_load(&pause_wanted)) {
      atomic_fetch_add(&paused, 1);
      while (atomic_load(&pause_wanted)) sched_yield();
      atomic_fetch_sub(&paused, 1);
    }
    for (int j = 0; j < 64; j++) {
      r ^= r << 13, r ^= r >> 7, r ^= r << 17;
      size_t k = r % (PAGES * P / 8);
      uint64_t v = *(volatile uint64_t *)(space + k * 8);
      n++;
      if (v != word(k)) {
        if (!atomic_load(&zeros) && !atomic_load(&wrong)) atomic_store(&first_bad_at, k * 8);
        atomic_fetch_add(v ? &wrong : &zeros, 1);
      }
    }
  }
  atomic_fetch_add(&reads, n);
  return 0;
}
int main(int argc, char **argv) {
  if (argc != 6) return 64;
  P = atol(argv[1]);
  double seconds = atof(argv[2]);
  readers = atoi(argv[3]);
  RANGE = atol(argv[4]);
  fix = atoi(argv[5]);
  size_t len = PAGES * P;
  uint8_t *area = mmap(0, 4 * len + (4 << 20), PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
  if (area == MAP_FAILED) die("mmap");
  space = (uint8_t *)(((uintptr_t)area + (2 << 20)) & ~(uintptr_t)((2 << 20) - 1));
  shadow = space + 2 * len;
  fd = syscall(__NR_userfaultfd, O_CLOEXEC | UFFD_USER_MODE_ONLY);
  if (fd < 0) die("userfaultfd");
  struct uffdio_api api = {.api = UFFD_API, .features = UFFD_FEATURE_SIGBUS};
  if (ioctl(fd, UFFDIO_API, &api)) die("api");
  struct sigaction sa = {.sa_sigaction = on_bus, .sa_flags = SA_SIGINFO | SA_NODEFER};
  sigaction(SIGBUS, &sa, 0);
  if (mmap(space, len, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0) == MAP_FAILED) die("space");
  madvise(space, len, MADV_NOHUGEPAGE);
  for (size_t k = 0; k < len / 8; k++) ((uint64_t *)space)[k] = word(k);
  pthread_t t[64];
  for (long i = 0; i < readers; i++) pthread_create(&t[i], 0, reader, (void *)(i + 1));
  struct timespec a, b;
  clock_gettime(CLOCK_MONOTONIC, &a);
  long cycles = 0, bad_cycles = 0;
  do {
    long before = atomic_load(&zeros) + atomic_load(&wrong);
    atomic_store(&pause_wanted, 1);
    while (atomic_load(&paused) < readers) sched_yield();
    for (size_t i = 0; i < PAGES; i++) atomic_store(&state[i], UNPROCESSED);
    struct uffdio_register reg = {.range = {(uintptr_t)space, len}, .mode = UFFDIO_REGISTER_MODE_MISSING};
    if (ioctl(fd, UFFDIO_REGISTER, &reg)) die("register");
    if (mremap(space, len, len, MREMAP_MAYMOVE | MREMAP_FIXED | MREMAP_DONTUNMAP, shadow) != shadow) die("mremap");
    atomic_store(&done, 0);
    atomic_store(&pause_wanted, 0);
    while (atomic_load(&paused)) sched_yield();
    for (size_t at = 0; at < PAGES; at += RANGE) {
      for (size_t i = at; i < at + RANGE; i++) {
        uint8_t s = UNPROCESSED;
        if (atomic_compare_exchange_strong(&state[i], &s, PROCESSING)) { process(i); atomic_store(&state[i], PROCESSED); }
      }
      map_pages(at, RANGE, 1, 0);
    }
    atomic_store(&done, 1);
    while (atomic_load(&in_handler)) sched_yield();
    struct uffdio_range range = {(uintptr_t)space, len};
    if (ioctl(fd, UFFDIO_UNREGISTER, &range)) die("unregister");
    cycles++;
    usleep(2000);
    if (atomic_load(&zeros) + atomic_load(&wrong) != before) {
      bad_cycles++;
      atomic_store(&pause_wanted, 1);
      while (atomic_load(&paused) < readers) sched_yield();
      for (size_t k = 0; k < len / 8; k++) ((uint64_t *)space)[k] = word(k);
      atomic_store(&pause_wanted, 0);
      while (atomic_load(&paused)) sched_yield();
    }
    clock_gettime(CLOCK_MONOTONIC, &b);
  } while (b.tv_sec - a.tv_sec + (b.tv_nsec - a.tv_nsec) / 1e9 < seconds);
  atomic_store(&stop, 1);
  for (int i = 0; i < readers; i++) pthread_join(t[i], 0);
  printf("page %zu readers %d range %zu fix %d: cycles %ld, cycles with a bad read %ld, zero reads %ld, other wrong reads %ld, "
         "first at subpage %ld, faults %ld, EEXIST at a page's start %ld, inside one %ld, reads %ld\n",
         P, readers, RANGE, fix, cycles, bad_cycles, atomic_load(&zeros), atomic_load(&wrong), (atomic_load(&first_bad_at) % (long)P) / 4096,
         atomic_load(&faults), atomic_load(&eexist_first), atomic_load(&eexist_inside), atomic_load(&reads));
  return 0;
}
