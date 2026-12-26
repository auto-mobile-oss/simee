// What every thread of some processes sleeps on, and whether that has come true already: a sleeper that nobody woke.
//
//   sleepers <seconds> <pid>...      as root in an x86-64 guest; built with `cc -static`, for scripts/ci/x86-soak.py
//
// It looks twice, that many seconds apart, and stops, traces or signals nobody: that alone can free a thread, since the
// kernel then starts its system call again. It reads /proc and the process's memory, and asks copies of its file
// descriptors (pidfd_getfd) whether they are ready. A line of the first or second look is
//
//   <look> <pid>/<tid> <name> <state> cpu <ticks> switches <n> in <system call> ... [TRUE: <why it shouldn't sleep>]
//
// and `SUSPECT` at the end lists the threads that slept through both looks, without a switch between them, on something true.
// A futex whose word has changed isn't always one: a condition's word changes with each signal, which wakes one waiter of
// several. So each comes with how many threads of its process wait on the same word.
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

#define PIDFD_OPEN 434
#define PIDFD_GETFD 438
#define MOST 4096

struct seen {
  int pid, tid;
  long switches;
  unsigned long nr, a[6];
  char why[160];
};
static struct seen looks[2][MOST];
static int count[2];

static int slurp(const char *path, char *to, size_t size) {
  int fd = open(path, O_RDONLY | O_CLOEXEC);
  if (fd < 0) {
    to[0] = 0;
    return -1;
  }
  size_t have = 0;
  ssize_t n;
  while (have < size - 1 && (n = read(fd, to + have, size - 1 - have)) > 0) have += (size_t)n;
  close(fd);
  to[have] = 0;
  return (int)have;
}

static int memory(int pid, unsigned long at, void *to, size_t size) {
  char path[64];
  snprintf(path, sizeof path, "/proc/%d/mem", pid);
  int fd = open(path, O_RDONLY | O_CLOEXEC);
  if (fd < 0) return 0;
  ssize_t n = pread64(fd, to, size, (off64_t)at);
  close(fd);
  return n == (ssize_t)size;
}

// What `poll` says of the process's descriptor `fd`: its ready events, or -1 where it can't be asked.
static int ready(int pidfd, int fd, short events) {
  int copy = (int)syscall(PIDFD_GETFD, pidfd, fd, 0);
  if (copy < 0) return -1;
  struct pollfd p = {copy, events, 0};
  int n = poll(&p, 1, 0);
  close(copy);
  return n > 0 ? p.revents : n;
}

static void what_fd(int pid, int fd, char *to, size_t size) {
  char path[64];
  snprintf(path, sizeof path, "/proc/%d/fd/%d", pid, fd);
  ssize_t n = readlink(path, to, size - 1);
  to[n < 0 ? 0 : n] = 0;
}

static double now(clockid_t clock) {
  struct timespec t;
  clock_gettime(clock, &t);
  return (double)t.tv_sec + (double)t.tv_nsec / 1e9;
}

// How long ago an absolute time in the process's memory was: positive if it has passed.
static int passed(int pid, unsigned long at, clockid_t clock, double *ago) {
  struct timespec t;
  if (!at || !memory(pid, at, &t, sizeof t)) return 0;
  *ago = now(clock) - ((double)t.tv_sec + (double)t.tv_nsec / 1e9);
  return 1;
}

static void epoll_members(int pid, int pidfd, int epfd) {
  char path[64], *text = malloc(1 << 16), *line, *rest;
  snprintf(path, sizeof path, "/proc/%d/fdinfo/%d", pid, epfd);
  if (text && slurp(path, text, 1 << 16) > 0)
    for (line = strtok_r(text, "\n", &rest); line; line = strtok_r(NULL, "\n", &rest)) {
      int fd;
      unsigned events;
      if (sscanf(line, "tfd: %d events: %x", &fd, &events) != 2) continue;
      char is[128];
      what_fd(pid, fd, is, sizeof is);
      int r = ready(pidfd, fd, (short)(events & 0x7fff));
      printf("      of its epoll: %d %s events %x ready %x%s\n", fd, is, events, r, events & (1u << 31) ? " (edge)" : "");
    }
  free(text);
}

static void thread(int look, int pid, int tid, int pidfd) {
  char path[96], text[4096], name[32], wchan[64], *p;
  struct seen s = {.pid = pid, .tid = tid};
  char state = '?';
  unsigned long user = 0, kernel = 0;

  snprintf(path, sizeof path, "/proc/%d/task/%d/comm", pid, tid);
  slurp(path, name, sizeof name);
  name[strcspn(name, "\n")] = 0;
  snprintf(path, sizeof path, "/proc/%d/task/%d/stat", pid, tid);
  if (slurp(path, text, sizeof text) <= 0) return;
  if ((p = strrchr(text, ')'))) sscanf(p + 1, " %c %*d %*d %*d %*d %*d %*u %*u %*u %*u %*u %lu %lu", &state, &user, &kernel);
  snprintf(path, sizeof path, "/proc/%d/task/%d/status", pid, tid);
  slurp(path, text, sizeof text);
  if ((p = strstr(text, "\nvoluntary_ctxt_switches:"))) s.switches = strtol(p + 25, NULL, 10);
  snprintf(path, sizeof path, "/proc/%d/task/%d/wchan", pid, tid);
  slurp(path, wchan, sizeof wchan);
  snprintf(path, sizeof path, "/proc/%d/task/%d/syscall", pid, tid);
  slurp(path, text, sizeof text);
  int fields = sscanf(text, "%lu %lx %lx %lx %lx %lx %lx", &s.nr, &s.a[0], &s.a[1], &s.a[2], &s.a[3], &s.a[4], &s.a[5]);
  printf("%d %d/%d %s %c cpu %lu switches %ld wchan %s ", look + 1, pid, tid, name, state, user + kernel, s.switches, wchan);
  if (fields != 7) {
    text[strcspn(text, "\n")] = 0;
    printf("%s\n", text);
    return;
  }

  int epfd = -1;
  double ago;
  char is[128] = "";
  switch (s.nr) {
    case SYS_futex: {
      int op = (int)s.a[1] & 0x7f;
      uint32_t word = 0, want = (uint32_t)s.a[2];
      int known = memory(pid, s.a[0], &word, sizeof word);
      printf("in futex op %d at %lx wants %x is %x", op, s.a[0], want, word);
      // FUTEX_WAIT and FUTEX_WAIT_BITSET sleep only while the word is what they want.
      if ((op == 0 || op == 9) && known && word != want) snprintf(s.why, sizeof s.why, "the word is %x, not %x", word, want);
      // Only the second's time is absolute.
      if (op == 9 && passed(pid, s.a[3], (int)s.a[1] & 256 ? CLOCK_REALTIME : CLOCK_MONOTONIC, &ago)) {
        printf(" until %+.3f s", -ago);
        if (ago > 0.05) snprintf(s.why, sizeof s.why, "its time was %.3f s ago", ago);
      }
      break;
    }
    case SYS_epoll_wait:
    case SYS_epoll_pwait:
      epfd = (int)s.a[0];
      printf("in epoll_wait of %d for %d ms", epfd, (int)s.a[3]);
      if (ready(pidfd, epfd, POLLIN) > 0) snprintf(s.why, sizeof s.why, "epoll %d has something ready", epfd);
      break;
    case SYS_poll:
    case SYS_ppoll: {
      struct pollfd all[64];
      unsigned long n = s.a[1] < 64 ? s.a[1] : 64;
      printf("in poll of %lu", s.a[1]);
      if (n && memory(pid, s.a[0], all, n * sizeof *all))
        for (unsigned long i = 0; i < n; i++) {
          int r = all[i].fd < 0 ? 0 : ready(pidfd, all[i].fd, all[i].events);
          what_fd(pid, all[i].fd, is, sizeof is);
          printf(" [%d %s events %x ready %x]", all[i].fd, is, (unsigned)all[i].events, (unsigned)r);
          if (r > 0) snprintf(s.why, sizeof s.why, "descriptor %d is ready", all[i].fd);
        }
      break;
    }
    case SYS_read:
    case SYS_recvfrom:
    case SYS_recvmsg:
    case SYS_accept4:
    case SYS_write:
    case SYS_sendto:
    case SYS_sendmsg: {
      int out = s.nr == SYS_write || s.nr == SYS_sendto || s.nr == SYS_sendmsg;
      what_fd(pid, (int)s.a[0], is, sizeof is);
      int r = ready(pidfd, (int)s.a[0], out ? POLLOUT : POLLIN);
      printf("in system call %lu of %d %s ready %x", s.nr, (int)s.a[0], is, (unsigned)r);
      if (r > 0) snprintf(s.why, sizeof s.why, "descriptor %d is ready", (int)s.a[0]);
      break;
    }
    case SYS_clock_nanosleep:
      printf("in clock_nanosleep");
      if (s.a[1] == 1 && passed(pid, s.a[2], (clockid_t)s.a[0], &ago) && ago > 0.05) snprintf(s.why, sizeof s.why, "its time was %.3f s ago", ago);
      break;
    case SYS_ioctl:
      what_fd(pid, (int)s.a[0], is, sizeof is);
      printf("in ioctl %lx of %d %s", s.a[1], (int)s.a[0], is);
      break;
    default:
      printf("in system call %lu %lx %lx %lx", s.nr, s.a[0], s.a[1], s.a[2]);
  }
  printf("%s%s\n", s.why[0] ? " TRUE: " : "", s.why);
  if (look == 0) {
    snprintf(path, sizeof path, "/proc/%d/task/%d/stack", pid, tid);
    if (slurp(path, text, sizeof text) > 0) {
      int lines = 0;
      for (p = strtok(text, "\n"); p && lines < 8; p = strtok(NULL, "\n"), lines++) printf("      %s\n", p);
    }
  }
  if (epfd >= 0) epoll_members(pid, pidfd, epfd);
  // Running, or on its way: no sleeper.
  if (state != 'S' && state != 'D') s.why[0] = 0;
  if (count[look] < MOST) looks[look][count[look]++] = s;
}

static void look_at(int look, int n, char **pids) {
  printf("look %d: %.6f s up, %.6f s since 1970\n", look + 1, now(CLOCK_MONOTONIC), now(CLOCK_REALTIME));
  for (int i = 0; i < n; i++) {
    int pid = atoi(pids[i]);
    char path[64], line[256];
    snprintf(path, sizeof path, "/proc/%d/cmdline", pid);
    slurp(path, line, sizeof line);
    printf("== %d %s\n", pid, line);
    int pidfd = (int)syscall(PIDFD_OPEN, pid, 0);
    if (pidfd < 0) printf("pidfd_open: %s\n", strerror(errno));
    snprintf(path, sizeof path, "/proc/%d/task", pid);
    DIR *d = opendir(path);
    struct dirent *e;
    while (d && (e = readdir(d)))
      if (e->d_name[0] != '.') thread(look, pid, atoi(e->d_name), pidfd);
    if (d) closedir(d);
    if (pidfd >= 0) close(pidfd);
  }
}

int main(int argc, char **argv) {
  if (argc < 3) return 2;
  look_at(0, argc - 2, argv + 2);
  fflush(stdout);
  sleep((unsigned)atoi(argv[1]));
  look_at(1, argc - 2, argv + 2);
  int suspects = 0;
  for (int i = 0; i < count[1]; i++) {
    struct seen *b = &looks[1][i];
    for (int j = 0; b->why[0] && j < count[0]; j++) {
      struct seen *a = &looks[0][j];
      if (a->tid != b->tid || !a->why[0] || a->switches != b->switches || a->nr != b->nr || a->a[0] != b->a[0]) continue;
      int same = 0;
      for (int k = 0; k < count[1]; k++) same += looks[1][k].pid == b->pid && looks[1][k].nr == b->nr && looks[1][k].a[0] == b->a[0];
      printf("SUSPECT %d/%d in system call %lu on %lx, %d waiting there: %s\n", b->pid, b->tid, b->nr, b->a[0], same, b->why);
      suspects++;
    }
  }
  printf("%d suspects\n", suspects);
  return 0;
}
