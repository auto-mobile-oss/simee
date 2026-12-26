// One-off: tile fills and copies on memfd buffers in 4 KiB pages and in 2 MiB pages (MADV_COLLAPSE, no root).
#define _GNU_SOURCE
#include <errno.h>
#include <immintrin.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>
#ifndef MADV_COLLAPSE
#define MADV_COLLAPSE 25
#endif
enum { W = 720, H = 1280, S = W * 4, N = 8, T = 4 };
#define HP (2ul << 20)
static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec * 1e3 + t.tv_nsec / 1e6; }
static uint8_t *buf(int huge, double *ms, int *err) {
  size_t n = (S * H + HP - 1) & ~(HP - 1);
  int fd = memfd_create("t", MFD_CLOEXEC);
  if (fd < 0 || ftruncate(fd, n)) exit(2);
  uint8_t *r = mmap(0, n + HP, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  uint8_t *a = (uint8_t *)(((uintptr_t)r + HP - 1) & ~(HP - 1));
  if (!huge) a += 4096 * 3;
  if (mmap(a, n - (huge ? 0 : 4096 * 3), PROT_READ | PROT_WRITE, MAP_SHARED | MAP_FIXED, fd, 0) == MAP_FAILED) exit(3);
  double t = now();
  *err = huge && madvise(a, n, MADV_COLLAPSE) ? errno : 0;
  *ms = now() - t;
  memset(a, 1, S * H);
  return a;
}
static inline void pre(const uint8_t *p, int n, int w) { for (int i = 0; i < n; i += 64) if (w) __builtin_prefetch(p + i, 1); else __builtin_prefetch(p + i); }
static void fill(uint8_t *d, int w, int h, int v) {
  __m128i p = _mm_set1_epi32(v);
  for (int y = 0; y < h; y++, d += S) {
    if (y + 4 < h) pre(d + 4 * S, w * 4, 1);
    for (int x = 0; x < w * 4; x += 16) _mm_storeu_si128((__m128i *)(d + x), p);
  }
}
static void copy(uint8_t *d, const uint8_t *s, int w, int h) {
  for (int y = 0; y < h; y++, d += S, s += S) {
    if (y + 4 < h) { pre(d + 4 * S, w * 4, 1); pre(s + 4 * S, w * 4, 0); }
    memcpy(d, s, w * 4);
  }
}
static uint8_t **B; static int op, frames; static int next; static pthread_barrier_t bar;
static void *work(void *a) {
  for (int f = 0; f < frames; f++) {
    pthread_barrier_wait(&bar);
    if (!a) __atomic_store_n(&next, 0, __ATOMIC_SEQ_CST);
    pthread_barrier_wait(&bar);
    for (int t; (t = __atomic_fetch_add(&next, 1, __ATOMIC_RELAXED)) < 12 * 20;) {
      int x = t % 12 * 64, y = t / 12 * 64, w = x + 64 > W ? W - x : 64; size_t o = (size_t)y * S + x * 4;
      if (op == 0) fill(B[f % N] + o, w, 64, f); else copy(B[f % N] + o, B[(f + N / 2) % N] + o, w, 64);
    }
  }
  return 0;
}
static double run(uint8_t **b, int o, int threads) {
  pthread_t p[T]; B = b; op = o; frames = 200; pthread_barrier_init(&bar, 0, threads);
  double t = now();
  for (long i = 1; i < threads; i++) pthread_create(&p[i], 0, work, (void *)i);
  work(0);
  for (int i = 1; i < threads; i++) pthread_join(p[i], 0);
  return (now() - t) / frames;
}
int main(void) {
  uint8_t *b[2][N]; double ms, sum = 0; int err = 0, e;
  for (int k = 0; k < 2; k++) for (int i = 0; i < N; i++) { b[k][i] = buf(k, &ms, &e); if (k) sum += ms; if (e) err = e; }
  printf("collapse: %s, %.2f ms a buffer of 4 MB\n", err ? strerror(err) : "ok", sum / N); fflush(stdout);
  system("grep -E 'ShmemHuge|ShmemPmd' /proc/meminfo; cat /sys/kernel/mm/transparent_hugepage/shmem_enabled /sys/kernel/mm/transparent_hugepage/enabled; uname -r; grep -m1 'model name' /proc/cpuinfo");
  for (int th = 1; th <= T; th += T - 1) for (int o = 0; o < 2; o++) {
    double best[2] = {1e9, 1e9}, med[2][9];
    for (int r = 0; r < 9; r++) for (int k = 0; k < 2; k++) { double v = run(b[k ^ (r & 1)], o, th); med[k ^ (r & 1)][r] = v; if (v < best[k ^ (r & 1)]) best[k ^ (r & 1)] = v; }
    for (int k = 0; k < 2; k++) for (int i = 0; i < 9; i++) for (int j = i + 1; j < 9; j++) if (med[k][j] < med[k][i]) { double q = med[k][i]; med[k][i] = med[k][j]; med[k][j] = q; }
    printf("%s, %d threads, ms a frame: 4 KiB %.3f, 2 MiB %.3f, %+.0f%%\n", o ? "copy" : "fill", th, med[0][4], med[1][4], 100 * (med[1][4] / med[0][4] - 1));
  }
}
