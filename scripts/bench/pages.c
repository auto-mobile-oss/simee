// One-off, run as root: the same work on memory in pages of 4 KiB to 2 MiB. 4 KiB is there twice, to show the noise.
#define _GNU_SOURCE
#include <emmintrin.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>
enum { W = 720, H = 1280, S = W * 4, N = 8, T = 4, K = 11, R = 11 };
#define HP (2ul << 20)
#define BIG (192ul << 20)
static const int kb[K] = {4, 4, 16, 32, 64, 128, 256, 512, 1024, 2048, 4};
#define D "/sys/kernel/mm/transparent_hugepage/"
static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec * 1e3 + t.tv_nsec / 1e6; }
static void put(const char *p, const char *v) { FILE *f = fopen(p, "w"); if (!f || fputs(v, f) < 0 || fclose(f)) fprintf(stderr, "can't set %s\n", p); }
static long get(int k, const char *n) { char p[200]; long v = -1; snprintf(p, 200, D "hugepages-%dkB/stats/%s", k, n); FILE *f = fopen(p, "r"); if (f) { if (fscanf(f, "%ld", &v) != 1) v = -1; fclose(f); } return v; }
static void only(int k) {
  put(D "shmem_enabled", "never"); put(D "enabled", "never");
  for (int s = 16; s <= 2048; s *= 2) { char p[200]; for (int i = 0; i < 2; i++) { snprintf(p, 200, D "hugepages-%dkB/%s", s, i ? "enabled" : "shmem_enabled"); put(p, s == k ? "always" : "never"); } }
}
static uint8_t *map(size_t n, int shm) {
  uint8_t *r = mmap(0, n + HP, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0), *a = (uint8_t *)(((uintptr_t)r + HP - 1) & ~(HP - 1));
  int fd = -1;
  if (shm && ((fd = memfd_create("t", 0)) < 0 || ftruncate(fd, n))) exit(2);
  if (mmap(a, n, PROT_READ | PROT_WRITE, (shm ? MAP_SHARED : MAP_PRIVATE | MAP_ANONYMOUS) | MAP_FIXED, fd, 0) == MAP_FAILED) exit(3);
  return a;
}
static void fill(uint8_t *d, int w, int h, int v) {
  __m128i p = _mm_set1_epi32(v);
  for (int y = 0; y < h; y++, d += S) {
    if (y + 4 < h) for (int i = 0; i < w * 4; i += 64) __builtin_prefetch(d + 4 * S + i, 1);
    for (int x = 0; x < w * 4; x += 16) _mm_storeu_si128((__m128i *)(d + x), p);
  }
}
static void copy(uint8_t *d, const uint8_t *s, int w, int h) {
  for (int y = 0; y < h; y++, d += S, s += S) {
    if (y + 4 < h) for (int i = 0; i < w * 4; i += 64) { __builtin_prefetch(d + 4 * S + i, 1); __builtin_prefetch(s + 4 * S + i); }
    memcpy(d, s, w * 4);
  }
}
static uint8_t *b[K][N]; static uint64_t *big[K];
static uint8_t **B; static int op, frames = 120, next; static pthread_barrier_t bar;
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
static double tiles(int k, int o) {
  pthread_t p[T]; B = b[k]; op = o; pthread_barrier_init(&bar, 0, T);
  double t = now();
  for (long i = 1; i < T; i++) pthread_create(&p[i], 0, work, (void *)i);
  work(0);
  for (int i = 1; i < T; i++) pthread_join(p[i], 0);
  return (now() - t) / frames * 1000;
}
static volatile uint64_t sink;
static double chase(int k) { // ns a read that depends on the one before, anywhere in 192 MB
  uint64_t at = 0, x = 88172645463325252ull; const int n = 400000; double t = now();
  for (int i = 0; i < n; i++) { x ^= x << 13; x ^= x >> 7; x ^= x << 17; at = big[k][((x + at) % (BIG / 64)) * 8]; }
  sink = at; return (now() - t) * 1e6 / n;
}
static int cmp(const void *a, const void *c) { double x = *(double *)a, y = *(double *)c; return (x > y) - (x < y); }
int main(void) {
  double fault[K]; static double v[3][K][R];
  for (int k = 0; k < K; k++) {
    only(kb[k]); long s0 = get(kb[k], "shmem_alloc"), a0 = get(kb[k], "anon_fault_alloc");
    for (int i = 0; i < N; i++) { b[k][i] = map(4ul << 20, 1); memset(b[k][i], 1, 4ul << 20); }
    double t = now(); big[k] = (uint64_t *)map(BIG, 0); memset(big[k], 0, BIG); fault[k] = now() - t;
    printf("%4d KiB: shared pages made %ld of %d, private %ld of %d, first touch of 192 MB %.0f ms\n", kb[k], kb[k] > 4 ? get(kb[k], "shmem_alloc") - s0 : 0, 32768 / kb[k], kb[k] > 4 ? get(kb[k], "anon_fault_alloc") - a0 : 0, (int)(BIG >> 10) / kb[k], fault[k]);
  }
  for (int r = 0; r < R; r++) for (int i = 0; i < K; i++) { int k = r & 1 ? K - 1 - (i + r) % K : (i + r) % K; v[0][k][r] = tiles(k, 0); v[1][k][r] = tiles(k, 1); v[2][k][r] = chase(k); }
  printf("RESULT size fill_us copy_us random_ns\n");
  for (int k = 0; k < K; k++) { printf("RESULT %d", kb[k]); for (int m = 0; m < 3; m++) { qsort(v[m][k], R, sizeof(double), cmp); printf(" %.1f", v[m][k][R / 2]); } printf("\n"); }
}
