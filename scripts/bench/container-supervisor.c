// Trial only (#210): answers the system calls Android needs and a container without host root can't make.
// It stands in for the container's helper (container-supervisor HELPER REQUEST...):
//   become-root  starts the supervisor, which is root of the container's user namespace, outside its pid namespace
//   pivot        installs the seccomp filter and hands its listener to the supervisor, then runs the real helper
//   the rest     goes to the real helper as it is
// What it answers: init's mount of /proc (the launcher's stays) and of /sys, of bpf (a tmpfs) and of a loop device (a bind of
// the APEX unpacked under /simee/apex); the loop ioctls; bpf(), with maps, programs and pins kept here and run by nobody;
// raised limits and priorities. Everything else goes on to the kernel, which decides as before: this is no security boundary.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/audit.h>
#include <linux/bpf.h>
#include <linux/filter.h>
#include <linux/loop.h>
#include <linux/seccomp.h>
#include <poll.h>
#include <sched.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/timerfd.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#if defined(__x86_64__)
#define ARCH AUDIT_ARCH_X86_64
#else
#define ARCH AUDIT_ARCH_AARCH64
#endif
#define LOOPS 128
#define say(...) (fprintf(stderr, "supervisor: " __VA_ARGS__), fputc('\n', stderr))

static int proc_fd, listener;
static char backing[LOOPS][256];

static void die(const char *what) { perror(what); exit(1); }

// ---- The caller's memory, files and descriptors, by its pid on the host.
// arm64 Android tags its pointers in the top byte.
#define UNTAG(at) ((at) & 0x00ffffffffffffffull)
static int rd(int pid, uint64_t at, void *to, size_t n) {
  char p[40];
  snprintf(p, sizeof p, "%d/mem", pid);
  int fd = openat(proc_fd, p, O_RDONLY | O_CLOEXEC);
  ssize_t got = fd < 0 ? -1 : pread(fd, to, n, (off_t)UNTAG(at));
  if (fd >= 0) close(fd);
  return got == (ssize_t)n ? 0 : -1;
}
static int wr(int pid, uint64_t at, const void *from, size_t n) {
  char p[40];
  snprintf(p, sizeof p, "%d/mem", pid);
  int fd = openat(proc_fd, p, O_WRONLY | O_CLOEXEC);
  ssize_t put = fd < 0 ? -1 : pwrite(fd, from, n, (off_t)UNTAG(at));
  if (fd >= 0) close(fd);
  return put == (ssize_t)n ? 0 : -1;
}
static void rd_str(int pid, uint64_t at, char *to, size_t n) {
  size_t i = 0;
  for (; at && i < n - 1; i++)
    if (rd(pid, at + i, to + i, 1) || !to[i]) break;
  to[i] = 0;
}
static int fd_path(int pid, int fd, char *to, size_t n) {
  char p[60];
  snprintf(p, sizeof p, "%d/fd/%d", pid, fd);
  ssize_t got = readlinkat(proc_fd, p, to, n - 1);
  if (got < 0) return -1;
  to[got] = 0;
  return 0;
}
static int open_in(int pid, const char *path, int flags, int mode) {
  char p[PATH_MAX];
  snprintf(p, sizeof p, "%d/root%s", pid, path);
  return openat(proc_fd, p, flags | O_CLOEXEC, mode);
}
static int give_fd(uint64_t id, int fd, int cloexec) {
  struct seccomp_notif_addfd a = {.id = id, .srcfd = (uint32_t)fd, .newfd_flags = cloexec ? O_CLOEXEC : 0};
  int got = ioctl(listener, SECCOMP_IOCTL_NOTIF_ADDFD, &a);
  int e = errno;
  close(fd);
  return got < 0 ? -e : got;
}

// Runs `job` in the mount namespace of `pid`; returns 0 or a negative errno.
static int in_mounts_of(int pid, int (*job)(void *), void *arg) {
  char p[40];
  snprintf(p, sizeof p, "%d/ns/mnt", pid);
  int ns = openat(proc_fd, p, O_RDONLY | O_CLOEXEC);
  if (ns < 0) return -errno;
  pid_t c = fork();
  if (!c) _exit(setns(ns, CLONE_NEWNS) ? errno : job(arg) ? errno : 0);
  close(ns);
  int st = 0;
  if (c < 0 || waitpid(c, &st, 0) < 0) return -errno;
  return WIFEXITED(st) ? -WEXITSTATUS(st) : -EIO;
}

// ---- Loop devices: files with a slot each, and what Android writes about them under /sys/block.
static int put(const char *path, const char *text) {
  int fd = open(path, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0644);
  if (fd < 0) return -1;
  ssize_t n = write(fd, text, strlen(text));
  close(fd);
  return n < 0 ? -1 : 0;
}
// init's own /sys, writable for its control groups, which the launcher's isn't, with the loop devices' settings in it.
static int sys_job(void *unused) {
  (void)unused;
  char p[128];
  umask(022);
  if (mount("sysfs", "/sys", "sysfs", 0, NULL)) return -1;
  if (mount("tmpfs", "/sys/block", "tmpfs", MS_NOSUID | MS_NODEV | MS_NOEXEC, "mode=755")) return -1;
  for (int i = 0; i < LOOPS; i++) {
    snprintf(p, sizeof p, "/sys/block/loop%d", i);
    if (mkdir(p, 0755)) return -1;
    strcat(p, "/queue");
    if (mkdir(p, 0755)) return -1;
    size_t n = strlen(p);
    strcpy(p + n, "/read_ahead_kb");
    if (put(p, "128\n")) return -1;
    strcpy(p + n, "/scheduler");
    if (put(p, "none\n")) return -1;
    strcpy(p + n, "/nr_requests");
    if (put(p, "128\n")) return -1;
  }
  return 0;
}
static int stand_ins(void *unused) {
  (void)unused;
  char p[128];
  umask(022);
  if (mkdir("/dev/block", 0755) && errno != EEXIST) return -1;
  if (put("/dev/loop-control", "")) return -1;
  for (int i = 0; i < LOOPS; i++) {
    snprintf(p, sizeof p, "/dev/block/loop%d", i);
    if (put(p, "")) return -1;
  }
  // The container's network namespace has these to itself.
  if (mount("/proc/sys/net", "/proc/sys/net", NULL, MS_BIND, NULL)) return -1;
  if (mount(NULL, "/proc/sys/net", NULL, MS_BIND | MS_REMOUNT | MS_NOSUID | MS_NODEV | MS_NOEXEC, NULL)) return -1;
  // Settings of the host's that the BPF loader must be able to write; a namespace's net/core lacks two of them altogether.
  if (mount("tmpfs", "/proc/sys/net/core", "tmpfs", MS_NOSUID | MS_NODEV | MS_NOEXEC, "mode=755")) return -1;
  static const char *const core[][2] = {{"somaxconn", "4096\n"}, {"bpf_jit_enable", "1\n"}, {"bpf_jit_kallsyms", "1\n"}, {"rmem_max", "212992\n"},
                                        {"wmem_max", "212992\n"}, {"rmem_default", "212992\n"}, {"wmem_default", "212992\n"},
                                        {"xfrm_acq_expires", "3600\n"}, {".unprivileged_bpf_disabled", "0\n"}};
  for (size_t i = 0; i < sizeof core / sizeof *core; i++) {
    snprintf(p, sizeof p, "/proc/sys/net/core/%s", core[i][0]);
    if (put(p, core[i][1])) return -1;
  }
  return mount("/proc/sys/net/core/.unprivileged_bpf_disabled", "/proc/sys/kernel/unprivileged_bpf_disabled", NULL, MS_BIND, NULL);
}
static int slot_of(const char *path) {
  int n = -1;
  char rest;
  if (sscanf(path, "/dev/block/loop%d%c", &n, &rest) != 1 && sscanf(path, "/dev/loop%d%c", &n, &rest) != 1) return -1;
  return n >= 0 && n < LOOPS ? n : -1;
}
static long configure(int pid, int slot, int fd) {
  char path[256];
  if (fd < 0 || fd_path(pid, fd, path, sizeof path)) return -EBADF;
  strcpy(backing[slot], path);
  return 0;
}
static long on_loop(int pid, int fd, uint32_t req, uint64_t arg, int *handled) {
  char path[256];
  if (fd_path(pid, fd, path, sizeof path)) return 0;
  int slot = slot_of(path);
  if (slot < 0 && strcmp(path, "/dev/loop-control")) return 0;
  *handled = 1;
  if (req == LOOP_CTL_ADD) return (long)arg + 1;
  if (req == LOOP_CTL_GET_FREE) {
    for (int i = 0; i < LOOPS; i++)
      if (!backing[i][0]) return i;
    return -ENOSPC;
  }
  if (slot < 0) return -ENOTTY;
  int target = -1;
  switch (req) {
    case LOOP_CONFIGURE: return rd(pid, arg + offsetof(struct loop_config, fd), &target, 4) ? -EFAULT : configure(pid, slot, target);
    case LOOP_SET_FD: return configure(pid, slot, (int)arg);
    case LOOP_CLR_FD: backing[slot][0] = 0; return 0;
    case LOOP_GET_STATUS64: {
      struct loop_info64 li = {0};
      if (!backing[slot][0]) return -ENXIO;
      strcpy((char *)li.lo_crypt_name, "apex:");
      return wr(pid, arg, &li, sizeof li) ? -EFAULT : 0;
    }
    default: return 0;
  }
}

// ---- mount()
struct job { char from[300], to[PATH_MAX]; unsigned long flags; };
static int bind_job(void *a) {
  struct job *j = a;
  if (mount(j->from, j->to, NULL, MS_BIND, NULL)) return -1;
  if (!mount(NULL, j->to, NULL, MS_BIND | MS_REMOUNT | (j->flags & (MS_RDONLY | MS_NODEV | MS_NOEXEC | MS_NOATIME)), NULL)) return 0;
  int e = errno;
  umount2(j->to, MNT_DETACH);
  errno = e;
  return -1;
}
static int bpffs_job(void *a) {
  return mount("bpf", ((struct job *)a)->to, "tmpfs", MS_NOSUID | MS_NODEV | MS_NOEXEC, "mode=1777");
}
static long on_mount(int pid, const __u64 *a, int *handled) {
  char type[32];
  struct job j = {.flags = a[3]};
  rd_str(pid, a[2], type, sizeof type);
  rd_str(pid, a[1], j.to, sizeof j.to);
  if (!(a[3] & (MS_BIND | MS_REMOUNT | MS_MOVE))) {
    if (!strcmp(type, "proc") && !strcmp(j.to, "/proc")) {
      *handled = 1;
      int rc = in_mounts_of(pid, stand_ins, NULL);
      say("init's own /proc: skipped; the stand-ins: %s", strerror(-rc));
      return 0;
    }
    if (!strcmp(type, "sysfs") && !strcmp(j.to, "/sys")) {
      *handled = 1;
      int rc = in_mounts_of(pid, sys_job, NULL);
      say("init's own /sys: %s", strerror(-rc));
      return rc;
    }
    if (!strcmp(type, "bpf")) {
      *handled = 1;
      int rc = in_mounts_of(pid, bpffs_job, &j);
      say("bpf on %s: %s", j.to, strerror(-rc));
      return rc;
    }
  }
  char source[64];
  rd_str(pid, a[0], source, sizeof source);
  int slot = slot_of(source);
  if (slot < 0) return 0;
  *handled = 1;
  snprintf(j.from, sizeof j.from, "/simee/apex%s", backing[slot]);
  int rc = in_mounts_of(pid, bind_job, &j);
  if (rc) say("%s on %s: %s", j.from, j.to, strerror(-rc));
  return rc;
}

// ---- bpf(): objects by id. A descriptor is a memfd named after its id, reopened for each caller, so that access modes and
// the locks Android takes on it work as on the kernel's.
struct entry { struct entry *next; unsigned char *key, *value; };
struct object { int fd, prog; uint32_t type, key, value, max, flags; char name[16]; struct entry *entries; };
static struct object *objects;
static uint32_t count;
static uint32_t attached[64];

static uint32_t new_object(void) {
  objects = realloc(objects, (count + 2) * sizeof *objects);
  struct object *o = &objects[++count];
  memset(o, 0, sizeof *o);
  char name[40];
  snprintf(name, sizeof name, "simee-bpf-%u", count);
  o->fd = memfd_create(name, MFD_CLOEXEC);
  return count;
}
static long give_object(uint64_t id, uint32_t n, uint32_t flags) {
  char p[40];
  snprintf(p, sizeof p, "%d/fd/%d", getpid(), objects[n].fd);
  int mode = flags & BPF_F_RDONLY ? O_RDONLY : flags & BPF_F_WRONLY ? O_WRONLY : O_RDWR;
  int fd = openat(proc_fd, p, mode | O_CLOEXEC);
  return fd < 0 ? -errno : give_fd(id, fd, 1);
}
static uint32_t object_of(int pid, uint32_t fd) {
  char p[100];
  uint32_t n = 0;
  if (fd_path(pid, (int)fd, p, sizeof p) || sscanf(p, "/memfd:simee-bpf-%u", &n) != 1 || n > count) return 0;
  return n;
}
static int is_array(const struct object *o) { return o->type == BPF_MAP_TYPE_ARRAY || o->type == BPF_MAP_TYPE_PERCPU_ARRAY; }
static size_t value_len(const struct object *o) {
  int per_cpu = o->type == BPF_MAP_TYPE_PERCPU_ARRAY || o->type == BPF_MAP_TYPE_PERCPU_HASH || o->type == BPF_MAP_TYPE_LRU_PERCPU_HASH;
  return per_cpu ? (o->value + 7) / 8 * 8 * (size_t)sysconf(_SC_NPROCESSORS_CONF) : o->value;
}
static struct entry **find(struct object *o, const unsigned char *key) {
  struct entry **e = &o->entries;
  while (*e && memcmp((*e)->key, key, o->key)) e = &(*e)->next;
  return e;
}

static long on_map(int pid, uint32_t cmd, const union bpf_attr *a) {
  uint32_t n = object_of(pid, a->map_fd);
  if (!n || objects[n].prog) return -EBADF;
  struct object *o = &objects[n];
  size_t len = value_len(o);
  unsigned char *key = calloc(1, o->key + 8), *value = calloc(1, len + 8);
  long rc = -EFAULT;
  int no_key = cmd == BPF_MAP_GET_NEXT_KEY && !a->key;
  if (!no_key && rd(pid, a->key, key, o->key)) goto out;
  uint32_t index;
  memcpy(&index, key, 4);
  struct entry **e = no_key ? &o->entries : find(o, key);
  switch (cmd) {
    case BPF_MAP_LOOKUP_ELEM:
      rc = -ENOENT;
      if (is_array(o) ? index >= o->max : !*e) break;
      rc = wr(pid, a->value, *e ? (*e)->value : value, len) ? -EFAULT : 0;
      break;
    case BPF_MAP_UPDATE_ELEM:
      if (rd(pid, a->value, value, len)) break;
      rc = is_array(o) && index >= o->max ? -E2BIG : a->flags & BPF_NOEXIST && (*e || is_array(o)) ? -EEXIST : a->flags & BPF_EXIST && !*e && !is_array(o) ? -ENOENT : 0;
      if (rc) break;
      if (!*e) {
        struct entry *fresh = calloc(1, sizeof *fresh);
        fresh->key = key, fresh->value = value;
        *e = fresh;
        return 0;
      }
      memcpy((*e)->value, value, len);
      break;
    case BPF_MAP_DELETE_ELEM:
      rc = is_array(o) ? -EINVAL : *e ? 0 : -ENOENT;
      if (!rc) {
        struct entry *gone = *e;
        *e = gone->next;
        free(gone->key), free(gone->value), free(gone);
      }
      break;
    case BPF_MAP_GET_NEXT_KEY:
      if (is_array(o)) {
        uint32_t next = no_key || index >= o->max ? 0 : index + 1;
        rc = next >= o->max ? -ENOENT : wr(pid, a->next_key, &next, 4) ? -EFAULT : 0;
      } else {
        struct entry *next = no_key || !*e ? o->entries : (*e)->next;
        rc = !next ? -ENOENT : wr(pid, a->next_key, next->key, o->key) ? -EFAULT : 0;
      }
      break;
  }
out:
  free(key), free(value);
  return rc;
}

static long on_bpf(uint64_t id, int pid, uint32_t cmd, uint64_t at, uint32_t size) {
  union bpf_attr a;
  memset(&a, 0, sizeof a);
  if (rd(pid, at, &a, size < sizeof a ? size : sizeof a)) return -EFAULT;
  char path[PATH_MAX];
  switch (cmd) {
    case BPF_MAP_CREATE: {
      uint32_t n = new_object();
      struct object *o = &objects[n];
      o->type = a.map_type, o->key = a.key_size, o->value = a.value_size, o->max = a.max_entries, o->flags = a.map_flags;
      memcpy(o->name, a.map_name, 16);
      // A ring buffer is mapped by its readers: empty, and big enough for its two pages and the data twice.
      if (a.map_type == BPF_MAP_TYPE_RINGBUF && ftruncate(o->fd, 2 * 65536 + 2 * (off_t)a.max_entries)) return -ENOMEM;
      return give_object(id, n, 0);
    }
    case BPF_PROG_LOAD: {
      uint32_t n = new_object();
      objects[n].prog = 1, objects[n].type = a.prog_type;
      memcpy(objects[n].name, a.prog_name, 16);
      return give_object(id, n, 0);
    }
    case BPF_BTF_LOAD: return give_object(id, new_object(), 0);
    case BPF_OBJ_PIN: {
      uint32_t n = object_of(pid, a.bpf_fd);
      if (!n) return -EBADF;
      rd_str(pid, a.pathname, path, sizeof path);
      int fd = open_in(pid, path, O_WRONLY | O_CREAT | O_EXCL, 0600);
      if (fd < 0) return -errno;
      dprintf(fd, "%u", n);
      close(fd);
      return 0;
    }
    case BPF_OBJ_GET: {
      char text[16] = {0};
      rd_str(pid, a.pathname, path, sizeof path);
      int fd = open_in(pid, path, O_RDONLY, 0);
      if (fd < 0) { int e = errno; say("%d: no %s", pid, path); return -e; }
      ssize_t got = read(fd, text, sizeof text - 1);
      close(fd);
      uint32_t n = got > 0 ? (uint32_t)atoi(text) : 0;
      return n && n <= count ? give_object(id, n, a.file_flags) : -EINVAL;
    }
    case BPF_MAP_LOOKUP_ELEM: case BPF_MAP_UPDATE_ELEM: case BPF_MAP_DELETE_ELEM: case BPF_MAP_GET_NEXT_KEY: return on_map(pid, cmd, &a);
    case BPF_PROG_ATTACH: {
      uint32_t n = object_of(pid, a.attach_bpf_fd);
      if (!n) return -EBADF;
      if (a.attach_type < 64) attached[a.attach_type] = n;
      return 0;
    }
    case BPF_PROG_DETACH:
      if (a.attach_type < 64) attached[a.attach_type] = 0;
      return 0;
    case BPF_PROG_QUERY: {
      uint32_t n = a.query.attach_type < 64 ? attached[a.query.attach_type] : 0, used = n ? 1 : 0;
      if (n && a.query.prog_ids && a.query.prog_cnt && wr(pid, a.query.prog_ids, &n, 4)) return -EFAULT;
      return wr(pid, at + offsetof(union bpf_attr, query.prog_cnt), &used, 4) ? -EFAULT : 0;
    }
    case BPF_OBJ_GET_INFO_BY_FD: {
      uint32_t n = object_of(pid, a.info.bpf_fd);
      if (!n) return -EBADF;
      struct object *o = &objects[n];
      struct bpf_map_info m = {.type = o->type, .id = n, .key_size = o->key, .value_size = o->value, .max_entries = o->max, .map_flags = o->flags};
      struct bpf_prog_info g = {.type = o->type, .id = n};
      memcpy(m.name, o->name, 16), memcpy(g.name, o->name, 16);
      uint32_t whole = o->prog ? sizeof g : sizeof m, len = a.info.info_len < whole ? a.info.info_len : whole;
      if (wr(pid, a.info.info, o->prog ? (void *)&g : (void *)&m, len) || wr(pid, at + offsetof(union bpf_attr, info.info_len), &len, 4)) return -EFAULT;
      return 0;
    }
    case BPF_PROG_TEST_RUN: return 0;
    default: say("%d: bpf command %u refused", pid, cmd); return -EPERM;
  }
}

// ---- Limits: as far as this user's own go.
static long on_limit(int pid, int of, int which, uint64_t at) {
  struct rlimit want, have;
  if (rd(pid, at, &want, sizeof want)) return -EFAULT;
  if (prlimit(of ? of : pid, which, NULL, &have)) return 0;
  if (want.rlim_max > have.rlim_max) want.rlim_max = have.rlim_max;
  if (want.rlim_cur > want.rlim_max) want.rlim_cur = want.rlim_max;
  if (prlimit(of ? of : pid, which, &want, NULL)) say("%d: limit %d: %s", pid, which, strerror(errno));
  return 0;
}

// ---- SO_RCVBUFFORCE and SO_SNDBUFFORCE: as much as the plain option gives.
static long on_sockopt(int pid, const __u64 *a) {
  char p[40], text[2048] = {0};
  int size = 0, tgid = pid;
  if (rd(pid, a[3], &size, sizeof size)) return -EFAULT;
  snprintf(p, sizeof p, "%d/status", pid);
  int st = openat(proc_fd, p, O_RDONLY | O_CLOEXEC);
  if (st >= 0 && read(st, text, sizeof text - 1) > 0 && strstr(text, "Tgid:")) tgid = atoi(strstr(text, "Tgid:") + 5);
  if (st >= 0) close(st);
  int pidfd = (int)syscall(__NR_pidfd_open, tgid, 0);
  int fd = pidfd < 0 ? -1 : (int)syscall(__NR_pidfd_getfd, pidfd, (int)a[0], 0);
  int rc = fd < 0 ? -errno : setsockopt(fd, SOL_SOCKET, a[2] == SO_RCVBUFFORCE ? SO_RCVBUF : SO_SNDBUF, &size, sizeof size) ? -errno : 0;
  if (fd >= 0) close(fd);
  if (pidfd >= 0) close(pidfd);
  return rc;
}

static void serve(int sock) {
  char one, control[CMSG_SPACE(sizeof(int))];
  struct iovec io = {&one, 1};
  struct msghdr m = {.msg_iov = &io, .msg_iovlen = 1, .msg_control = control, .msg_controllen = sizeof control};
  if (recvmsg(sock, &m, MSG_CMSG_CLOEXEC) != 1 || !CMSG_FIRSTHDR(&m)) exit(0);
  memcpy(&listener, CMSG_DATA(CMSG_FIRSTHDR(&m)), sizeof listener);
  close(sock);
  say("listening");
  for (;;) {
    struct pollfd p = {.fd = listener, .events = POLLIN};
    if (poll(&p, 1, -1) < 0 && errno != EINTR) die("supervisor: poll");
    if (p.revents & (POLLHUP | POLLERR)) exit(0);
    struct seccomp_notif q = {0};
    if (ioctl(listener, SECCOMP_IOCTL_NOTIF_RECV, &q)) continue;
    int pid = (int)q.pid, nr = q.data.nr, handled = 0;
    const __u64 *a = q.data.args;
    long rc = 0;
    if (nr == __NR_mount) rc = on_mount(pid, a, &handled);
    else if (nr == __NR_ioctl) rc = on_loop(pid, (int)a[0], (uint32_t)a[1], a[2], &handled);
    else if (nr == __NR_bpf) handled = 1, rc = on_bpf(q.id, pid, (uint32_t)a[0], a[1], (uint32_t)a[2]);
    else if (nr == __NR_setpriority) {
      // Lowering a priority works; raising one, even back to normal, takes host root, and Android's Java code throws then.
      handled = 1;
      if (a[0] == PRIO_PROCESS && !a[1]) setpriority(PRIO_PROCESS, (id_t)pid, (int)a[2]);
    } else if (nr == __NR_sched_setscheduler) handled = (a[1] & 0xff) == 1 || (a[1] & 0xff) == 2;  // real time: no
    else if (nr == __NR_timerfd_create) {
      // The clocks that wake a sleeping host (8, 9) take host root: the same ones without that.
      int fd = timerfd_create(a[0] == 8 ? CLOCK_REALTIME : CLOCK_BOOTTIME, (int)(a[1] & TFD_NONBLOCK) | TFD_CLOEXEC);
      handled = 1, rc = fd < 0 ? -errno : give_fd(q.id, fd, (a[1] & TFD_CLOEXEC) != 0);
    } else if (nr == __NR_setsockopt) handled = 1, rc = on_sockopt(pid, a);
    else if (nr == __NR_setrlimit) handled = 1, rc = on_limit(pid, 0, (int)a[0], a[1]);
    else if (nr == __NR_prlimit64 && !a[0] && !a[3]) handled = 1, rc = on_limit(pid, 0, (int)a[1], a[2]);
    struct seccomp_notif_resp r = {.id = q.id};
    if (!handled) r.flags = SECCOMP_USER_NOTIF_FLAG_CONTINUE;
    else if (rc < 0) r.error = (int)rc;
    else r.val = rc;
    ioctl(listener, SECCOMP_IOCTL_NOTIF_SEND, &r);
  }
}

static void send_listener(int sock) {
#define ARG(n) (offsetof(struct seccomp_data, args) + 8 * (n))
#define LOAD(at) BPF_STMT(BPF_LD | BPF_W | BPF_ABS, at)
#define CALL(nr, skip) BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, nr, 0, skip)
#define RET(what) BPF_STMT(BPF_RET | BPF_K, what)
  struct sock_filter f[] = {
      LOAD(offsetof(struct seccomp_data, arch)),
      BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, ARCH, 1, 0),
      RET(SECCOMP_RET_ALLOW),
      LOAD(offsetof(struct seccomp_data, nr)),
      CALL(__NR_ioctl, 5),
      LOAD(ARG(1)),
      BPF_STMT(BPF_ALU | BPF_AND | BPF_K, 0xffffff00),
      BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, 0x4c00, 0, 1),
      RET(SECCOMP_RET_USER_NOTIF),
      RET(SECCOMP_RET_ALLOW),
      CALL(__NR_setpriority, 1),
      RET(SECCOMP_RET_USER_NOTIF),
      CALL(__NR_sched_setscheduler, 1),
      RET(SECCOMP_RET_USER_NOTIF),
      CALL(__NR_prlimit64, 6),
      LOAD(ARG(2)),
      BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, 0, 0, 2),
      LOAD(ARG(2) + 4),
      BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, 0, 1, 0),
      RET(SECCOMP_RET_USER_NOTIF),
      RET(SECCOMP_RET_ALLOW),
      CALL(__NR_setsockopt, 7),
      LOAD(ARG(1)),
      BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SOL_SOCKET, 0, 4),
      LOAD(ARG(2)),
      BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SO_RCVBUFFORCE, 1, 0),
      BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SO_SNDBUFFORCE, 0, 1),
      RET(SECCOMP_RET_USER_NOTIF),
      RET(SECCOMP_RET_ALLOW),
      CALL(__NR_timerfd_create, 4),
      LOAD(ARG(0)),
      BPF_JUMP(BPF_JMP | BPF_JGE | BPF_K, 8, 0, 1),
      RET(SECCOMP_RET_USER_NOTIF),
      RET(SECCOMP_RET_ALLOW),
      CALL(__NR_mount, 1),
      RET(SECCOMP_RET_USER_NOTIF),
      CALL(__NR_bpf, 1),
      RET(SECCOMP_RET_USER_NOTIF),
      CALL(__NR_setrlimit, 1),
      RET(SECCOMP_RET_USER_NOTIF),
      RET(SECCOMP_RET_ALLOW),
  };
  struct sock_fprog prog = {sizeof f / sizeof *f, f};
  int fd = (int)syscall(__NR_seccomp, SECCOMP_SET_MODE_FILTER, SECCOMP_FILTER_FLAG_NEW_LISTENER, &prog);
  if (fd < 0) die("supervisor: seccomp");
  char one = 1, control[CMSG_SPACE(sizeof(int))] = {0};
  struct iovec io = {&one, 1};
  struct msghdr m = {.msg_iov = &io, .msg_iovlen = 1, .msg_control = control, .msg_controllen = sizeof control};
  struct cmsghdr *c = CMSG_FIRSTHDR(&m);
  c->cmsg_level = SOL_SOCKET, c->cmsg_type = SCM_RIGHTS, c->cmsg_len = CMSG_LEN(sizeof(int));
  memcpy(CMSG_DATA(c), &fd, sizeof fd);
  if (sendmsg(sock, &m, 0) != 1) die("supervisor: handing over the listener");
  close(fd);
  close(sock);
  // Nothing of the launcher's stays open in Android: zygote aborts over a descriptor it doesn't know.
  syscall(__NR_close_range, 3, ~0u, 4 /* CLOSE_RANGE_CLOEXEC */);
}

int main(int argc, char **argv) {
  if (argc < 3) return 2;
  if (!strcmp(argv[2], "become-root") && argc > 6) {
    // HELPER become-root --parent P -- COMMAND...: the command runs after a stop here, as root.
    char **next = calloc((size_t)argc + 4, sizeof *next);
    int n = 0;
    for (int i = 1; i < 6; i++) next[n++] = argv[i];
    next[n++] = "/proc/self/exe";
    char self[PATH_MAX] = {0};
    if (readlink("/proc/self/exe", self, sizeof self - 1) < 0) die("supervisor");
    next[n - 1] = self;
    next[n++] = argv[1], next[n++] = "serve";
    for (int i = 6; i < argc; i++) next[n++] = argv[i];
    execv(next[0], next);
  } else if (!strcmp(argv[2], "serve")) {
    int pair[2];
    char text[16];
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, pair)) die("supervisor: socketpair");
    pid_t c = fork();
    if (c < 0) die("supervisor: fork");
    if (!c) {
      close(pair[1]);
      proc_fd = open("/proc", O_PATH | O_DIRECTORY | O_CLOEXEC);
      if (proc_fd < 0) die("supervisor: /proc");
      serve(pair[0]);
    }
    close(pair[0]);
    snprintf(text, sizeof text, "%d", pair[1]);
    setenv("SIMEE_SUPERVISOR", text, 1);
    execvp(argv[3], argv + 3);
  } else {
    if (!strcmp(argv[2], "pivot") && getenv("SIMEE_SUPERVISOR")) send_listener(atoi(getenv("SIMEE_SUPERVISOR")));
    execv(argv[1], argv + 1);
  }
  die("supervisor: exec");
}
