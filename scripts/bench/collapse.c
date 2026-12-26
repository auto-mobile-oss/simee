// One-off: does MADV_COLLAPSE give a normal user 2 MiB pages in a memfd with Linux's defaults?
#define _GNU_SOURCE
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>
int main(void) {
  const size_t H = 2 << 20, n = 64 * H;
  for (int filled = 0; filled < 3; filled++) {
    int fd = memfd_create("t", 0); if (ftruncate(fd, n)) return 1;
    char *r = mmap(0, n + H, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0), *a = (char *)(((uintptr_t)r + H - 1) & ~(H - 1));
    if (mmap(a, n, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_FIXED, fd, 0) == MAP_FAILED) return 2;
    for (size_t i = 0; filled && i < n; i += filled == 2 ? H : 4096) a[i] = 1;
    struct timespec s, e; clock_gettime(CLOCK_MONOTONIC, &s); errno = 0;
    int rc = madvise(a, n, 25); int err = errno; clock_gettime(CLOCK_MONOTONIC, &e);
    printf("uid %d, %s: %s, %.0f ms for 128 MB\n", getuid(), filled == 0 ? "empty" : filled == 1 ? "filled" : "one page in each 2 MiB", rc ? strerror(err) : "ok", (e.tv_sec - s.tv_sec) * 1e3 + (e.tv_nsec - s.tv_nsec) / 1e6);
    char line[200]; FILE *f = fopen("/proc/self/smaps_rollup", "r"); while (fgets(line, 200, f)) if (strstr(line, "ShmemPmd")) printf("  %s", line); fclose(f);
    munmap(r, n + H); close(fd);
  }
}
