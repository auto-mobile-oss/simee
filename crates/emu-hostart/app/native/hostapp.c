// The native half of host_app (simee#4487), built on the host that runs it, the first time it is needed
// (`emu_hostart::app`). It gives every framework native that nothing registered a function that does nothing, so
// classes that call one (Binder, SurfaceControl, InputEventReceiver, ...) work as far as a process with no system
// behind it needs. A native returning a long answers the address of a function that does nothing: framework classes
// keep such longs as native pointers and free them through one another (NativeAllocationRegistry calls the
// "finalizer" long with the "object" long).
//
// No jni.h, which would take a JDK: the few functions used are named by their place in JNI's function table, which
// the JNI specification fixes.
#include <dlfcn.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#if defined(__APPLE__)
#include <mach/mach.h>
#include <malloc/malloc.h>
#else
#include <dirent.h>
#include <fcntl.h>
#include <malloc.h>
#endif
#include <unistd.h>

typedef void *object;
typedef struct { const char *name, *signature; void *function; } method;
typedef void *const **env;

#define EXPORT __attribute__((visibility("default")))
#define JNI(e, slot, result, ...) ((result(*)(env, ##__VA_ARGS__))(*(e))[slot])
#define FIND_CLASS(e) JNI(e, 6, object, const char *)
#define NEW_GLOBAL(e) JNI(e, 21, object, object)
#define STATIC_METHOD(e) JNI(e, 113, void *, object, const char *, const char *)
#define CALL_STATIC(e) JNI(e, 116, object, object, void *, const int64_t *)
#define THROW_NEW(e) JNI(e, 14, int32_t, object, const char *)
#define EXCEPTION_CLEAR(e) JNI(e, 17, void)
#define GET_CHARS(e) JNI(e, 169, const char *, object, uint8_t *)
#define RELEASE_CHARS(e) JNI(e, 170, void, object, const char *)
#define NEW_INTS(e) JNI(e, 179, object, int32_t)
#define SET_INTS(e) JNI(e, 211, void, object, int32_t, int32_t, const int32_t *)
#define REGISTER(e) JNI(e, 215, int32_t, object, const method *, int32_t)
#define EXCEPTION_CHECK(e) JNI(e, 228, uint8_t)

// Whether the class took these functions for its natives.
static uint8_t answer(env e, object owner, const method *m, int32_t n) {
  int32_t r = REGISTER(e)(e, owner, m, n);
  if (EXCEPTION_CHECK(e)(e)) EXCEPTION_CLEAR(e)(e);
  return r == 0;
}

static void nothing(void) {}

// The library of the framework's missing natives (src/stubs.rs), which ART finds by their names: how often each was
// called. An app told that something worked when nothing happened is this approach's main risk, and the counts say where.
static const int32_t *calls;
static int32_t stubs;

// ArtMethod::data_, a native method's function: 16 bytes in on a 64-bit ART 15 and 16.
EXPORT int64_t Java_simee_host_Natives_entry(env e, object c, int64_t art_method) { return *(int64_t *)(art_method + 16); }

// Has the library at path, which ART has loaded, answer pointers with nothing.
EXPORT uint8_t Java_simee_host_Natives_count(env e, object c, object path, int32_t n) {
  const char *p = GET_CHARS(e)(e, path, 0);
  void *library = dlopen(p, RTLD_NOW);
  RELEASE_CHARS(e)(e, path, p);
  void **pointer = library ? dlsym(library, "simee_nothing") : 0;
  calls = library ? dlsym(library, "simee_calls") : 0;
  if (!pointer || !calls) return 0;
  *pointer = (void *)nothing;
  stubs = n;
  return 1;
}

EXPORT object Java_simee_host_Natives_calls(env e, object c) {
  object a = NEW_INTS(e)(e, stubs);
  if (a) SET_INTS(e)(e, a, 0, stubs, calls);
  return a;
}

static int64_t now_ns(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return (int64_t)t.tv_sec * 1000000000 + t.tv_nsec;
}
static int64_t now_ms(void) { return now_ns() / 1000000; }

// Critical natives: no environment, no class.
EXPORT uint8_t Java_simee_host_Natives_oneClock(env e, object c, object clock) {
  method m[] = {{"uptimeMillis", "()J", (void *)now_ms}, {"uptimeNanos", "()J", (void *)now_ns}, {"elapsedRealtime", "()J", (void *)now_ms}, {"elapsedRealtimeNanos", "()J", (void *)now_ns}};
  return answer(e, clock, m, 4);
}

static int64_t cpu_us(clockid_t which) {
  struct timespec t;
  clock_gettime(which, &t);
  return (int64_t)t.tv_sec * 1000000 + t.tv_nsec / 1000;
}
static int64_t thread_us(void) { return cpu_us(CLOCK_THREAD_CPUTIME_ID); }
static int64_t thread_ms(void) { return thread_us() / 1000; }
static int64_t wall_us(void) { return cpu_us(CLOCK_REALTIME); }
static int64_t process_ms(env e, object c) { return cpu_us(CLOCK_PROCESS_CPUTIME_ID) / 1000; }

// Android's users and groups have the same names and numbers (android_filesystem_config.h): those an app may ask for, and
// each app's own. No other name is anyone's.
static int32_t id_for_name(env e, object c, object name) {
  static const struct { const char *name; int32_t id; } ids[] = {
    {"root", 0}, {"system", 1000}, {"radio", 1001}, {"bluetooth", 1002}, {"graphics", 1003}, {"input", 1004}, {"audio", 1005},
    {"camera", 1006}, {"log", 1007}, {"wifi", 1010}, {"adb", 1011}, {"install", 1012}, {"media", 1013}, {"sdcard_rw", 1015},
    {"media_rw", 1023}, {"sdcard_r", 1028}, {"shell", 2000}, {"cache", 2001}, {"net_bt_admin", 3001}, {"net_bt", 3002},
    {"inet", 3003}, {"net_raw", 3004}, {"everybody", 9997}, {"misc", 9998}, {"nobody", 9999},
  };
  const char *n = name ? GET_CHARS(e)(e, name, 0) : 0;
  if (!n) return -1;
  int32_t id = -1;
  for (size_t i = 0; id < 0 && i < sizeof ids / sizeof *ids; i++)
    if (!strcmp(n, ids[i].name)) id = ids[i].id;
  int user, app, end = 0;
  if (*n && strspn(n, "0123456789") == strlen(n)) id = atoi(n);
  else if (id < 0 && sscanf(n, "u%d_a%d%n", &user, &app, &end) == 2 && !n[end] && user >= 0 && user < 1000 && app >= 0 && app < 10000)
    id = user * 100000 + 10000 + app;
  RELEASE_CHARS(e)(e, name, n);
  return id;
}

static int64_t heap(int which) {
#if defined(__APPLE__)
  malloc_statistics_t s;
  malloc_zone_statistics(0, &s);
  return which == 0 ? (int64_t)s.size_allocated : which == 1 ? (int64_t)s.size_in_use : (int64_t)(s.size_allocated - s.size_in_use);
#else
  // Not mallinfo2: glibc has it since 2.33.
  struct mallinfo s = mallinfo();
  return which == 0 ? (int64_t)(unsigned)s.arena + (unsigned)s.hblkhd : which == 1 ? (int64_t)(unsigned)s.uordblks + (unsigned)s.hblkhd : (int64_t)(unsigned)s.fordblks;
#endif
}
static int64_t heap_size(env e, object c) { return heap(0); }
static int64_t heap_used(env e, object c) { return heap(1); }
static int64_t heap_free(env e, object c) { return heap(2); }

static int64_t memory(env e, object c) { return (int64_t)sysconf(_SC_PHYS_PAGES) * sysconf(_SC_PAGESIZE); }

EXPORT uint8_t Java_simee_host_Natives_processFacts(env e, object c, object process, object clock, object debug) {
  method p[] = {{"getUidForName", "(Ljava/lang/String;)I", (void *)id_for_name}, {"getGidForName", "(Ljava/lang/String;)I", (void *)id_for_name},
                {"getElapsedCpuTime", "()J", (void *)process_ms}, {"getTotalMemory", "()J", (void *)memory}};
  // Critical ones, as oneClock's.
  method t[] = {{"currentThreadTimeMillis", "()J", (void *)thread_ms}, {"currentThreadTimeMicro", "()J", (void *)thread_us}, {"currentTimeMicro", "()J", (void *)wall_us}};
  method d[] = {{"getNativeHeapSize", "()J", (void *)heap_size}, {"getNativeHeapAllocatedSize", "()J", (void *)heap_used}, {"getNativeHeapFreeSize", "()J", (void *)heap_free}};
  return answer(e, process, p, 4) && answer(e, clock, t, 3) && answer(e, debug, d, 3);
}

// The one network there is: a process or a socket bound to it, or to none, has the connections it had.
static int64_t bound_network;
static uint8_t bind_process(env e, object c, int64_t network) { __atomic_store_n(&bound_network, network, __ATOMIC_RELAXED); return 1; }
static int64_t bound_process(env e, object c) { return __atomic_load_n(&bound_network, __ATOMIC_RELAXED); }
static int32_t bind_socket(env e, object c, object fd, int64_t network) { return 0; }

// The network gone for now (`network offline`, issue 6177). Java's java.net sockets go through libcore's Os, which
// Online.kt wraps; java.nio's connect and send are natives of their own, wrapped here.
static uint8_t flight;
static int32_t (*nio_connect)(env, object, uint8_t, object, object, int32_t);
static int32_t (*nio_send)(env, object, uint8_t, object, int64_t, int32_t, object, int32_t);
static int32_t unreachable(env e) {
  THROW_NEW(e)(e, FIND_CLASS(e)(e, "java/net/ConnectException"), "Network is unreachable");
  return 0;
}
static int32_t connect_unless_flight(env e, object c, uint8_t v6, object fd, object to, int32_t port) {
  return __atomic_load_n(&flight, __ATOMIC_RELAXED) ? unreachable(e) : nio_connect(e, c, v6, fd, to, port);
}
static int32_t send_unless_flight(env e, object c, uint8_t v6, object fd, int64_t at, int32_t n, object to, int32_t port) {
  return __atomic_load_n(&flight, __ATOMIC_RELAXED) ? unreachable(e) : nio_send(e, c, v6, fd, at, n, to, port);
}
EXPORT void Java_simee_host_Natives_flightSockets(env e, object c, uint8_t on) { __atomic_store_n(&flight, on, __ATOMIC_RELAXED); }
// Puts the checks before the natives of sun.nio.ch.Net and DatagramChannelImpl; `connect` and `send` are the functions they had.
EXPORT uint8_t Java_simee_host_Natives_flightNio(env e, object c, object net, int64_t connect, object datagrams, int64_t send) {
  nio_connect = (int32_t(*)(env, object, uint8_t, object, object, int32_t))connect;
  nio_send = (int32_t(*)(env, object, uint8_t, object, int64_t, int32_t, object, int32_t))send;
  method n[] = {{"connect0", "(ZLjava/io/FileDescriptor;Ljava/net/InetAddress;I)I", (void *)connect_unless_flight}};
  method d[] = {{"send0", "(ZLjava/io/FileDescriptor;JILjava/net/InetAddress;I)I", (void *)send_unless_flight}};
  return answer(e, net, n, 1) && answer(e, datagrams, d, 1);
}

// Ends every internet connection this process has open, whoever opened it (java.net, java.nio, a TLS library, the app's
// own), and answers their descriptors. A listening socket is left as it is.
EXPORT object Java_simee_host_Natives_cutSockets(env e, object c) {
  static int32_t cut[1024];
  int32_t n = 0;
  int limit = getdtablesize();
  if (limit > 65536) limit = 65536;
  // A write after this must answer an error, not end the process.
  struct sigaction pipe;
  if (!sigaction(SIGPIPE, 0, &pipe) && pipe.sa_handler == SIG_DFL) signal(SIGPIPE, SIG_IGN);
  for (int fd = 0; fd < limit && n < 1024; fd++) {
    struct sockaddr_storage at;
    socklen_t size = sizeof at;
    if (getsockname(fd, (struct sockaddr *)&at, &size) || (at.ss_family != AF_INET && at.ss_family != AF_INET6)) continue;
    size = sizeof at;
    if (getpeername(fd, (struct sockaddr *)&at, &size)) continue;
    if (!shutdown(fd, SHUT_RDWR)) cut[n++] = fd;
  }
  object all = NEW_INTS(e)(e, n);
  if (all) SET_INTS(e)(e, all, 0, n, cut);
  return all;
}

// DnsResolver's questions, which Kotlin answers (Online.kt's Resolver).
static object resolver;
static void *resolver_query, *resolver_send, *resolver_result, *resolver_cancel, *resolver_network;
static object res_query(env e, object c, int64_t network, object name, int32_t class_, int32_t type, int32_t flags) {
  int64_t a[] = {(int64_t)name, type};
  return CALL_STATIC(e)(e, resolver, resolver_query, a);
}
static object res_send(env e, object c, int64_t network, object message, int32_t length, int32_t flags) {
  int64_t a[] = {(int64_t)message, length};
  return CALL_STATIC(e)(e, resolver, resolver_send, a);
}
static object res_result(env e, object c, object fd) {
  int64_t a[] = {(int64_t)fd};
  return CALL_STATIC(e)(e, resolver, resolver_result, a);
}
static object res_dns_network(env e, object c) { return CALL_STATIC(e)(e, resolver, resolver_network, 0); }
static void res_cancel(env e, object c, object fd) {
  int64_t a[] = {(int64_t)fd};
  CALL_STATIC(e)(e, resolver, resolver_cancel, a);
}

EXPORT uint8_t Java_simee_host_Natives_resolver(env e, object c, object utils, object ours) {
  resolver = NEW_GLOBAL(e)(e, ours);
  resolver_query = STATIC_METHOD(e)(e, ours, "query", "(Ljava/lang/String;I)Ljava/io/FileDescriptor;");
  resolver_send = STATIC_METHOD(e)(e, ours, "send", "([BI)Ljava/io/FileDescriptor;");
  resolver_result = STATIC_METHOD(e)(e, ours, "result", "(Ljava/io/FileDescriptor;)Landroid/net/DnsResolver$DnsResponse;");
  resolver_cancel = STATIC_METHOD(e)(e, ours, "cancel", "(Ljava/io/FileDescriptor;)V");
  resolver_network = STATIC_METHOD(e)(e, ours, "network", "()Landroid/net/Network;");
  if (!resolver || !resolver_network || !resolver_query || !resolver_send || !resolver_result || !resolver_cancel) return 0;
  method m[] = {{"resNetworkQuery", "(JLjava/lang/String;III)Ljava/io/FileDescriptor;", (void *)res_query},
                {"resNetworkSend", "(J[BII)Ljava/io/FileDescriptor;", (void *)res_send},
                {"resNetworkResult", "(Ljava/io/FileDescriptor;)Landroid/net/DnsResolver$DnsResponse;", (void *)res_result},
                {"resNetworkCancel", "(Ljava/io/FileDescriptor;)V", (void *)res_cancel},
                {"getDnsNetwork", "()Landroid/net/Network;", (void *)res_dns_network}};
  return answer(e, utils, m, 5);
}

EXPORT uint8_t Java_simee_host_Natives_oneNetwork(env e, object c, object utils) {
  method m[] = {{"bindProcessToNetworkHandle", "(J)Z", (void *)bind_process}, {"getBoundNetworkHandleForProcess", "()J", (void *)bound_process},
                {"bindSocketToNetworkHandle", "(Ljava/io/FileDescriptor;J)I", (void *)bind_socket}};
  return answer(e, utils, m, 3);
}

// How long this process's other threads have run, together, in ms. Called on the main thread.
EXPORT int64_t Java_simee_host_Natives_othersRan(env e, object c) {
  struct timespec all, own;
  clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &all);
  clock_gettime(CLOCK_THREAD_CPUTIME_ID, &own);
  return (all.tv_sec - own.tv_sec) * 1000 + (all.tv_nsec - own.tv_nsec) / 1000000;
}

// Whether another thread of this process runs now or waits for a core to run on: on a busy host one with work to do may
// get no time for a while, and othersRan doesn't move. Called on the main thread.
EXPORT uint8_t Java_simee_host_Natives_othersReady(env e, object c) {
  uint8_t ready = 0;
#if defined(__APPLE__)
  thread_act_array_t threads;
  mach_msg_type_number_t n = 0;
  if (task_threads(mach_task_self(), &threads, &n) != KERN_SUCCESS) return 0;
  mach_port_t own = mach_thread_self();
  for (mach_msg_type_number_t i = 0; i < n; i++) {
    struct thread_basic_info info;
    mach_msg_type_number_t size = THREAD_BASIC_INFO_COUNT;
    if (!ready && threads[i] != own && thread_info(threads[i], THREAD_BASIC_INFO, (thread_info_t)&info, &size) == KERN_SUCCESS)
      ready = info.run_state == TH_STATE_RUNNING;
    mach_port_deallocate(mach_task_self(), threads[i]);
  }
  mach_port_deallocate(mach_task_self(), own);
  vm_deallocate(mach_task_self(), (vm_address_t)threads, n * sizeof *threads);
#else
  // The main thread's id is the process's. A thread's state follows its name, which may hold a bracket itself.
  DIR *threads = opendir("/proc/self/task");
  if (!threads) return 0;
  for (struct dirent *t; !ready && (t = readdir(threads));) {
    char path[300], line[256];
    if (t->d_name[0] == '.' || atoi(t->d_name) == getpid()) continue;
    snprintf(path, sizeof path, "/proc/self/task/%s/stat", t->d_name);
    int f = open(path, O_RDONLY | O_CLOEXEC);
    if (f < 0) continue;
    ssize_t got = read(f, line, sizeof line - 1);
    close(f);
    line[got > 0 ? got : 0] = 0;
    const char *name = strrchr(line, ')');
    ready = name && name[1] && name[2] == 'R';
  }
  closedir(threads);
#endif
  return ready;
}

static int64_t no_handle(env e, object c, object name) { return 0; }
EXPORT uint8_t Java_simee_host_Natives_noHandles(env e, object c, object properties) {
  method m = {"native_find", "(Ljava/lang/String;)J", (void *)no_handle};
  return answer(e, properties, &m, 1);
}

static uint8_t yes(void) { return 1; }
EXPORT uint8_t Java_simee_host_Natives_unchangedApks(env e, object c, object assets) {
  method m = {"nativeIsUpToDate", "(J)Z", (void *)yes};
  return answer(e, assets, &m, 1);
}

static object no_fd(env e) {
  THROW_NEW(e)(e, FIND_CLASS(e)(e, "java/io/FileNotFoundException"), "no file descriptor for an asset on the host");
  return 0;
}
static object no_non_asset_fd(env e, object c, int64_t p, int32_t cookie, object name, object out) { return no_fd(e); }
static object no_asset_fd(env e, object c, int64_t p, object name, object out) { return no_fd(e); }

// layoutlib 15's throw UnsupportedOperationException. The exception for a compressed asset makes a caller read
// it as a stream instead: an app's own fonts load that way.
EXPORT uint8_t Java_simee_host_Natives_streamedAssets(env e, object c, object assets) {
  method m[] = {{"nativeOpenNonAssetFd", "(JILjava/lang/String;[J)Landroid/os/ParcelFileDescriptor;", (void *)no_non_asset_fd},
                {"nativeOpenAssetFd", "(JLjava/lang/String;[J)Landroid/os/ParcelFileDescriptor;", (void *)no_asset_fd}};
  return answer(e, assets, m, 2);
}

// A VirtualLightRefBase, as the renderer's objects behind VirtualRefBasePtr are: a virtual table whose second
// entry deletes, then the count.
struct counted { void (**virtuals)(struct counted *); int count; };
static int real(const struct counted *o) { return o && (void *)o != (void *)nothing; }
static void inc(env e, object c, struct counted *o) {
  if (real(o)) __atomic_fetch_add(&o->count, 1, __ATOMIC_RELAXED);
}
static void dec(env e, object c, struct counted *o) {
  if (real(o) && __atomic_fetch_sub(&o->count, 1, __ATOMIC_ACQ_REL) == 1) o->virtuals[1](o);
}

// Counts Java's references to the renderer's objects. layoutlib has the class but aborts when asked to register
// it; stubbed, a vector drawable's tree is freed with the first display list that drew it, while Java still draws it.
EXPORT uint8_t Java_simee_host_Natives_strongRefs(env e, object c, object pointer) {
  method m[] = {{"nIncStrong", "(J)V", (void *)inc}, {"nDecStrong", "(J)V", (void *)dec}};
  return answer(e, pointer, m, 2);
}

// layoutlib looks up what it needs of java.io.FileDescriptor and of Java's buffers together, the first time it is
// handed a buffer, with the field names of a desktop's Java: one is missing in Android's, which ends the process.
// While `buffers` runs what makes it look, this thread's function table answers Android's field for that one.
static object (*field_id)(env, object, const char *, const char *);
static object android_field(env e, object owner, const char *name, const char *signature) {
  return field_id(e, owner, !strcmp(name, "fd") && !strcmp(signature, "I") ? "descriptor" : name, signature);
}

EXPORT void Java_simee_host_Natives_buffers(env e, object c, object what) {
  enum { FUNCTIONS = 256, GET_FIELD_ID = 94 }; // JNI's table has 235 functions, and ART's no more.
  void *const *own = *e;
  void *patched[FUNCTIONS] = {0};
  memcpy(patched, own, 235 * sizeof *own);
  field_id = (object(*)(env, object, const char *, const char *))own[GET_FIELD_ID];
  patched[GET_FIELD_ID] = (void *)android_field;
  object runnable = JNI(e, 31, object, object)(e, what);
  object run = JNI(e, 33, object, object, const char *, const char *)(e, runnable, "run", "()V");
  if (!run) return;
  *(void *const **)e = patched;
  ((void (*)(env, object, object, ...))own[61])(e, what, run);
  *(void *const **)e = own;
}

// A Bitmap's pixels as an app copies them out and in: a phone has red first, and this host's renderer blue.
// The first members of layoutlib's bitmap (Skia's SkPixelRef); redFirst looks whether it still has them there.
struct pixels {
  void *functions;
  int32_t references, width, height;
  uint8_t *at;
  size_t row;
};
static void (*copy_out)(env, object, int64_t, object), (*copy_in)(env, object, int64_t, object);
static object bitmap_class, buffer_array, buffer_offset, buffer_position, buffer_shift, bitmap_config;
enum { ARGB_8888 = 5 }; // Bitmap.Config's number for its natives

static void swap(uint8_t *at, size_t bytes) {
  for (size_t i = 0; i + 4 <= bytes; i += 4) {
    uint32_t p;
    memcpy(&p, at + i, 4);
    p = (p & 0xff00ff00) | (p >> 16 & 0xff) | (p & 0xff) << 16;
    memcpy(at + i, &p, 4);
  }
}

static struct pixels *colored(env e, int64_t bitmap) {
  int32_t config = ((int32_t(*)(env, object, object, ...))(*e)[129])(e, bitmap_class, bitmap_config, bitmap);
  return config == ARGB_8888 ? *(struct pixels **)bitmap : 0;
}

static void pixels_out(env e, object c, int64_t bitmap, object to) {
  copy_out(e, c, bitmap, to);
  struct pixels *p = EXCEPTION_CHECK(e)(e) ? 0 : colored(e, bitmap);
  if (!p) return;
  size_t bytes = p->row * (size_t)p->height;
#define INT(id) ((int32_t(*)(env, object, object, ...))(*e)[49])(e, to, id)
  size_t start = (size_t)INT(buffer_position) << JNI(e, 100, int32_t, object, object)(e, to, buffer_shift);
  uint8_t *direct = JNI(e, 230, uint8_t *, object)(e, to);
  if (direct) return swap(direct + start, bytes);
  object array = ((object(*)(env, object, object, ...))(*e)[34])(e, to, buffer_array);
  if (EXCEPTION_CHECK(e)(e)) return EXCEPTION_CLEAR(e)(e);
  start += (size_t)INT(buffer_offset) << JNI(e, 100, int32_t, object, object)(e, to, buffer_shift);
#undef INT
  uint8_t *held = JNI(e, 222, uint8_t *, object, uint8_t *)(e, array, 0);
  if (!held) return;
  swap(held + start, bytes);
  JNI(e, 223, void, object, void *, int32_t)(e, array, held, 0);
}

static void pixels_in(env e, object c, int64_t bitmap, object from) {
  copy_in(e, c, bitmap, from);
  struct pixels *p = EXCEPTION_CHECK(e)(e) ? 0 : colored(e, bitmap);
  if (p) swap(p->at, p->row * (size_t)p->height);
}

// known: a Bitmap of 3 x 2.
EXPORT uint8_t Java_simee_host_Natives_redFirst(env e, object c, object bitmaps, int64_t out, int64_t in, int64_t known) {
  struct pixels *p = *(struct pixels **)known;
  if (p->width != 3 || p->height != 2 || p->row != 12) return 0;
  object buffers = FIND_CLASS(e)(e, "java/nio/Buffer");
  if (!buffers) return 0;
#define METHOD(name, signature) JNI(e, 33, object, object, const char *, const char *)(e, buffers, name, signature)
  if (!(buffer_array = METHOD("array", "()Ljava/lang/Object;")) || !(buffer_offset = METHOD("arrayOffset", "()I")) ||
      !(buffer_position = METHOD("position", "()I")))
    return 0;
#undef METHOD
  buffer_shift = JNI(e, 94, object, object, const char *, const char *)(e, buffers, "_elementSizeShift", "I");
  if (!buffer_shift) return 0;
  bitmap_config = JNI(e, 113, object, object, const char *, const char *)(e, bitmaps, "nativeConfig", "(J)I");
  if (!bitmap_config) return 0;
  bitmap_class = JNI(e, 21, object, object)(e, bitmaps);
  copy_out = (void (*)(env, object, int64_t, object))out;
  copy_in = (void (*)(env, object, int64_t, object))in;
  method m[] = {{"nativeCopyPixelsToBuffer", "(JLjava/nio/Buffer;)V", (void *)pixels_out},
                {"nativeCopyPixelsFromBuffer", "(JLjava/nio/Buffer;)V", (void *)pixels_in}};
  return answer(e, bitmaps, m, 2);
}

// The Surfaces an app draws into (app/src/Surfaces.kt): each has a number there where Android's has a pointer, and any
// other goes to what answered before.
#define OURS(h) ((h) > 0 && (h) < 1 << 20)
enum { VALID, LOCK, POST, RELEASE, WIDTH, HEIGHT, FRAME, QUEUE, RESIZE, FROM_QUEUE,
       FOREIGN, TEXTURE, TEXTURE_SIZE, TEXTURE_GONE, TEXTURE_RELEASED, TEXTURE_SURFACE,
       TEXTURE_UPDATE, TEXTURE_DETACH, TEXTURE_ATTACH, TEXTURE_MATRIX, TEXTURE_TIME, WINDOW, WINDOW_GONE, READER, IMAGE,
       SURFACE_ANSWERS };
static object keeper, ask[SURFACE_ANSWERS];
// Surface's others, which have nothing to do for one of these.
enum { BEHIND = QUEUE, ALLOCATE, SCALING, DISCONNECT, SHARED, REFRESH, RATE, DESTROY, SURFACE_NATIVES };
static int64_t surface_was[SURFACE_NATIVES];
#define ASK(e, slot, result, which, ...) (((result(*)(env, object, object, ...))(*(e))[slot])(e, keeper, ask[which], ##__VA_ARGS__))
#define WAS(which, result, ...) ((result(*)(__VA_ARGS__))surface_was[which])

static uint8_t surface_valid(env e, object c, int64_t h) {
  return OURS(h) ? ASK(e, 117, uint8_t, VALID, h) : WAS(VALID, uint8_t, env, object, int64_t)(e, c, h);
}
static int64_t surface_lock(env e, object c, int64_t h, object canvas, object dirty) {
  // An ImageReader's is Android's own, and is drawn into as one of these.
  int64_t ours = OURS(h) ? h : ASK(e, 132, int64_t, FOREIGN, h);
  return ours ? ASK(e, 132, int64_t, LOCK, ours, canvas, dirty) : WAS(LOCK, int64_t, env, object, int64_t, object, object)(e, c, h, canvas, dirty);
}
static void surface_post(env e, object c, int64_t h, object canvas) {
  if (OURS(h)) ASK(e, 141, void, POST, h, canvas);
  else WAS(POST, void, env, object, int64_t, object)(e, c, h, canvas);
}
static void surface_release(env e, object c, int64_t h) {
  if (OURS(h)) ASK(e, 141, void, RELEASE, h);
  else WAS(RELEASE, void, env, object, int64_t)(e, c, h);
}
static int32_t surface_width(env e, object c, int64_t h) {
  return OURS(h) ? ASK(e, 129, int32_t, WIDTH, h) : WAS(WIDTH, int32_t, env, object, int64_t)(e, c, h);
}
static int32_t surface_height(env e, object c, int64_t h) {
  return OURS(h) ? ASK(e, 129, int32_t, HEIGHT, h) : WAS(HEIGHT, int32_t, env, object, int64_t)(e, c, h);
}
static int64_t surface_frame(env e, object c, int64_t h) {
  return OURS(h) ? ASK(e, 132, int64_t, FRAME, h) : WAS(FRAME, int64_t, env, object, int64_t)(e, c, h);
}
static uint8_t surface_behind(env e, object c, int64_t h) { return OURS(h) ? 0 : WAS(BEHIND, uint8_t, env, object, int64_t)(e, c, h); }
static void surface_allocate(env e, object c, int64_t h) {
  if (!OURS(h)) WAS(ALLOCATE, void, env, object, int64_t)(e, c, h);
}
static int32_t surface_scaling(env e, object c, int64_t h, int32_t mode) {
  return OURS(h) ? 0 : WAS(SCALING, int32_t, env, object, int64_t, int32_t)(e, c, h, mode);
}
static int32_t surface_disconnect(env e, object c, int64_t h) { return OURS(h) ? 0 : WAS(DISCONNECT, int32_t, env, object, int64_t)(e, c, h); }
static int32_t surface_shared(env e, object c, int64_t h, uint8_t on) {
  return OURS(h) ? 0 : WAS(SHARED, int32_t, env, object, int64_t, uint8_t)(e, c, h, on);
}
static int32_t surface_refresh(env e, object c, int64_t h, uint8_t on) {
  return OURS(h) ? 0 : WAS(REFRESH, int32_t, env, object, int64_t, uint8_t)(e, c, h, on);
}
static int32_t surface_rate(env e, object c, int64_t h, float rate, int32_t compatibility, int32_t strategy) {
  return OURS(h) ? 0 : WAS(RATE, int32_t, env, object, int64_t, float, int32_t, int32_t)(e, c, h, rate, compatibility, strategy);
}
static void surface_destroy(env e, object c, int64_t h) {
  if (!OURS(h)) WAS(DESTROY, void, env, object, int64_t)(e, c, h);
}
static int64_t queue_make(env e, object c, object name, uint8_t updates) { return ASK(e, 132, int64_t, QUEUE); }
static void queue_resize(env e, object c, int64_t h, int64_t control, int64_t w, int64_t height, int32_t format) {
  ASK(e, 141, void, RESIZE, h, w, height, format);
}
static void queue_destroy(env e, object c, int64_t h) { ASK(e, 141, void, RELEASE, h); }
static int64_t surface_from_texture(env e, object c, object texture) { return ASK(e, 132, int64_t, TEXTURE_SURFACE, texture); }
static int64_t surface_from_queue(env e, object c, int64_t had, int64_t queue) { return ASK(e, 132, int64_t, FROM_QUEUE, had, queue); }

// A SurfaceTexture is one of these too, and a TextureView's window is its SurfaceTexture's.
static void texture_make(env e, object c, uint8_t detached, int32_t name, uint8_t single, object weak) {
  ASK(e, 141, void, TEXTURE, c, weak, detached, name);
}
static void texture_size(env e, object c, int32_t w, int32_t h) { ASK(e, 141, void, TEXTURE_SIZE, c, w, h); }
static void texture_gone(env e, object c) { ASK(e, 141, void, TEXTURE_GONE, c); }
static uint8_t texture_released(env e, object c) { return ASK(e, 117, uint8_t, TEXTURE_RELEASED, c); }
static void texture_update(env e, object c) { ASK(e, 141, void, TEXTURE_UPDATE, c); }
static int32_t texture_detach(env e, object c) { return ASK(e, 129, int32_t, TEXTURE_DETACH, c); }
static int32_t texture_attach(env e, object c, int32_t name) { return ASK(e, 129, int32_t, TEXTURE_ATTACH, c, name); }
static void texture_matrix(env e, object c, object to) { ASK(e, 141, void, TEXTURE_MATRIX, c, to); }
static int64_t texture_time(env e, object c) { return ASK(e, 132, int64_t, TEXTURE_TIME, c); }
// Android's number for colors that nobody named.
static int32_t texture_colors(env e, object c) { return 0; }
static void view_window(env e, object c, object texture) { ASK(e, 141, void, WINDOW, c, texture); }
static void view_window_gone(env e, object c) { ASK(e, 141, void, WINDOW_GONE, c); }
static uint8_t view_lock(env e, object c, int64_t h, object canvas, object dirty) { return ASK(e, 132, int64_t, LOCK, h, canvas, dirty) != 0; }
static void view_post(env e, object c, int64_t h, object canvas) {
  ASK(e, 141, void, POST, h, canvas);
  ASK(e, 141, void, RELEASE, h);
}
// The renderer's picture of a TextureView: Surfaces draws that itself.
static uint8_t layer_prepare(env e, object c, int64_t layer, int32_t w, int32_t h, uint8_t opaque) { return 1; }

EXPORT uint8_t Java_simee_host_Natives_textures(env e, object c, object texture, object view, object layer) {
  method t[] = {{"nativeInit", "(ZIZLjava/lang/ref/WeakReference;)V", (void *)texture_make},
                {"nativeSetDefaultBufferSize", "(II)V", (void *)texture_size},
                {"nativeRelease", "()V", (void *)texture_gone},
                {"nativeFinalize", "()V", (void *)texture_gone},
                {"nativeIsReleased", "()Z", (void *)texture_released},
                {"nativeUpdateTexImage", "()V", (void *)texture_update},
                // The picture stays until the next one: nobody waits for it.
                {"nativeReleaseTexImage", "()V", (void *)nothing},
                {"nativeDetachFromGLContext", "()I", (void *)texture_detach},
                {"nativeAttachToGLContext", "(I)I", (void *)texture_attach},
                {"nativeGetTransformMatrix", "([F)V", (void *)texture_matrix},
                {"nativeGetTimestamp", "()J", (void *)texture_time},
                {"nativeGetDataSpace", "()I", (void *)texture_colors}};
  method v[] = {{"nCreateNativeWindow", "(Landroid/graphics/SurfaceTexture;)V", (void *)view_window},
                {"nDestroyNativeWindow", "()V", (void *)view_window_gone},
                {"nLockCanvas", "(JLandroid/graphics/Canvas;Landroid/graphics/Rect;)Z", (void *)view_lock},
                {"nUnlockCanvasAndPost", "(JLandroid/graphics/Canvas;)V", (void *)view_post}};
  method l[] = {{"nPrepare", "(JIIZ)Z", (void *)layer_prepare},
                {"nSetLayerPaint", "(JJ)V", (void *)nothing},
                {"nSetTransform", "(JJ)V", (void *)nothing},
                {"nSetSurfaceTexture", "(JLandroid/graphics/SurfaceTexture;)V", (void *)nothing},
                {"nUpdateSurfaceTexture", "(J)V", (void *)nothing}};
  return answer(e, texture, t, sizeof t / sizeof *t) && answer(e, view, v, 4) && answer(e, layer, l, 5);
}

// An ImageReader's Surface is Android's own, for its renderer; Surfaces is told of each, and of an image it is asked for.
static int64_t reader_was[2];
static object reader_surface(env e, object c) {
  object surface = ((object(*)(env, object))reader_was[0])(e, c);
  if (surface) ASK(e, 141, void, READER, c, surface);
  return surface;
}
static int32_t reader_image(env e, object c, object image) {
  // Whether there is one, and then what is in it, as Android's own code makes one always.
  int32_t none = ASK(e, 129, int32_t, IMAGE, c, (object)0);
  if (none) return none;
  int32_t r = ((int32_t(*)(env, object, object))reader_was[1])(e, c, image);
  return r ? r : ASK(e, 129, int32_t, IMAGE, c, image);
}

EXPORT uint8_t Java_simee_host_Natives_readers(env e, object c, object reader, int64_t surface, int64_t image) {
  reader_was[0] = surface;
  reader_was[1] = image;
  method m[] = {{"nativeGetSurface", "()Landroid/view/Surface;", (void *)reader_surface},
                {"nativeImageSetup", "(Landroid/media/Image;)I", (void *)reader_image}};
  return answer(e, reader, m, 2);
}

EXPORT uint8_t Java_simee_host_Natives_surfaces(env e, object c, object surface, object queue, object answers, object was) {
  static const char *const asked[][2] = {
    {"valid", "(J)Z"}, {"lock", "(JLandroid/graphics/Canvas;Landroid/graphics/Rect;)J"}, {"post", "(JLandroid/graphics/Canvas;)V"},
    {"release", "(J)V"}, {"width", "(J)I"}, {"height", "(J)I"}, {"frame", "(J)J"}, {"queue", "()J"}, {"resize", "(JJJI)V"},
    {"fromQueue", "(JJ)J"}, {"foreign", "(J)J"},
    {"texture", "(Landroid/graphics/SurfaceTexture;Ljava/lang/ref/WeakReference;ZI)V"}, {"textureSize", "(Landroid/graphics/SurfaceTexture;II)V"},
    {"textureGone", "(Landroid/graphics/SurfaceTexture;)V"}, {"textureReleased", "(Landroid/graphics/SurfaceTexture;)Z"},
    {"textureSurface", "(Landroid/graphics/SurfaceTexture;)J"}, {"textureUpdate", "(Landroid/graphics/SurfaceTexture;)V"},
    {"textureDetach", "(Landroid/graphics/SurfaceTexture;)I"}, {"textureAttach", "(Landroid/graphics/SurfaceTexture;I)I"},
    {"textureMatrix", "(Landroid/graphics/SurfaceTexture;[F)V"}, {"textureTime", "(Landroid/graphics/SurfaceTexture;)J"},
    {"window", "(Landroid/view/TextureView;Landroid/graphics/SurfaceTexture;)V"},
    {"windowGone", "(Landroid/view/TextureView;)V"}, {"reader", "(Landroid/media/ImageReader;Landroid/view/Surface;)V"},
    {"image", "(Landroid/media/ImageReader;Landroid/media/Image;)I"},
  };
  keeper = JNI(e, 21, object, object)(e, answers);
  for (int i = 0; i < SURFACE_ANSWERS; i++)
    if (!(ask[i] = JNI(e, 113, object, object, const char *, const char *)(e, answers, asked[i][0], asked[i][1]))) return 0;
  JNI(e, 204, void, object, int32_t, int32_t, int64_t *)(e, was, 0, SURFACE_NATIVES, surface_was);
  method s[] = {{"nativeIsValid", "(J)Z", (void *)surface_valid},
                {"nativeLockCanvas", "(JLandroid/graphics/Canvas;Landroid/graphics/Rect;)J", (void *)surface_lock},
                {"nativeUnlockCanvasAndPost", "(JLandroid/graphics/Canvas;)V", (void *)surface_post},
                {"nativeRelease", "(J)V", (void *)surface_release},
                {"nativeGetWidth", "(J)I", (void *)surface_width},
                {"nativeGetHeight", "(J)I", (void *)surface_height},
                {"nativeGetNextFrameNumber", "(J)J", (void *)surface_frame},
                {"nativeIsConsumerRunningBehind", "(J)Z", (void *)surface_behind},
                {"nativeAllocateBuffers", "(J)V", (void *)surface_allocate},
                {"nativeSetScalingMode", "(JI)I", (void *)surface_scaling},
                {"nativeForceScopedDisconnect", "(J)I", (void *)surface_disconnect},
                {"nativeSetSharedBufferModeEnabled", "(JZ)I", (void *)surface_shared},
                {"nativeSetAutoRefreshEnabled", "(JZ)I", (void *)surface_refresh},
                {"nativeSetFrameRate", "(JFII)I", (void *)surface_rate},
                {"nativeDestroy", "(J)V", (void *)surface_destroy},
                {"nativeCreateFromSurfaceTexture", "(Landroid/graphics/SurfaceTexture;)J", (void *)surface_from_texture},
                {"nativeGetFromBlastBufferQueue", "(JJ)J", (void *)surface_from_queue}};
  method q[] = {{"nativeCreate", "(Ljava/lang/String;Z)J", (void *)queue_make},
                {"nativeUpdate", "(JJJJI)V", (void *)queue_resize},
                {"nativeDestroy", "(J)V", (void *)queue_destroy}};
  return answer(e, surface, s, sizeof s / sizeof *s) && answer(e, queue, q, 3);
}

// AudioTrack's natives, and what AudioSystem says of the way out, which app/src/Sounds.kt answers.
static object sounds, sound_answers[20];
#define ASK_SOUNDS(e, slot, result, which, ...) \
  (((result(*)(env, object, object, ...))(*(e))[slot])(e, sounds, sound_answers[which], ##__VA_ARGS__))
static int32_t sound_0(env e, object c, object a0, object a1, object a2, int32_t a3, int32_t a4, int32_t a5, int32_t a6, int32_t a7, object a8, object a9, int64_t a10, uint8_t a11, int32_t a12, object a13, object a14) { return ASK_SOUNDS(e, 129, int32_t, 0, c, a0, a1, a2, a3, a4, a5, a6, a7, a8); }
static void sound_1(env e, object c) { ASK_SOUNDS(e, 141, void, 1, c); }
static void sound_2(env e, object c) { ASK_SOUNDS(e, 141, void, 1, c); }
static void sound_3(env e, object c) { ASK_SOUNDS(e, 141, void, 2, c); }
static void sound_4(env e, object c) { ASK_SOUNDS(e, 141, void, 3, c); }
static void sound_5(env e, object c) { ASK_SOUNDS(e, 141, void, 4, c); }
static void sound_6(env e, object c) { ASK_SOUNDS(e, 141, void, 5, c); }
static int32_t sound_7(env e, object c, object a0, int32_t a1, int32_t a2, int32_t a3, uint8_t a4) { return ASK_SOUNDS(e, 129, int32_t, 6, c, a2, 1, a4); }
static int32_t sound_8(env e, object c, object a0, int32_t a1, int32_t a2, int32_t a3, uint8_t a4) { return ASK_SOUNDS(e, 129, int32_t, 6, c, a2, 2, a4); }
static int32_t sound_9(env e, object c, object a0, int32_t a1, int32_t a2, int32_t a3, uint8_t a4) { return ASK_SOUNDS(e, 129, int32_t, 6, c, a2, 4, a4); }
static int32_t sound_10(env e, object c, object a0, int32_t a1, int32_t a2, int32_t a3, uint8_t a4) { return ASK_SOUNDS(e, 129, int32_t, 6, c, a2, 1, a4); }
static int32_t sound_11(env e, object c) { return ASK_SOUNDS(e, 129, int32_t, 7, c); }
static int32_t sound_12(env e, object c) { return ASK_SOUNDS(e, 129, int32_t, 8, c, 0); }
static int32_t sound_13(env e, object c) { return ASK_SOUNDS(e, 129, int32_t, 8, c, 1); }
static int32_t sound_14(env e, object c) { return ASK_SOUNDS(e, 129, int32_t, 8, c, 2); }
static int32_t sound_15(env e, object c) { return ASK_SOUNDS(e, 129, int32_t, 8, c, 3); }
static int32_t sound_16(env e, object c) { return ASK_SOUNDS(e, 129, int32_t, 8, c, 4); }
static int32_t sound_17(env e, object c) { return ASK_SOUNDS(e, 129, int32_t, 8, c, 5); }
static int32_t sound_18(env e, object c) { return ASK_SOUNDS(e, 129, int32_t, 8, c, 6); }
static int32_t sound_19(env e, object c) { return ASK_SOUNDS(e, 129, int32_t, 8, c, 7); }
static int32_t sound_20(env e, object c) { return ASK_SOUNDS(e, 129, int32_t, 8, c, 8); }
static int32_t sound_21(env e, object c, int32_t a0) { return ASK_SOUNDS(e, 129, int32_t, 9, c, 0, a0); }
static int32_t sound_22(env e, object c, int32_t a0) { return ASK_SOUNDS(e, 129, int32_t, 9, c, 2, a0); }
static int32_t sound_23(env e, object c, int32_t a0) { return ASK_SOUNDS(e, 129, int32_t, 9, c, 3, a0); }
static int32_t sound_24(env e, object c, int32_t a0) { return ASK_SOUNDS(e, 129, int32_t, 9, c, 4, a0); }
static int32_t sound_25(env e, object c, int32_t a0) { return ASK_SOUNDS(e, 129, int32_t, 9, c, 5, a0); }
static int32_t sound_26(env e, object c, int32_t a0) { return ASK_SOUNDS(e, 129, int32_t, 9, c, 8, a0); }
static int32_t sound_27(env e, object c, int32_t a0, int32_t a1, int32_t a2) { return ASK_SOUNDS(e, 129, int32_t, 10, c, a0, a1, a2); }
static int32_t sound_28(env e, object c, object a0) { return ASK_SOUNDS(e, 129, int32_t, 11, c, a0); }
static object sound_29(env e, object c) { return ASK_SOUNDS(e, 114, object, 12, c); }
static void sound_30(env e, object c, object a0) { ASK_SOUNDS(e, 141, void, 13, c, a0); }
static int32_t sound_31(env e, object c, object a0, object a1) { return ASK_SOUNDS(e, 129, int32_t, 14, c, a0); }
static object sound_32(env e, object c, int32_t a0) { return ASK_SOUNDS(e, 114, object, 15, a0); }
static int32_t sound_33(env e, object c, int32_t a0, int32_t a1, int32_t a2) { return ASK_SOUNDS(e, 129, int32_t, 16, a0, a1, a2); }
static int32_t sound_34(env e, object c, int32_t a0) { return ASK_SOUNDS(e, 129, int32_t, 17, a0); }
static int32_t sound_35(env e, object c) { return ASK_SOUNDS(e, 129, int32_t, 18); }
static int32_t sound_36(env e, object c) { return ASK_SOUNDS(e, 129, int32_t, 19); }
static object no_devices(env e, object c) { return JNI(e, 179, object, int32_t)(e, 0); }
static int32_t speaker_rate(env e, object c) { return 48000; }
static int32_t speaker_frames(env e, object c) { return 960; }
static int32_t speaker_latency(env e, object c, int32_t stream) { return 40; }
static int32_t most_channels(env e, object c) { return 28; }
static int32_t most_rate(env e, object c) { return 192000; }
static int32_t least_rate(env e, object c) { return 4000; }
static float all_of_it(env e, object c) { return 1; }

EXPORT uint8_t Java_simee_host_Natives_sounds(env e, object c, object track, object system, object answers) {
  static const char *const asked[][2] = {
    {"setup", "(Landroid/media/AudioTrack;Ljava/lang/Object;Ljava/lang/Object;[IIIIII[I)I"},
    {"release", "(Landroid/media/AudioTrack;)V"},
    {"start", "(Landroid/media/AudioTrack;)V"},
    {"stop", "(Landroid/media/AudioTrack;)V"},
    {"pause", "(Landroid/media/AudioTrack;)V"},
    {"flush", "(Landroid/media/AudioTrack;)V"},
    {"write", "(Landroid/media/AudioTrack;IIZ)I"},
    {"reload", "(Landroid/media/AudioTrack;)I"},
    {"number", "(Landroid/media/AudioTrack;I)I"},
    {"change", "(Landroid/media/AudioTrack;II)I"},
    {"loop", "(Landroid/media/AudioTrack;III)I"},
    {"time", "(Landroid/media/AudioTrack;[J)I"},
    {"params", "(Landroid/media/AudioTrack;)Landroid/media/PlaybackParams;"},
    {"setParams", "(Landroid/media/AudioTrack;Landroid/media/PlaybackParams;)V"},
    {"shape", "(Landroid/media/AudioTrack;Landroid/media/VolumeShaper$Configuration;)I"},
    {"shaped", "(I)Landroid/media/VolumeShaper$State;"},
    {"leastBytes", "(III)I"},
    {"outputRate", "(I)I"},
    {"session", "()I"},
    {"player", "()I"},
  };
  sounds = JNI(e, 21, object, object)(e, answers);
  for (size_t i = 0; i < sizeof asked / sizeof *asked; i++)
    if (!(sound_answers[i] = JNI(e, 113, object, object, const char *, const char *)(e, answers, asked[i][0], asked[i][1]))) return 0;
  method t[] = {
    {"native_setup", "(Ljava/lang/Object;Ljava/lang/Object;[IIIIII[ILandroid/os/Parcel;JZILjava/lang/Object;Ljava/lang/String;)I", (void *)sound_0},
    {"native_release", "()V", (void *)sound_1},
    {"native_finalize", "()V", (void *)sound_2},
    {"native_start", "()V", (void *)sound_3},
    {"native_stop", "()V", (void *)sound_4},
    {"native_pause", "()V", (void *)sound_5},
    {"native_flush", "()V", (void *)sound_6},
    {"native_write_byte", "([BIIIZ)I", (void *)sound_7},
    {"native_write_short", "([SIIIZ)I", (void *)sound_8},
    {"native_write_float", "([FIIIZ)I", (void *)sound_9},
    {"native_write_native_bytes", "(Ljava/nio/ByteBuffer;IIIZ)I", (void *)sound_10},
    {"native_reload_static", "()I", (void *)sound_11},
    {"native_get_buffer_size_frames", "()I", (void *)sound_12},
    {"native_get_buffer_capacity_frames", "()I", (void *)sound_13},
    {"native_get_playback_rate", "()I", (void *)sound_14},
    {"native_get_marker_pos", "()I", (void *)sound_15},
    {"native_get_pos_update_period", "()I", (void *)sound_16},
    {"native_get_position", "()I", (void *)sound_17},
    {"native_get_latency", "()I", (void *)sound_18},
    {"native_get_underrun_count", "()I", (void *)sound_19},
    {"native_getStartThresholdInFrames", "()I", (void *)sound_20},
    {"native_set_buffer_size_frames", "(I)I", (void *)sound_21},
    {"native_set_playback_rate", "(I)I", (void *)sound_22},
    {"native_set_marker_pos", "(I)I", (void *)sound_23},
    {"native_set_pos_update_period", "(I)I", (void *)sound_24},
    {"native_set_position", "(I)I", (void *)sound_25},
    {"native_setStartThresholdInFrames", "(I)I", (void *)sound_26},
    {"native_set_loop", "(III)I", (void *)sound_27},
    {"native_get_timestamp", "([J)I", (void *)sound_28},
    {"native_get_playback_params", "()Landroid/media/PlaybackParams;", (void *)sound_29},
    {"native_set_playback_params", "(Landroid/media/PlaybackParams;)V", (void *)sound_30},
    {"native_applyVolumeShaper", "(Landroid/media/VolumeShaper$Configuration;Landroid/media/VolumeShaper$Operation;)I", (void *)sound_31},
    {"native_getVolumeShaperState", "(I)Landroid/media/VolumeShaper$State;", (void *)sound_32},
    {"native_get_min_buff_size", "(III)I", (void *)sound_33},
    {"native_get_output_sample_rate", "(I)I", (void *)sound_34},
    {"native_setVolume", "(FF)V", (void *)nothing},
    {"native_enableDeviceCallback", "()V", (void *)nothing},
    {"native_disableDeviceCallback", "()V", (void *)nothing},
    {"native_setPlayerIId", "(I)V", (void *)nothing},
    {"native_setLogSessionId", "(Ljava/lang/String;)V", (void *)nothing},
    {"native_set_delay_padding", "(II)V", (void *)nothing},
    {"native_getRoutedDeviceIds", "()[I", (void *)no_devices},
  };
  method s[] = {
    {"newAudioSessionId", "()I", (void *)sound_35},
    {"newAudioPlayerId", "()I", (void *)sound_36},
    {"getPrimaryOutputSamplingRate", "()I", (void *)speaker_rate}, {"getPrimaryOutputFrameCount", "()I", (void *)speaker_frames},
    {"getOutputLatency", "(I)I", (void *)speaker_latency}, {"getMasterVolume", "()F", (void *)all_of_it},
    {"native_getMaxChannelCount", "()I", (void *)most_channels}, {"native_getMaxSampleRate", "()I", (void *)most_rate},
    {"native_getMinSampleRate", "()I", (void *)least_rate},
  };
  int32_t n = sizeof t / sizeof *t;
  // The last is API 36's: before it there was one device.
  return (answer(e, track, t, n) || answer(e, track, t, n - 1)) && answer(e, system, s, sizeof s / sizeof *s);
}

// MediaCodec's natives and MediaCodecList's, which app/src/Codecs.kt answers: each passes on what it was given.
static object codecs, codec_answers[28];
#define ASK_CODECS(e, slot, result, which, ...) \
  (((result(*)(env, object, object, ...))(*(e))[slot])(e, codecs, codec_answers[which], ##__VA_ARGS__))
static void codec_0(env e, object c, object a0, uint8_t a1, uint8_t a2, int32_t a3, int32_t a4) { ASK_CODECS(e, 141, void, 0, c, a0, a1, a2); }
static void codec_1(env e, object c, object a0, object a1, object a2, object a3, object a4, int32_t a5) { ASK_CODECS(e, 141, void, 1, c, a0, a1, a2, a5); }
static void codec_2(env e, object c, object a0) { ASK_CODECS(e, 141, void, 2, c, a0); }
static void codec_3(env e, object c) { ASK_CODECS(e, 141, void, 3, c); }
static void codec_4(env e, object c) { ASK_CODECS(e, 141, void, 4, c); }
static void codec_5(env e, object c) { ASK_CODECS(e, 141, void, 5, c); }
static void codec_6(env e, object c) { ASK_CODECS(e, 141, void, 6, c); }
static void codec_7(env e, object c) { ASK_CODECS(e, 141, void, 7, c); }
static void codec_8(env e, object c) { ASK_CODECS(e, 141, void, 7, c); }
static void codec_9(env e, object c, int32_t a0, int32_t a1, int32_t a2, int64_t a3, int32_t a4) { ASK_CODECS(e, 141, void, 8, c, a0, a1, a2, a3, a4); }
static int32_t codec_10(env e, object c, int64_t a0) { return ASK_CODECS(e, 129, int32_t, 9, c, a0); }
static int32_t codec_11(env e, object c, object a0, int64_t a1) { return ASK_CODECS(e, 129, int32_t, 10, c, a0, a1); }
static void codec_12(env e, object c, int32_t a0, uint8_t a1, uint8_t a2, int64_t a3) { ASK_CODECS(e, 141, void, 11, c, a0, a1, a2, a3); }
static object codec_13(env e, object c, uint8_t a0) { return ASK_CODECS(e, 114, object, 12, c, a0); }
static object codec_14(env e, object c, int32_t a0) { return ASK_CODECS(e, 114, object, 13, c, a0); }
static object codec_15(env e, object c, uint8_t a0, int32_t a1) { return ASK_CODECS(e, 114, object, 14, c, a0, a1); }
static object codec_16(env e, object c, uint8_t a0) { return ASK_CODECS(e, 114, object, 15, c, a0); }
static object codec_17(env e, object c) { return ASK_CODECS(e, 114, object, 16, c); }
static object codec_18(env e, object c) { return ASK_CODECS(e, 114, object, 17, c); }
static void codec_19(env e, object c, object a0) { ASK_CODECS(e, 141, void, 18, c, a0); }
static void codec_20(env e, object c, uint8_t a0) { ASK_CODECS(e, 141, void, 19, c, a0); }
static void codec_21(env e, object c, object a0, object a1) { ASK_CODECS(e, 141, void, 20, c); }
static void codec_22(env e, object c, int32_t a0) { ASK_CODECS(e, 141, void, 20, c); }
static int32_t codecs_0(env e, object c) { return ASK_CODECS(e, 129, int32_t, 21); }
static object codecs_1(env e, object c, int32_t a0) { return ASK_CODECS(e, 114, object, 22, a0); }
static object codecs_2(env e, object c, int32_t a0) { return ASK_CODECS(e, 114, object, 22, a0); }
static int32_t codecs_3(env e, object c, int32_t a0) { return ASK_CODECS(e, 129, int32_t, 23, a0); }
static object codecs_4(env e, object c, int32_t a0) { return ASK_CODECS(e, 114, object, 24, a0); }
static object codecs_5(env e, object c, int32_t a0, object a1) { return ASK_CODECS(e, 114, object, 25, a0, a1); }
static object codecs_6(env e, object c) { return ASK_CODECS(e, 114, object, 26); }
static int32_t codecs_7(env e, object c, object a0) { return ASK_CODECS(e, 129, int32_t, 27, a0); }

EXPORT uint8_t Java_simee_host_Natives_codecs(env e, object c, object codec, object list, object answers) {
  static const char *const asked[][2] = {
    {"setup", "(Landroid/media/MediaCodec;Ljava/lang/String;ZZ)V"},
    {"configure", "(Landroid/media/MediaCodec;[Ljava/lang/String;[Ljava/lang/Object;Landroid/view/Surface;I)V"},
    {"surface", "(Landroid/media/MediaCodec;Landroid/view/Surface;)V"}, {"start", "(Landroid/media/MediaCodec;)V"},
    {"stop", "(Landroid/media/MediaCodec;)V"}, {"reset", "(Landroid/media/MediaCodec;)V"},
    {"flush", "(Landroid/media/MediaCodec;)V"}, {"release", "(Landroid/media/MediaCodec;)V"},
    {"queue", "(Landroid/media/MediaCodec;IIIJI)V"}, {"input", "(Landroid/media/MediaCodec;J)I"},
    {"output", "(Landroid/media/MediaCodec;Landroid/media/MediaCodec$BufferInfo;J)I"},
    {"show", "(Landroid/media/MediaCodec;IZZJ)V"}, {"format", "(Landroid/media/MediaCodec;Z)Ljava/util/Map;"},
    {"formatOf", "(Landroid/media/MediaCodec;I)Ljava/util/Map;"},
    {"buffer", "(Landroid/media/MediaCodec;ZI)Ljava/nio/ByteBuffer;"},
    {"buffers", "(Landroid/media/MediaCodec;Z)[Ljava/nio/ByteBuffer;"},
    {"name", "(Landroid/media/MediaCodec;)Ljava/lang/String;"},
    {"info", "(Landroid/media/MediaCodec;)Landroid/media/MediaCodecInfo;"},
    {"callback", "(Landroid/media/MediaCodec;Landroid/media/MediaCodec$Callback;)V"},
    {"rendered", "(Landroid/media/MediaCodec;Z)V"}, {"parameters", "(Landroid/media/MediaCodec;)V"},
    {"count", "()I"}, {"nameAt", "(I)Ljava/lang/String;"}, {"attributes", "(I)I"},
    {"types", "(I)[Ljava/lang/String;"},
    {"capabilities", "(ILjava/lang/String;)Landroid/media/MediaCodecInfo$CodecCapabilities;"},
    {"settings", "()Ljava/util/Map;"}, {"find", "(Ljava/lang/String;)I"},
  };
  codecs = JNI(e, 21, object, object)(e, answers);
  for (size_t i = 0; i < sizeof asked / sizeof *asked; i++)
    if (!(codec_answers[i] = JNI(e, 113, object, object, const char *, const char *)(e, answers, asked[i][0], asked[i][1]))) return 0;
  method one[] = {
    {"native_setup", "(Ljava/lang/String;ZZII)V", (void *)codec_0},
    {"native_configure", "([Ljava/lang/String;[Ljava/lang/Object;Landroid/view/Surface;Landroid/media/MediaCrypto;Landroid/os/IHwBinder;I)V", (void *)codec_1},
    {"native_setSurface", "(Landroid/view/Surface;)V", (void *)codec_2}, {"native_start", "()V", (void *)codec_3},
    {"native_stop", "()V", (void *)codec_4}, {"native_reset", "()V", (void *)codec_5},
    {"native_flush", "()V", (void *)codec_6}, {"native_release", "()V", (void *)codec_7},
    {"native_finalize", "()V", (void *)codec_8}, {"native_queueInputBuffer", "(IIIJI)V", (void *)codec_9},
    {"native_dequeueInputBuffer", "(J)I", (void *)codec_10},
    {"native_dequeueOutputBuffer", "(Landroid/media/MediaCodec$BufferInfo;J)I", (void *)codec_11},
    {"releaseOutputBuffer", "(IZZJ)V", (void *)codec_12},
    {"getFormatNative", "(Z)Ljava/util/Map;", (void *)codec_13},
    {"getOutputFormatNative", "(I)Ljava/util/Map;", (void *)codec_14},
    {"getBuffer", "(ZI)Ljava/nio/ByteBuffer;", (void *)codec_15},
    {"getBuffers", "(Z)[Ljava/nio/ByteBuffer;", (void *)codec_16},
    {"getCanonicalName", "()Ljava/lang/String;", (void *)codec_17},
    {"getOwnCodecInfo", "()Landroid/media/MediaCodecInfo;", (void *)codec_18},
    {"native_setCallback", "(Landroid/media/MediaCodec$Callback;)V", (void *)codec_19},
    {"native_enableOnFrameRenderedListener", "(Z)V", (void *)codec_20},
    {"setParameters", "([Ljava/lang/String;[Ljava/lang/Object;)V", (void *)codec_21},
    {"setVideoScalingMode", "(I)V", (void *)codec_22},
  };
  method all[] = {
    {"native_getCodecCount", "()I", (void *)codecs_0}, {"getCodecName", "(I)Ljava/lang/String;", (void *)codecs_1},
    {"getCanonicalName", "(I)Ljava/lang/String;", (void *)codecs_2}, {"getAttributes", "(I)I", (void *)codecs_3},
    {"getSupportedTypes", "(I)[Ljava/lang/String;", (void *)codecs_4},
    {"getCodecCapabilities", "(ILjava/lang/String;)Landroid/media/MediaCodecInfo$CodecCapabilities;", (void *)codecs_5},
    {"native_getGlobalSettings", "()Ljava/util/Map;", (void *)codecs_6},
    {"findCodecByName", "(Ljava/lang/String;)I", (void *)codecs_7},
  };
  return answer(e, codec, one, sizeof one / sizeof *one) && answer(e, list, all, sizeof all / sizeof *all);
}

// Where a start's time goes (app/src/Spans.kt): each section's begin and end as it happens, matched when they are
// written. Taken from the first call of spans(), so a run nobody measures has none of this.
struct event {
  uint64_t wall, cpu, process; // process: this program's own spans only, the whole process's
  char *name;                  // none: the end of its thread's last one
  uint32_t thread;
};
enum { EVENTS = 1 << 19, THREADS = 1 << 10, SHORTEST_NS = 20000 };
static struct event *events;
static uint32_t taken, threads_seen;

static uint64_t clock_ns(clockid_t c) {
  struct timespec t;
  clock_gettime(c, &t);
  return (uint64_t)t.tv_sec * 1000000000 + (uint64_t)t.tv_nsec;
}
// The clock of sim_hostclock::mono_ns, which the host's spans have.
static uint64_t host_ns(void) {
#if defined(__APPLE__)
  return clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
#else
  return clock_ns(CLOCK_MONOTONIC);
#endif
}

static struct event *event(void) {
  static __thread uint32_t thread; // From 1, the first to ask: the main one.
  if (!thread) thread = __atomic_add_fetch(&threads_seen, 1, __ATOMIC_RELAXED);
  uint32_t i = __atomic_fetch_add(&taken, 1, __ATOMIC_RELAXED);
  if (i >= EVENTS) return 0;
  events[i] = (struct event){host_ns(), clock_ns(CLOCK_THREAD_CPUTIME_ID), 0, 0, thread - 1};
  return &events[i];
}
static struct event *begin(env e, object name, uint8_t own) {
  const char *n = GET_CHARS(e)(e, name, 0);
  char *kept = n ? strdup(n) : 0;
  if (n) RELEASE_CHARS(e)(e, name, n);
  struct event *at = event();
  if (!at) return 0;
  at->name = kept ? kept : "?";
  if (own) at->process = clock_ns(CLOCK_PROCESS_CPUTIME_ID);
  return at;
}
static void section_begin(env e, object c, int64_t tag, object name) { begin(e, name, 0); }
static void section_end(env e, object c, int64_t tag) { event(); }

EXPORT uint8_t Java_simee_host_Natives_spans(env e, object c, object trace) {
  method m[] = {{"nativeIsTagEnabled", "(J)Z", (void *)yes},
                {"nativeTraceBegin", "(JLjava/lang/String;)V", (void *)section_begin},
                {"nativeTraceEnd", "(J)V", (void *)section_end}};
  events = calloc(EVENTS, sizeof *events);
  return events && answer(e, trace, m, 3);
}
EXPORT void Java_simee_host_Natives_spanBegin(env e, object c, object name) { begin(e, name, 1); }
EXPORT void Java_simee_host_Natives_spanEnd(env e, object c) {
  struct event *at = event();
  if (at) at->process = clock_ns(CLOCK_PROCESS_CPUTIME_ID);
}
// Its processor time is all the process has used so far: nothing was counted when it began.
EXPORT void Java_simee_host_Natives_spanSince(env e, object c, object name, int64_t began, int64_t now) {
  struct event *from = begin(e, name, 1), *to = event();
  if (!from || !to) return;
  from->wall = to->wall - (uint64_t)(now - began);
  from->cpu = from->process = 0;
  to->process = clock_ns(CLOCK_PROCESS_CPUTIME_ID);
}

EXPORT uint8_t Java_simee_host_Natives_writeSpans(env e, object c, object path) {
  const char *p = GET_CHARS(e)(e, path, 0);
  FILE *f = fopen(p, "w");
  RELEASE_CHARS(e)(e, path, p);
  uint32_t n = taken < EVENTS ? taken : EVENTS;
  // The section each thread is in, and the one around each: an event's place plus 1.
  uint32_t in[THREADS] = {0}, *around = calloc(n + 1, sizeof *around);
  if (!f || !around) return 0;
  for (uint32_t i = 0; i < n; i++) {
    const struct event *to = &events[i];
    if (to->thread >= THREADS) continue;
    uint32_t *now = &in[to->thread];
    if (to->name) {
      around[i] = *now;
      *now = i + 1;
      continue;
    }
    if (!*now) continue;
    const struct event *from = &events[*now - 1];
    *now = around[*now - 1];
    // A list's scroll marks thousands of nothings: the program's own are all kept.
    if (!to->process && to->wall - from->wall < SHORTEST_NS) continue;
    fputs("{\"name\":\"", f);
    for (const char *s = from->name; *s; s++) fputc((unsigned char)*s < 32 || *s == '"' || *s == '\\' ? ' ' : *s, f);
    fprintf(f, "\",\"start_ns\":%llu,\"end_ns\":%llu,\"cpu_ns\":%llu,\"thread\":%u", (unsigned long long)from->wall, (unsigned long long)to->wall,
            (unsigned long long)(to->cpu - from->cpu), to->thread);
    if (to->process) fprintf(f, ",\"process_cpu_ns\":%llu", (unsigned long long)(to->process - from->process));
    fputs("}\n", f);
  }
  free(around);
  return fclose(f) == 0;
}
