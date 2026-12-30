// Trial only (#210): preloaded into Android's apexd in a container that has no loop devices and may not mount ext4.
// It plays the loop driver's part. A "device" is an empty file whose slot remembers the APEX given to it, and mounting it
// binds that APEX's contents, unpacked beforehand under /simee/apex/<path of the .apex>.
// Raw system calls, so that nothing here depends on symbol lookup.
#include <errno.h>
#include <fcntl.h>
#include <linux/loop.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

#define SLOTS 256
static char backing[SLOTS][256];
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;

// The slot a path like /dev/block/loop7 or /dev/loop7 names, or -1.
static int slot_of(const char *path) {
  if (!path) return -1;
  if (!strncmp(path, "/dev/block/loop", 15)) path += 15;
  else if (!strncmp(path, "/dev/loop", 9)) path += 9;
  else return -1;
  if (*path < '0' || *path > '9') return -1;
  char *end;
  long n = strtol(path, &end, 10);
  return *end || n >= SLOTS ? -1 : (int)n;
}

static int path_of(int fd, char *out, size_t len) {
  char link[64];
  snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
  ssize_t n = readlink(link, out, len - 1);
  if (n < 0) return -1;
  out[n] = 0;
  return 0;
}

__attribute__((constructor)) static void start(void) {
  mkdir("/dev/block", 0755);
  long fd = syscall(__NR_openat, AT_FDCWD, "/dev/loop-control", O_RDWR | O_CREAT | O_CLOEXEC, 0600);
  if (fd >= 0) close((int)fd);
}

static int open_at(const char *path, int flags, int mode) {
  if (slot_of(path) >= 0) flags |= O_CREAT, mode = 0600;
  else if (path && !strncmp(path, "/sys/block/loop", 15)) path = "/dev/null";
  return (int)syscall(__NR_openat, AT_FDCWD, path, flags, mode);
}
int open(const char *path, int flags, ...) {
  va_list a;
  va_start(a, flags);
  int mode = flags & (O_CREAT | O_TMPFILE) ? va_arg(a, int) : 0;
  va_end(a);
  return open_at(path, flags, mode);
}
int __open_2(const char *path, int flags) { return open_at(path, flags, 0); }

static int configure(int slot, int target) {
  char path[256];
  if (target < 0 || path_of(target, path, sizeof path)) { errno = EBADF; return -1; }
  strcpy(backing[slot], path);
  return 0;
}

int ioctl(int fd, int request, ...) {
  va_list a;
  va_start(a, request);
  void *arg = va_arg(a, void *);
  va_end(a);
  char path[256];
  unsigned req = (unsigned)request;
  if ((req >> 8) != 0x4C || path_of(fd, path, sizeof path)) {
    if (req != 0x1261 /* BLKFLSBUF */ || path_of(fd, path, sizeof path) || slot_of(path) < 0) return (int)syscall(__NR_ioctl, fd, req, arg);
    return 0;
  }
  int slot = slot_of(path), rc = 0;
  pthread_mutex_lock(&lock);
  if (req == LOOP_CTL_ADD) rc = (int)(long)arg + 1;
  else if (req == LOOP_CTL_GET_FREE) {
    for (rc = 0; rc < SLOTS && backing[rc][0]; rc++) {}
    if (rc == SLOTS) errno = ENOSPC, rc = -1;
  } else if (slot < 0) errno = ENOTTY, rc = -1;
  else if (req == LOOP_CONFIGURE) rc = configure(slot, (int)((struct loop_config *)arg)->fd);
  else if (req == LOOP_SET_FD) rc = configure(slot, (int)(long)arg);
  else if (req == LOOP_CLR_FD) backing[slot][0] = 0;
  else if (req == LOOP_GET_STATUS64) {
    if (!backing[slot][0]) errno = ENXIO, rc = -1;
    else {
      memset(arg, 0, sizeof(struct loop_info64));
      strcpy((char *)((struct loop_info64 *)arg)->lo_crypt_name, "apex:");
    }
  }
  pthread_mutex_unlock(&lock);
  return rc;
}

int mount(const char *source, const char *target, const char *type, unsigned long flags, const void *data) {
  int slot = slot_of(source);
  if (slot < 0) return (int)syscall(__NR_mount, source, target, type, flags, data);
  char from[300];
  pthread_mutex_lock(&lock);
  snprintf(from, sizeof from, "/simee/apex%s", backing[slot]);
  pthread_mutex_unlock(&lock);
  if (syscall(__NR_mount, from, target, NULL, MS_BIND, NULL)) return -1;
  if (!syscall(__NR_mount, NULL, target, NULL, MS_BIND | MS_REMOUNT | (flags & (MS_RDONLY | MS_NODEV | MS_NOEXEC | MS_NOATIME)), NULL)) return 0;
  int e = errno;
  umount2(target, UMOUNT_NOFOLLOW | MNT_DETACH);
  errno = e;
  return -1;
}
