// Throwaway (#5377).  holes <pid>...  as root in the guest: 16 KB pages of ART's linear alloc whose first 4 KB hold data and
// a later 4 KB is all zero with data after it in the same mapping. Read twice, 2 s apart: a page being copied isn't one.
// ART never gives such memory back, but a big array in it can be zero by nature: compare the arms, don't read one number alone.
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#define MAX 65536
static uint64_t found[2][MAX];
static int zero(const char *p) {
  static const char z[4096];
  return !memcmp(p, z, 4096);
}
static int scan(int pid, uint64_t *out, uint64_t *pages) {
  char path[64], line[512], b[16384];
  snprintf(path, sizeof path, "/proc/%d/maps", pid);
  FILE *maps = fopen(path, "r");
  snprintf(path, sizeof path, "/proc/%d/mem", pid);
  int mem = open(path, O_RDONLY);
  snprintf(path, sizeof path, "/proc/%d/pagemap", pid);
  int pm = open(path, O_RDONLY), n = 0;
  if (!maps || mem < 0 || pm < 0) { perror(path); return -1; }
  *pages = 0;
  while (fgets(line, sizeof line, maps)) {
    unsigned long long lo, hi;
    if (!strstr(line, "LinearAlloc") || sscanf(line, "%llx-%llx rw", &lo, &hi) != 2) continue;
    int pending = 0;  // holes at the end of what has been read: they count once data follows
    for (uint64_t a = lo; a + sizeof b <= hi && n < MAX; a += sizeof b) {
      uint64_t e[4];
      if (pread(pm, e, sizeof e, a / 4096 * 8) != sizeof e) break;
      if (!((e[0] | e[1] | e[2] | e[3]) >> 62)) continue;  // neither present nor swapped
      if (pread(mem, b, sizeof b, a) != sizeof b) continue;
      ++*pages;
      int first = zero(b);
      for (int s = 0; s < 4; s++) {
        if (!zero(b + s * 4096)) pending = 0;
        else if (s && !first && n < MAX) { out[n++] = a + s * 4096; pending++; }
      }
    }
    n -= pending;
  }
  fclose(maps); close(mem); close(pm);
  return n;
}
int main(int argc, char **argv) {
  for (int i = 1; i < argc; i++) {
    int pid = atoi(argv[i]);
    uint64_t pages;
    int a = scan(pid, found[0], &pages);
    if (a < 0) continue;
    if (a) sleep(2);
    int b = a ? scan(pid, found[1], &pages) : 0, both = 0, sub[4] = {0};
    for (int x = 0, y = 0; x < a && y < b;) {
      if (found[0][x] == found[1][y]) {
        both++; sub[found[0][x] >> 12 & 3]++;
        if (both <= 20) printf("HOLE %d %#llx\n", pid, (unsigned long long)found[0][x]);
        x++; y++;
      } else if (found[0][x] < found[1][y]) x++; else y++;
    }
    printf("HOLES %d pages %llu holes %d subpages %d %d %d\n", pid, (unsigned long long)pages, both, sub[1], sub[2], sub[3]);
  }
}
