// The Mac half of host_app for iOS: serves the GPU to one app built for the simulator, and starts it with no way to reach the
// Mac's own daemons. Nothing is registered with launchd: the app gets the services' ports as registered Mach ports.
//
//   launch CONTROL COMPILER COMPILER_LIBRARY NETWORK K=V... -- PROGRAM [ARG...]
//
// CONTROL is a directory the app can't read, with the three profiles (app.sb, compiler.sb, gpu.sb). This writes there, in
// `ended`, how it went: `exit N`, `signal N`, `unavailable NAME`, `unconfined WHY` or `failed WHY`; and in `app`, the app's PID
// and when it started, which name it together. It ends the app and itself when the process that started it is gone.
//
//   launch --confine PROFILE NETWORK REPORT_FD K=V... -- PROGRAM [ARG...]
//
// is this program again, started by itself: it confines itself, checks that this holds, and becomes PROGRAM.
#include <arpa/inet.h>
#include <dispatch/dispatch.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <libproc.h>
#include <mach/mach.h>
#include <mach/mach_time.h>
#include <pthread.h>
#include <signal.h>
#include <spawn.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>
#include <xpc/xpc.h>

static int ended = -1; // CONTROL/ended, open before this process confines itself
static pid_t app, compiler;
static pthread_mutex_t starting = PTHREAD_MUTEX_INITIALIZER; // held from before a child starts until its PID is above

static void tell(const char *format, ...) {
  va_list v;
  va_start(v, format);
  vdprintf(ended, format, v);
  va_end(v);
}
__attribute__((noreturn)) static void stop(const char *kind, const char *what) {
  tell("%s %s\n", kind, what);
  if (compiler > 0) kill(compiler, SIGKILL);
  if (app > 0) kill(app, SIGKILL);
  _exit(1);
}

static char *text(const char *path) {
  FILE *f = fopen(path, "r");
  if (!f) return NULL;
  static char all[1 << 16];
  size_t n = fread(all, 1, sizeof all - 1, f);
  int whole = feof(f) && !ferror(f);
  fclose(f);
  all[n] = 0;
  return whole ? all : NULL;
}

// Confines this process. What it says when it can't goes to `why`.
static int confined(const char *path, char *why, size_t room) {
  int (*sandbox_init)(const char *, uint64_t, char **) = dlsym(RTLD_DEFAULT, "sandbox_init");
  if (!sandbox_init) {
    snprintf(why, room, "macOS has no sandbox_init");
    return 0;
  }
  char *profile = text(path), *said = NULL;
  if (!profile) {
    snprintf(why, room, "%s can't be read", path);
    return 0;
  }
  if (!sandbox_init(profile, 0, &said)) return 1;
  snprintf(why, room, "the profile didn't load: %s", said ?: strerror(errno));
  return 0;
}

// A profile that loads and stops nothing is no sandbox: try what it has to stop.
static const char *leaks(const char *profile, int network) {
  if (open(profile, O_RDONLY) >= 0) return "a file outside the run's folder could be read";
  if (open(profile, O_WRONLY) >= 0) return "a file outside the run's folder could be written";
  if (!network) {
    struct sockaddr_in to = {.sin_len = sizeof to, .sin_family = AF_INET, .sin_port = htons(9), .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    int s = socket(AF_INET, SOCK_STREAM, 0);
    if (s >= 0 && (!connect(s, (struct sockaddr *)&to, sizeof to) || errno != EPERM)) return "the network could be used";
    if (s >= 0) close(s);
  }
  pid_t p;
  char *args[] = {"/usr/bin/true", NULL}, *none[] = {NULL};
  if (!posix_spawn(&p, args[0], NULL, NULL, args, none)) return "another program could be started";
  if (!kill(getppid(), 0)) return "the process that started it could be signaled";
  return NULL;
}

static int confine(char **v) {
  const char *profile = v[0], *hole;
  int network = atoi(v[1]), report = atoi(v[2]);
  char **env = v + 3, **run = env, why[1024];
  while (*run && strcmp(*run, "--")) run++;
  if (!*run || !run[1]) return 2;
  *run++ = NULL;
  if (!confined(profile, why, sizeof why)) dprintf(report, "unconfined %s\n", why);
  else if ((hole = leaks(profile, network))) dprintf(report, "unconfined %s\n", hole);
  else {
    fcntl(report, F_SETFD, FD_CLOEXEC);
    execve(run[0], run, env);
    dprintf(report, "failed %s: %s\n", run[0], strerror(errno));
  }
  return 1;
}

static void *need(void *library, const char *name) {
  void *p = dlsym(library, name);
  if (!p) stop("unavailable", name);
  return p;
}

// Ends the run when the process that started this one is gone: nobody would read what it leaves, or stop it.
static void watch_parent(void) {
  static dispatch_source_t gone;
  pid_t parent = getppid();
  void (^stop_all)(void) = ^{
    pthread_mutex_lock(&starting);
    stop("failed", "simee ended while it ran");
  };
  gone = dispatch_source_create(DISPATCH_SOURCE_TYPE_PROC, parent, DISPATCH_PROC_EXIT, dispatch_queue_create("parent", NULL));
  if (!gone) stop("failed", "the process that started this one can't be watched");
  dispatch_source_set_event_handler(gone, stop_all);
  dispatch_activate(gone);
  if (parent == 1 || getppid() != parent) stop_all(); // it was gone before the watch began
}

// Writes down the app, whose PID may be another process's once it has ended.
static void name_app(const char *control) {
  char path[1024];
  struct rusage_info_v2 use;
  mach_timebase_info_data_t base;
  snprintf(path, sizeof path, "%s/app", control);
  int f = open(path, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
  if (f < 0 || mach_timebase_info(&base) || proc_pid_rusage(app, RUSAGE_INFO_V2, (rusage_info_t *)&use))
    stop("failed", "the app's process couldn't be written down");
  dprintf(f, "%d %llu\n", app, (uint64_t)((__uint128_t)use.ri_proc_start_abstime * base.numer / base.denom));
  close(f);
}

static void (*sim2host)(xpc_connection_t);
static mach_port_t (*listener_port)(xpc_endpoint_t);
static void *(*class_named)(const char *), *(*selector)(const char *), *message;

static xpc_connection_t listener(const char *name, dispatch_queue_attr_t kind) {
  xpc_connection_t c = xpc_connection_create(NULL, dispatch_queue_create(name, kind));
  sim2host(c);
  return c;
}

// Metal: the simulator's is a client of a service that the Mac's own MTLSimImplementation answers.
static mach_port_t serve_metal(void) {
  void *metal = dlopen("/System/Library/Frameworks/Metal.framework/Metal", RTLD_LAZY);
  void *service = dlopen("/System/Library/PrivateFrameworks/MTLSimImplementation.framework/MTLSimImplementation", RTLD_LAZY);
  if (!service) stop("unavailable", "MTLSimImplementation.framework");
  void *(*device)(void) = need(metal, "MTLCreateSystemDefaultDevice");
  void (*start)(xpc_connection_t, uint64_t, void *) = need(service, "init_with_xpc_connection");
  void *gpu = device();
  if (!gpu) stop("failed", "this Mac's session has no GPU to serve");
  xpc_connection_t c = listener("metal", DISPATCH_QUEUE_CONCURRENT);
  start(c, ((uint64_t (*)(void *, void *))message)(gpu, selector("registryID")), NULL);
  return listener_port(xpc_endpoint_create(c));
}

// Shared surfaces, which a Metal layer draws into: a class of the Mac's IOSurface answers for them.
static mach_port_t serve_surfaces(void) {
  static void *server;
  dlopen("/System/Library/Frameworks/IOSurface.framework/IOSurface", RTLD_LAZY);
  void *class = class_named("IOSurfaceRemoteServer"), *init = selector("initWithListener:options:");
  if (!class || !((char (*)(void *, void *, void *))message)(class, selector("instancesRespondToSelector:"), init))
    stop("unavailable", "-[IOSurfaceRemoteServer initWithListener:options:]");
  xpc_connection_t c = listener("surfaces", NULL);
  void *one = ((void *(*)(void *, void *))message)(class, selector("alloc"));
  server = ((void *(*)(void *, void *, xpc_connection_t, void *))message)(one, init, c, NULL);
  if (!server) stop("failed", "IOSurfaceRemoteServer didn't start");
  return listener_port(xpc_endpoint_create(c));
}

struct child {
  const char *profile, *network;
  char **env, **run;
  mach_port_t *ports;
  uint32_t port_count;
  int waits; // started suspended, until SIGCONT
};

// This program again, which confines itself and becomes the child: its pid, and what it says before it does in *report.
static pid_t start(const char *self, struct child c, int *report) {
  char *args[512], number[16];
  int n = 0, ends[2];
  if (pipe(ends)) stop("failed", "no pipe");
  fcntl(ends[0], F_SETFD, FD_CLOEXEC);
  snprintf(number, sizeof number, "%d", ends[1]);
  args[n++] = (char *)self, args[n++] = "--confine", args[n++] = (char *)c.profile, args[n++] = (char *)c.network, args[n++] = number;
  for (char **e = c.env; *e && n < 400; e++) args[n++] = *e;
  args[n++] = "--";
  for (char **a = c.run; *a && n < 510; a++) args[n++] = *a;
  args[n] = NULL;
  char *none[] = {NULL};
  posix_spawnattr_t how;
  posix_spawn_file_actions_t files;
  posix_spawnattr_init(&how);
  posix_spawn_file_actions_init(&files);
  posix_spawnattr_setflags(&how, POSIX_SPAWN_CLOEXEC_DEFAULT | (c.waits ? POSIX_SPAWN_START_SUSPENDED : 0));
  for (int fd = 0; fd < 3; fd++) posix_spawn_file_actions_addinherit_np(&files, fd);
  posix_spawn_file_actions_addinherit_np(&files, ends[1]);
  // No launchd to ask, so none of the Mac's daemons.
  posix_spawnattr_setspecialport_np(&how, MACH_PORT_NULL, TASK_BOOTSTRAP_PORT);
  int (*registered)(posix_spawnattr_t *, mach_port_t[], uint32_t) = need(RTLD_DEFAULT, "posix_spawnattr_set_registered_ports_np");
  registered(&how, c.ports, c.port_count);
  pid_t pid;
  int wrong = posix_spawn(&pid, self, &files, &how, args, none);
  close(ends[1]);
  if (wrong) stop("failed", strerror(wrong));
  *report = ends[0];
  return pid;
}

static void said(int report) {
  char line[1200];
  ssize_t n = read(report, line, sizeof line - 1);
  if (n <= 0) return; // closed by exec: the child became its program
  line[n] = 0;
  tell("%s", line);
  if (compiler > 0) kill(compiler, SIGKILL);
  if (app > 0) kill(app, SIGKILL);
  _exit(1);
}

// The runtime's shader compiler. It has no launchd to listen with either: the library put into it sends its port here.
// It takes as long to load as an app, so nothing waits for it here: await_compiler does, on a thread of its own.
#define COMPILER_MS 20000
static mach_port_t inbox;
static int compiler_report;
static void start_compiler(const char *self, const char *control, char *program, const char *library, char **env) {
  mach_port_allocate(mach_task_self(), MACH_PORT_RIGHT_RECEIVE, &inbox);
  mach_port_insert_right(mach_task_self(), inbox, inbox, MACH_MSG_TYPE_MAKE_SEND);
  char *own[256], *run[] = {program, NULL}, *profile;
  int n = 0;
  for (char **e = env; *e && n < 250; e++)
    if (strncmp(*e, "DYLD_INSERT_LIBRARIES=", 22)) own[n++] = *e;
  asprintf(&own[n++], "DYLD_INSERT_LIBRARIES=%s", library);
  own[n] = NULL;
  asprintf(&profile, "%s/compiler.sb", control);
  pthread_mutex_lock(&starting);
  compiler =
      start(self, (struct child){.profile = profile, .network = "0", .env = own, .run = run, .ports = &inbox, .port_count = 1},
            &compiler_report);
  pthread_mutex_unlock(&starting);
}
struct message {
  mach_msg_header_t head;
  mach_msg_body_t body;
  mach_msg_port_descriptor_t port;
  char room[256];
};
// The port that the compiler sent, or none within `ms`.
static mach_port_t compiler_port(mach_msg_timeout_t ms) {
  struct message m = {0};
  return mach_msg(&m.head, MACH_RCV_MSG | MACH_RCV_TIMEOUT, 0, sizeof m, inbox, ms, 0) ? MACH_PORT_NULL : m.port.name;
}
// Waits for the compiler's port, then names it to whoever asks at `asked`, for as long as the app runs. The app is the one that
// asks: whatever it sends is thrown away, and it gets that one port. A compiler that doesn't come ends a run only when the app
// asks for it: most apps build no shader.
static void await_compiler(mach_port_t asked) {
  said(compiler_report);
  mach_port_t it = compiler_port(COMPILER_MS);
  struct message m;
  for (;;) {
    memset(&m, 0, sizeof m);
    if (mach_msg(&m.head, MACH_RCV_MSG, 0, sizeof m, asked, MACH_MSG_TIMEOUT_NONE, 0)) continue; // too large: it is gone
    mach_port_t to = m.head.msgh_remote_port;
    int once = MACH_MSGH_BITS_REMOTE(m.head.msgh_bits) == MACH_MSG_TYPE_PORT_SEND_ONCE;
    if (once) m.head.msgh_remote_port = MACH_PORT_NULL;
    mach_msg_destroy(&m.head);
    if (!once) continue;
    if (!it && !(it = compiler_port(0))) stop("failed", "the runtime's shader compiler didn't answer");
    m.head = (mach_msg_header_t){.msgh_bits = MACH_MSGH_BITS_SET(MACH_MSG_TYPE_MOVE_SEND_ONCE, 0, 0, MACH_MSGH_BITS_COMPLEX),
                                 .msgh_size = offsetof(struct message, room),
                                 .msgh_remote_port = to};
    m.body.msgh_descriptor_count = 1;
    m.port = (mach_msg_port_descriptor_t){.name = it, .disposition = MACH_MSG_TYPE_COPY_SEND, .type = MACH_MSG_PORT_DESCRIPTOR};
    if (mach_msg(&m.head, MACH_SEND_MSG | MACH_SEND_TIMEOUT, m.head.msgh_size, 0, 0, 0, 0)) mach_msg_destroy(&m.head);
  }
}

int main(int argc, char **argv) {
  if (argc > 6 && !strcmp(argv[1], "--confine")) return confine(argv + 2);
  if (argc < 7) {
    fprintf(stderr, "usage: launch CONTROL COMPILER COMPILER_LIBRARY NETWORK K=V... -- PROGRAM [ARG...]\n");
    return 2;
  }
  const char *self = argv[0], *control = argv[1], *network = argv[4];
  char path[1024], **env = argv + 5, **run = env, *profile, why[1024];
  while (*run && strcmp(*run, "--")) run++;
  if (!*run || !run[1]) return 2;
  *run++ = NULL;
  snprintf(path, sizeof path, "%s/ended", control);
  ended = open(path, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0600);
  if (ended < 0) {
    perror(path);
    return 2;
  }

  void *objc = dlopen("/usr/lib/libobjc.A.dylib", RTLD_LAZY);
  class_named = need(objc, "objc_getClass"), selector = need(objc, "sel_registerName"), message = need(objc, "objc_msgSend");
  sim2host = need(RTLD_DEFAULT, "xpc_connection_enable_sim2host_4sim"),
  listener_port = need(RTLD_DEFAULT, "xpc_endpoint_copy_listener_port_4sim");
  need(RTLD_DEFAULT, "sandbox_init"); // for `confined`, here and in each child
  watch_parent();
  start_compiler(self, control, argv[2], argv[3], env);
  mach_port_t asked;
  mach_port_allocate(mach_task_self(), MACH_PORT_RIGHT_RECEIVE, &asked);
  mach_port_insert_right(mach_task_self(), asked, asked, MACH_MSG_TYPE_MAKE_SEND);
  mach_port_t ports[3] = {serve_metal(), asked, serve_surfaces()};
  int report;
  asprintf(&profile, "%s/app.sb", control);
  pthread_mutex_lock(&starting);
  app = start(self,
              (struct child){.profile = profile, .network = network, .env = env, .run = run, .ports = ports, .port_count = 3, .waits = 1},
              &report);
  pthread_mutex_unlock(&starting);
  name_app(control);
  // The app is there and hasn't run: from here on this process is what a hostile app could reach, so it is confined too.
  snprintf(path, sizeof path, "%s/gpu.sb", control);
  if (!confined(path, why, sizeof why)) stop("unconfined", why);
  const char *hole = leaks(path, 0);
  if (hole) stop("unconfined", hole);
  dispatch_async(dispatch_queue_create("compiler", NULL), ^{
    await_compiler(asked);
  });
  if (kill(app, SIGCONT)) stop("failed", "the app couldn't be let go");
  said(report);
  int status;
  while (waitpid(app, &status, 0) < 0 && errno == EINTR) {
  }
  if (compiler > 0) kill(compiler, SIGKILL);
  if (WIFSIGNALED(status)) tell("signal %d\n", WTERMSIG(status));
  else tell("exit %d\n", WEXITSTATUS(status));
  return 0;
}
