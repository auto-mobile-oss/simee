// A static arm64 program for the gate (simee#6234): libc start-up, the heap, a large allocation that faults page by
// page, and output. Its system calls are answered by the supervisor, not the host.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <unistd.h>

int main(int argc, char **argv) {
  size_t len = 8 << 20;
  unsigned char *big = malloc(len);
  if (!big) return 1;
  memset(big, 7, len);
  unsigned long sum = 0;
  for (size_t i = 0; i < len; i += 4096) sum += big[i];
  free(big);
  long pid = syscall(SYS_getpid);
  printf("argc=%d arg=%s sum=%lu pid=%ld\n", argc, argc > 1 ? argv[1] : "-", sum, pid);
  return 42;
}
