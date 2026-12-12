// simee's in-device launchctl helper (#2740), linked against libSystem alone.
//
// Started once per booted device and kept, it makes the launchd routine calls the device's own
// `launchctl` makes for the subcommands simee uses, and prints what `launchctl` prints: a call
// takes well under a millisecond, where each `launchctl` spawn costs about 200 ms. Requests come
// on stdin and answers go to stdout, framed as `sim_core::launchctl_helper` says (a 4-byte
// little-endian length, then the body). The helper exits at stdin's EOF, so it never outlives the
// simee process that started it.
//
// The routine numbers and messages are `launchctl`'s own on iOS 27.2, read with an interposer on
// `_xpc_pipe_interface_routine` (issue #2740): getenv 820, setenv and unsetenv 819, list 815,
// print-disabled 828, a job's lookup 712, enable 808, disable 809, bootout 801. Anything it doesn't
// recognize, and any reply it can't print the way `launchctl` would, is answered `S`: simee then
// spawns `launchctl` as before. The private symbols are looked up at start; a missing one is
// answered `U` in place of the hello.
#include <dlfcn.h>
#include <errno.h>
#include <mach/mach.h>
#include <signal.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>
#include <xpc/xpc.h>

#define MAX_FRAME (4u << 20)
#define SHMEM_SIZE (1u << 20)

extern mach_port_t bootstrap_port;
typedef void *xpc_pipe_t;
typedef xpc_pipe_t (*pipe_create_fn)(mach_port_t port, uint64_t flags);
typedef int (*routine_fn)(xpc_pipe_t pipe, uint64_t routine, xpc_object_t msg, xpc_object_t *reply, uint64_t flags);

static routine_fn routine;
static xpc_pipe_t pipe_;

// A growable buffer for one answer's stdout or stderr.
typedef struct {
  char *p;
  size_t len, cap;
} buf_t;

static int put(buf_t *b, const char *s, size_t n) {
  if (b->len + n > b->cap) {
    size_t cap = b->cap ? b->cap : 4096;
    while (cap < b->len + n) cap *= 2;
    char *p = realloc(b->p, cap);
    if (!p) return -1;
    b->p = p;
    b->cap = cap;
  }
  memcpy(b->p + b->len, s, n);
  b->len += n;
  return 0;
}

static int putf(buf_t *b, const char *fmt, ...) __attribute__((format(printf, 2, 3)));
static int putf(buf_t *b, const char *fmt, ...) {
  char line[1024];
  va_list ap;
  va_start(ap, fmt);
  int n = vsnprintf(line, sizeof line, fmt, ap);
  va_end(ap);
  if (n < 0) return -1;
  if ((size_t)n >= sizeof line) {
    char *big = malloc((size_t)n + 1);
    if (!big) return -1;
    va_start(ap, fmt);
    vsnprintf(big, (size_t)n + 1, fmt, ap);
    va_end(ap);
    int r = put(b, big, (size_t)n);
    free(big);
    return r;
  }
  return put(b, line, (size_t)n);
}

static int write_all(const void *p, size_t n) {
  const char *c = p;
  while (n) {
    ssize_t w = write(STDOUT_FILENO, c, n);
    if (w < 0 && errno == EINTR) continue;
    if (w <= 0) return -1;
    c += w;
    n -= (size_t)w;
  }
  return 0;
}

static int read_all(void *p, size_t n) {
  char *c = p;
  while (n) {
    ssize_t r = read(STDIN_FILENO, c, n);
    if (r < 0 && errno == EINTR) continue;
    if (r <= 0) return -1;
    c += r;
    n -= (size_t)r;
  }
  return 0;
}

// One answer frame: `tag`, then (for `R`) stdout's length and stdout, then `rest`.
static void send_answer(char tag, const buf_t *out, const char *rest, size_t rest_len) {
  uint32_t out_len = out ? (uint32_t)out->len : 0;
  uint32_t body = 1 + (tag == 'R' ? 4 + out_len : 0) + (uint32_t)rest_len;
  unsigned char head[9];
  size_t h = 0;
  for (int i = 0; i < 4; i++) head[h++] = (unsigned char)(body >> (8 * i));
  head[h++] = (unsigned char)tag;
  if (tag == 'R')
    for (int i = 0; i < 4; i++) head[h++] = (unsigned char)(out_len >> (8 * i));
  if (write_all(head, h) || (out_len && write_all(out->p, out_len)) || (rest_len && write_all(rest, rest_len))) _exit(0);
}

static void stock(const char *why) { send_answer('S', NULL, why, strlen(why)); }

static void ran(const buf_t *out, const buf_t *err) { send_answer('R', out, err->p, err->len); }

// One routine call; the reply, or NULL when the pipe failed (then the call is the stock tool's).
static xpc_object_t call(uint64_t number, xpc_object_t msg) {
  xpc_object_t reply = NULL;
  int rc = routine(pipe_, number, msg, &reply, 2);
  xpc_release(msg);
  if (rc != 0 || !reply || xpc_get_type(reply) != XPC_TYPE_DICTIONARY) {
    if (reply) xpc_release(reply);
    return NULL;
  }
  return reply;
}

static xpc_object_t message(uint64_t type, uint64_t handle) {
  xpc_object_t m = xpc_dictionary_create(NULL, NULL, 0);
  xpc_dictionary_set_uint64(m, "handle", handle);
  xpc_dictionary_set_uint64(m, "type", type);
  return m;
}

static int64_t reply_error(xpc_object_t reply) { return xpc_dictionary_get_int64(reply, "error"); }

static void getenv_(const char *key) {
  xpc_object_t m = message(7, 0);
  xpc_dictionary_set_string(m, "envvar", key);
  xpc_object_t r = call(820, m);
  if (!r) { stock("getenv: the routine failed"); return; }
  buf_t out = {0}, err = {0};
  int64_t e = reply_error(r);
  const char *v = xpc_dictionary_get_string(r, "value");
  // An unset variable is error 3 (ESRCH), and launchctl prints nothing for it.
  if (e != 0 && e != ESRCH) {
    xpc_release(r);
    { stock("getenv: launchd answered an error"); return; }
  }
  if (e == 0 && v) putf(&out, "%s\n", v);
  xpc_release(r);
  ran(&out, &err);
  free(out.p);
}

// `setenv k v [k v ...]` (`unset` false) or `unsetenv k` (`unset` true): one routine call.
static void setenv_(char **kv, int n, int unset) {
  xpc_object_t m = message(7, 0);
  xpc_object_t vars = xpc_dictionary_create(NULL, NULL, 0);
  for (int i = 0; i < n; i += unset ? 1 : 2) {
    if (unset) {
      xpc_object_t null = xpc_null_create();
      xpc_dictionary_set_value(vars, kv[i], null);
      xpc_release(null);
    } else {
      xpc_dictionary_set_string(vars, kv[i], kv[i + 1]);
    }
  }
  xpc_dictionary_set_value(m, "envvars", vars);
  xpc_release(vars);
  xpc_object_t r = call(819, m);
  if (!r) { stock("setenv: the routine failed"); return; }
  int64_t e = reply_error(r);
  xpc_release(r);
  if (e != 0) { stock("setenv: launchd answered an error"); return; }
  buf_t out = {0}, err = {0};
  ran(&out, &err);
}

static void list(void) {
  xpc_object_t r = call(815, message(7, 0));
  if (!r) { stock("list: the routine failed"); return; }
  xpc_object_t services = xpc_dictionary_get_value(r, "services");
  if (reply_error(r) != 0 || !services || xpc_get_type(services) != XPC_TYPE_DICTIONARY) {
    xpc_release(r);
    { stock("list: launchd answered no services"); return; }
  }
  __block buf_t out = {0};
  buf_t err = {0};
  __block int failed = put(&out, "PID\tStatus\tLabel\n", 17);
  xpc_dictionary_apply(services, ^bool(const char *label, xpc_object_t job) {
    if (xpc_get_type(job) != XPC_TYPE_DICTIONARY) return true;
    int64_t pid = xpc_dictionary_get_int64(job, "pid");
    // A wait status, printed as launchctl does: the exit code, or the signal negated.
    int64_t raw = xpc_dictionary_get_int64(job, "status");
    int64_t status = (raw & 0x7f) == 0 ? (raw >> 8) & 0xff : (raw & 0x7f) != 0x7f ? -(raw & 0x7f) : raw;
    if (pid > 0)
      failed |= putf(&out, "%lld\t%lld\t%s\n", (long long)pid, (long long)status, label);
    else
      failed |= putf(&out, "-\t%lld\t%s\n", (long long)status, label);
    return true;
  });
  xpc_release(r);
  if (failed) {
    free(out.p);
    { stock("list: out of memory"); return; }
  }
  ran(&out, &err);
  free(out.p);
}

static void print_disabled(void) {
  void *region = mmap(NULL, SHMEM_SIZE, PROT_READ | PROT_WRITE, MAP_ANON | MAP_SHARED, -1, 0);
  if (region == MAP_FAILED) { stock("print-disabled: no buffer"); return; }
  xpc_object_t shmem = xpc_shmem_create(region, SHMEM_SIZE);
  if (!shmem) {
    munmap(region, SHMEM_SIZE);
    { stock("print-disabled: no shared memory"); return; }
  }
  xpc_object_t m = message(1, 0);
  xpc_dictionary_set_bool(m, "disabled", true);
  xpc_dictionary_set_value(m, "shmem", shmem);
  xpc_release(shmem);
  xpc_object_t r = call(828, m);
  if (!r) {
    munmap(region, SHMEM_SIZE);
    { stock("print-disabled: the routine failed"); return; }
  }
  int64_t e = reply_error(r);
  uint64_t written = xpc_dictionary_get_uint64(r, "bytes-written");
  xpc_release(r);
  if (e != 0 || written == 0 || written > SHMEM_SIZE) {
    munmap(region, SHMEM_SIZE);
    { stock("print-disabled: launchd answered no listing"); return; }
  }
  buf_t out = {region, (size_t)written, (size_t)written}, err = {0};
  ran(&out, &err);
  munmap(region, SHMEM_SIZE);
}

// `disable`, `enable` or `bootout` of `system/<label>`. launchctl looks the job up in the system
// domain (type 1, handle 0) and then in the user's (type 2, handle uid), and sends the change to
// the domain that has it, warning when that is the user's; a job neither has goes to the system
// domain (an override for a job not loaded yet).
static void job(const char *verb, const char *label) {
  uint64_t type = 1, handle = 0;
  int in_user = 0;
  xpc_object_t m = message(1, 0);
  xpc_dictionary_set_string(m, "name", label);
  xpc_object_t r = call(712, m);
  if (!r) { stock("lookup: the routine failed"); return; }
  int64_t e = reply_error(r);
  xpc_release(r);
  if (e != 0) {
    uint64_t uid = getuid();
    m = message(2, uid);
    xpc_dictionary_set_string(m, "name", label);
    r = call(712, m);
    if (!r) { stock("lookup: the routine failed"); return; }
    if (reply_error(r) == 0) {
      type = 2;
      handle = uid;
      in_user = 1;
    }
    xpc_release(r);
  }
  buf_t out = {0}, err = {0};
  if (in_user) putf(&err, "Warning: Please switch to user/foreground/%s service identifier (rdar://78126471)\n", label);
  m = message(type, handle);
  xpc_dictionary_set_string(m, "name", label);
  uint64_t number;
  if (!strcmp(verb, "bootout")) {
    number = 801;
    xpc_dictionary_set_bool(m, "no-einprogress", true);
    xpc_dictionary_set_bool(m, "wait", false);
  } else {
    number = !strcmp(verb, "enable") ? 808 : 809;
    xpc_object_t names = xpc_array_create(NULL, 0);
    xpc_array_set_string(names, XPC_ARRAY_APPEND, label);
    xpc_dictionary_set_value(m, "names", names);
    xpc_release(names);
  }
  r = call(number, m);
  if (!r) {
    free(err.p);
    { stock("change: the routine failed"); return; }
  }
  e = reply_error(r);
  xpc_release(r);
  if (e != 0) {
    const char *what = (int)e > 0 && e < ELAST + 1 ? strerror((int)e) : "error";
    if (!strcmp(verb, "bootout"))
      putf(&err, "Boot-out failed: %lld: %s\n", (long long)e, what);
    else
      putf(&err, "Could not %s %s: %lld: %s\n", verb, label, (long long)e, what);
  }
  ran(&out, &err);
  free(err.p);
}

static void serve(char **a, int n) {
  if (n == 2 && !strcmp(a[0], "getenv") && a[1][0]) { getenv_(a[1]); return; }
  if (n == 2 && !strcmp(a[0], "unsetenv") && a[1][0]) { setenv_(a + 1, 1, 1); return; }
  if (n >= 3 && n % 2 == 1 && !strcmp(a[0], "setenv")) {
    for (int i = 1; i < n; i += 2)
      if (!a[i][0]) { stock("setenv: an empty name"); return; }
    { setenv_(a + 1, n - 1, 0); return; }
  }
  if (n == 1 && !strcmp(a[0], "list")) { list(); return; }
  if (n == 2 && !strcmp(a[0], "print-disabled") && !strcmp(a[1], "system")) { print_disabled(); return; }
  if (n == 2 && (!strcmp(a[0], "disable") || !strcmp(a[0], "enable") || !strcmp(a[0], "bootout")) &&
      !strncmp(a[1], "system/", 7) && a[1][7] && !strchr(a[1] + 7, '/'))
    { job(a[0], a[1] + 7); return; }
  stock("not a command the helper serves");
}

int main(void) {
  signal(SIGPIPE, SIG_IGN);
  pipe_create_fn create = (pipe_create_fn)dlsym(RTLD_DEFAULT, "xpc_pipe_create_from_port");
  routine = (routine_fn)dlsym(RTLD_DEFAULT, "_xpc_pipe_interface_routine");
  const char *missing = !create ? "xpc_pipe_create_from_port" : !routine ? "_xpc_pipe_interface_routine" : NULL;
  if (!missing && !(pipe_ = create(bootstrap_port, 0))) missing = "a pipe to the device's launchd";
  if (missing) {
    send_answer('U', NULL, missing, strlen(missing));
    return 0;
  }
  send_answer('H', NULL, "1", 1);
  for (;;) {
    unsigned char head[4];
    if (read_all(head, 4)) return 0;
    uint32_t len = (uint32_t)head[0] | (uint32_t)head[1] << 8 | (uint32_t)head[2] << 16 | (uint32_t)head[3] << 24;
    if (len == 0 || len > MAX_FRAME) return 0;
    char *body = malloc((size_t)len + 1);
    if (!body || read_all(body, len)) return 0;
    body[len] = 0;
    // The arguments, NUL-separated: a pointer to each.
    int n = 1;
    for (uint32_t i = 0; i < len; i++) n += body[i] == 0;
    char **args = calloc((size_t)n, sizeof *args);
    if (!args) return 0;
    args[0] = body;
    for (uint32_t i = 0, k = 1; i < len; i++)
      if (body[i] == 0) args[k++] = body + i + 1;
    serve(args, n);
    free(args);
    free(body);
  }
}
