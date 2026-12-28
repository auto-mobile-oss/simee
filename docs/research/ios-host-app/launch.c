// macOS launcher: starts a simulator-built program on a runtime root with a private home and no
// bootstrap port (so it cannot reach the Mac's own daemons). Usage:
//   launch [--host-bootstrap] [--no-cache] [--metal] ROOT HOME PROGRAM [ARGS...]   (extra env: CHILD_NAME=value)
// --metal: also serve Metal to the program. A simulator's Metal is a client of an XPC service that the Mac's
// own MTLSimImplementation.framework implements; this process holds the listener, and the program gets its
// port as a registered Mach port (services.c picks it up). Nothing is registered with launchd.
#include <dlfcn.h>
#include <mach/mach.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <unistd.h>
#include <xpc/xpc.h>
extern void xpc_connection_enable_sim2host_4sim(xpc_connection_t);
extern mach_port_t xpc_endpoint_copy_listener_port_4sim(xpc_endpoint_t);
extern int posix_spawnattr_set_registered_ports_np(posix_spawnattr_t *, mach_port_t[], uint32_t);
extern char **environ;
static char *kv(const char *k, const char *v) { char *s; asprintf(&s, "%s=%s", k, v); return s; }
static pid_t child;
static void onalarm(int s) { (void)s; if (child > 0) kill(child, SIGKILL); }
// Shared surfaces (what a Metal layer draws into) come from IOSurfaceRemoteServer, a class of the Mac's IOSurface.
static mach_port_t serveSurfaces(void) {
  dlopen("/System/Library/Frameworks/IOSurface.framework/IOSurface", RTLD_LAZY); void *o = dlopen("/usr/lib/libobjc.A.dylib", RTLD_LAZY);
  void *(*cls)(const char *) = dlsym(o, "objc_getClass"), *(*sel)(const char *) = dlsym(o, "sel_registerName"), *(*alloc)(void *, void *) = dlsym(o, "objc_msgSend");
  void *(*init)(void *, void *, xpc_connection_t, void *) = dlsym(o, "objc_msgSend"); void *c = cls("IOSurfaceRemoteServer");
  if (!c) { fprintf(stderr, "launch: no IOSurfaceRemoteServer\n"); return MACH_PORT_NULL; }
  xpc_connection_t l = xpc_connection_create(NULL, dispatch_queue_create("surfaces", NULL)); xpc_connection_enable_sim2host_4sim(l);
  static void *server; server = init(alloc(c, sel("alloc")), sel("initWithListener:options:"), l, NULL);
  mach_port_t p = xpc_endpoint_copy_listener_port_4sim(xpc_endpoint_create(l)); fprintf(stderr, "launch: serving surfaces on port 0x%x\n", p); return p;
}
static mach_port_t serveMetal(void) {
  void *m = dlopen("/System/Library/Frameworks/Metal.framework/Metal", RTLD_LAZY), *o = dlopen("/usr/lib/libobjc.A.dylib", RTLD_LAZY);
  void *l = dlopen("/System/Library/PrivateFrameworks/MTLSimImplementation.framework/MTLSimImplementation", RTLD_LAZY);
  void *(*device)(void) = dlsym(m, "MTLCreateSystemDefaultDevice"); void *(*sel)(const char *) = dlsym(o, "sel_registerName");
  uint64_t (*send)(void *, void *) = dlsym(o, "objc_msgSend"); void (*init)(xpc_connection_t, uint64_t, void *) = l ? dlsym(l, "init_with_xpc_connection") : NULL;
  void *d = device ? device() : NULL;
  if (!d || !init) { fprintf(stderr, "launch: no Metal service (%s)\n", l ? "no device or symbol" : dlerror()); return MACH_PORT_NULL; }
  xpc_connection_t c = xpc_connection_create(NULL, dispatch_queue_create("metal", DISPATCH_QUEUE_CONCURRENT));
  xpc_connection_enable_sim2host_4sim(c);
  init(c, send(d, sel("registryID")), NULL);
  mach_port_t p = xpc_endpoint_copy_listener_port_4sim(xpc_endpoint_create(c));
  fprintf(stderr, "launch: serving Metal on port 0x%x\n", p); return p;
}
// The runtime's shader compiler as one more child, with compiler.dylib from this program's directory.
static pid_t compiler;
static mach_port_t serveCompiler(const char *root, const char *self, char **env) {
  mach_port_t rx; mach_port_allocate(mach_task_self(), MACH_PORT_RIGHT_RECEIVE, &rx); mach_port_insert_right(mach_task_self(), rx, rx, MACH_MSG_TYPE_MAKE_SEND);
  char *path, *e[129], *args[2]; int n = 0; asprintf(&path, "%s/System/Library/Frameworks/Metal.framework/XPCServices/MTLCompilerService.xpc/MTLCompilerService", root);
  for (; env[n]; n++) e[n] = strncmp(env[n], "DYLD_INSERT_LIBRARIES=", 22) ? env[n] : "NOTHING=";
  asprintf(&e[n++], "DYLD_INSERT_LIBRARIES=%.*s/compiler.dylib", (int)(strrchr(self, '/') - self), self); e[n] = NULL;
  args[0] = path; args[1] = NULL;
  posix_spawnattr_t a; posix_spawnattr_init(&a); posix_spawnattr_setspecialport_np(&a, MACH_PORT_NULL, TASK_BOOTSTRAP_PORT); posix_spawnattr_set_registered_ports_np(&a, &rx, 1);
  if (posix_spawn(&compiler, path, NULL, &a, args, e)) return MACH_PORT_NULL;
  struct { mach_msg_header_t h; mach_msg_body_t b; mach_msg_port_descriptor_t p; char room[256]; } m = {0};
  kern_return_t r = mach_msg(&m.h, MACH_RCV_MSG | MACH_RCV_TIMEOUT, 0, sizeof m, rx, 8000, 0);
  fprintf(stderr, "launch: shader compiler pid %d, port 0x%x (%d)\n", compiler, r ? 0 : m.p.name, r); return r ? MACH_PORT_NULL : m.p.name;
}
int main(int argc, char **argv) {
  int host = 0, nocache = 0, metal = 0, i = 1;
  for (; i < argc && !strncmp(argv[i], "--", 2); i++) {
    if (!strcmp(argv[i], "--host-bootstrap")) host = 1;
    if (!strcmp(argv[i], "--no-cache")) nocache = 1;
    if (!strcmp(argv[i], "--metal")) metal = 1;
  }
  if (argc - i < 3) { fprintf(stderr, "usage: launch [--host-bootstrap] ROOT HOME PROGRAM ...\n"); return 2; }
  char *root = argv[i], *home = argv[i + 1], **cargv = argv + i + 2;
  char *env[128]; int n = 0; char cache[2048], tmp[2048];
  snprintf(cache, sizeof cache, "%s/System/Library/Caches/com.apple.dyld", root);
  snprintf(tmp, sizeof tmp, "%s/tmp", home);
  env[n++] = kv("DYLD_ROOT_PATH", root);
  if (!nocache) env[n++] = kv("DYLD_SHARED_CACHE_DIR", getenv("SHARED_CACHE") ?: cache);
  env[n++] = kv("SIMULATOR_ROOT", root);
  env[n++] = kv("IPHONE_SIMULATOR_ROOT", root);
  env[n++] = kv("HOME", home);
  env[n++] = kv("CFFIXED_USER_HOME", home);
  env[n++] = kv("TMPDIR", tmp);
  env[n++] = kv("PATH", "/usr/bin:/bin");
  // What CoreSimulator sets for `simctl spawn --standalone`, with no device record behind it.
  env[n++] = kv("SIMULATOR_SHARED_RESOURCES_DIRECTORY", home);
  env[n++] = kv("IPHONE_SHARED_RESOURCES_DIRECTORY", home);
  env[n++] = "SIMULATOR_CAPABILITIES=/Library/Developer/CoreSimulator/Profiles/DeviceTypes/iPhone 17 Pro.simdevicetype/Contents/Resources/capabilities.plist";
  env[n++] = "SIMULATOR_DEVICE_NAME=host";
  env[n++] = "SIMULATOR_UDID=00000000-0000-0000-0000-000000000001";
  env[n++] = "SIMULATOR_MODEL_IDENTIFIER=iPhone18,1";
  env[n++] = "SIMULATOR_PRODUCT_CLASS=V53";
  env[n++] = "SIMULATOR_ARCHS=arm64";
  env[n++] = "SIMULATOR_MAINSCREEN_WIDTH=1206";
  env[n++] = "SIMULATOR_MAINSCREEN_HEIGHT=2622";
  env[n++] = "SIMULATOR_MAINSCREEN_SCALE=3.000000";
  env[n++] = "SIMULATOR_MAINSCREEN_PITCH=460.000000";
  env[n++] = kv("SIMULATOR_RUNTIME_VERSION", getenv("RUNTIME_VERSION") ?: "27.2"); // env.sh reads both from the runtime
  env[n++] = kv("SIMULATOR_RUNTIME_BUILD_VERSION", getenv("RUNTIME_BUILD") ?: "24B8117");
  env[n++] = "CFNETWORK_DISABLE_NSURLSTORAGED_CACHE=1";
  env[n++] = "__CFPREFERENCES_AVOID_DAEMON=1";
  // XPC_NULL_BOOTSTRAP also makes IOSurface pretend, so --metal goes without it (the port below is null anyway).
  if (!host && !metal) env[n++] = "XPC_NULL_BOOTSTRAP=1";
  if (!host) { env[n++] = "XPC_SERVICES_UNAVAILABLE=1"; }
  for (char **e = environ; *e && n < 120; e++)
    if (!strncmp(*e, "CHILD_", 6)) env[n++] = *e + 6;
  env[n] = NULL;
  posix_spawnattr_t a; posix_spawnattr_init(&a);
  if (!host) posix_spawnattr_setspecialport_np(&a, MACH_PORT_NULL, TASK_BOOTSTRAP_PORT);
  if (metal) { mach_port_t p[3] = {serveMetal(), serveCompiler(root, argv[0], env), serveSurfaces()}; if (p[0]) posix_spawnattr_set_registered_ports_np(&a, p, 3); }
  int rc = posix_spawn(&child, cargv[0], NULL, &a, cargv, env);
  if (rc) { fprintf(stderr, "spawn: %s\n", strerror(rc)); return 1; }
  fprintf(stderr, "launch: pid %d\n", child);
  signal(SIGALRM, onalarm);
  alarm(getenv("LAUNCH_TIMEOUT") ? atoi(getenv("LAUNCH_TIMEOUT")) : 20);
  int st; while (waitpid(child, &st, 0) < 0) {}
  if (compiler > 0) kill(compiler, SIGKILL);
  struct rusage ru; getrusage(RUSAGE_CHILDREN, &ru);
  if (WIFSIGNALED(st)) { fprintf(stderr, "launch: signal %d\n", WTERMSIG(st)); return 128 + WTERMSIG(st); }
  fprintf(stderr, "launch: exit %d\n", WEXITSTATUS(st)); return WEXITSTATUS(st);
}
