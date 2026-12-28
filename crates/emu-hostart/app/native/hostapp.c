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
#include <stdint.h>
#include <time.h>
#if defined(__APPLE__)
#include <mach/mach.h>
#include <malloc/malloc.h>
#else
#include <dirent.h>
#include <fcntl.h>
#include <malloc.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#endif

typedef void *object;
typedef struct { const char *name, *signature; void *function; } method;
typedef void *const **env;

#define EXPORT __attribute__((visibility("default")))
#define JNI(e, slot, result, ...) ((result(*)(env, ##__VA_ARGS__))(*(e))[slot])
#define FIND_CLASS(e) JNI(e, 6, object, const char *)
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

// Free memory the allocator keeps for later goes back to the system. A musl host's allocator has no such call.
EXPORT void Java_simee_host_Natives_release(env e, object c) {
#if defined(__APPLE__)
  malloc_zone_pressure_relief(0, 0);
#elif defined(__GLIBC__)
  malloc_trim(0);
#endif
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
