// Gives every framework native that nothing registered a function that does nothing, so classes that
// call one (Binder, SurfaceControl, InputEventReceiver, ...) work as far as a process with no system
// behind it needs. A native returning a long answers the address of a function that does nothing:
// framework classes keep such longs as native pointers and free them through one another
// (NativeAllocationRegistry calls the "finalizer" long with the "object" long).
#include <jni.h>
#include <stdint.h>
#include <time.h>

static void nothing(void) {}

// One function for each stub, so that it can count its calls: an app told that something worked when nothing
// happened is this approach's main risk, and the counts say where. A stub's number is its place here.
#define STUBS 8192
static unsigned calls[STUBS];
#define HIT(n) __atomic_fetch_add(&calls[n], 1, __ATOMIC_RELAXED)
#define ONE(n) \
  static jlong z##n(void) { HIT(0##n); return 0; } \
  static jlong p##n(void) { HIT(0##n); return (jlong)(uintptr_t)nothing; } \
  static jdouble d##n(void) { HIT(0##n); return 0; }
#define NAMES(n) {(void *)z##n, (void *)p##n, (void *)d##n},
// Octal digits, so that a stub's name is also its number.
#define O1(m, a) m(a##0) m(a##1) m(a##2) m(a##3) m(a##4) m(a##5) m(a##6) m(a##7)
#define O2(m, a) O1(m, a##0) O1(m, a##1) O1(m, a##2) O1(m, a##3) O1(m, a##4) O1(m, a##5) O1(m, a##6) O1(m, a##7)
#define O3(m, a) O2(m, a##0) O2(m, a##1) O2(m, a##2) O2(m, a##3) O2(m, a##4) O2(m, a##5) O2(m, a##6) O2(m, a##7)
#define O4(m, a) O3(m, a##0) O3(m, a##1) O3(m, a##2) O3(m, a##3) O3(m, a##4) O3(m, a##5) O3(m, a##6) O3(m, a##7)
#define ALL(m) O4(m, 0) O4(m, 1)
ALL(ONE)
static void *const stubs[STUBS][3] = {ALL(NAMES)};

// ArtMethod::data_, a native method's function: 16 bytes in on a 64-bit ART 15 and 16.
static void *entry(jlong art_method) { return *(void **)(uintptr_t)(art_method + 16); }

JNIEXPORT jlong JNICALL Java_simee_host_Natives_entry(JNIEnv *env, jclass c, jlong art_method) {
  return (jlong)(uintptr_t)entry(art_method);
}

JNIEXPORT jboolean JNICALL Java_simee_host_Natives_stub(JNIEnv *env, jclass c, jclass owner, jstring name, jstring sig, jint number, jboolean pointer) {
  if (number < 0 || number >= STUBS) return JNI_FALSE;
  const char *n = (*env)->GetStringUTFChars(env, name, 0), *s = (*env)->GetStringUTFChars(env, sig, 0);
  const char *ret = s;
  while (*ret != ')') ret++;
  // A float's zero is a double's: the same register.
  void *f = stubs[number][ret[1] == 'J' && pointer ? 1 : ret[1] == 'F' || ret[1] == 'D' ? 2 : 0];
  JNINativeMethod m = {(char *)n, (char *)s, f};
  jint r = (*env)->RegisterNatives(env, owner, &m, 1);
  if ((*env)->ExceptionCheck(env)) (*env)->ExceptionClear(env);
  (*env)->ReleaseStringUTFChars(env, name, n);
  (*env)->ReleaseStringUTFChars(env, sig, s);
  return r == JNI_OK;
}

static jlong now_ns(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return (jlong)t.tv_sec * 1000000000 + t.tv_nsec;
}
static jlong now_ms(void) { return now_ns() / 1000000; }

// Critical natives: no JNIEnv, no class.
JNIEXPORT jboolean JNICALL Java_simee_host_Natives_oneClock(JNIEnv *env, jclass c, jclass clock) {
  JNINativeMethod m[] = {{"uptimeMillis", "()J", (void *)now_ms}, {"uptimeNanos", "()J", (void *)now_ns}, {"elapsedRealtime", "()J", (void *)now_ms}, {"elapsedRealtimeNanos", "()J", (void *)now_ns}};
  jint r = (*env)->RegisterNatives(env, clock, m, 4);
  if ((*env)->ExceptionCheck(env)) (*env)->ExceptionClear(env);
  return r == JNI_OK;
}

static jlong no_handle(JNIEnv *env, jclass c, jstring name) { return 0; }

JNIEXPORT jboolean JNICALL Java_simee_host_Natives_noHandles(JNIEnv *env, jclass c, jclass properties) {
  JNINativeMethod m = {"native_find", "(Ljava/lang/String;)J", (void *)no_handle};
  jint r = (*env)->RegisterNatives(env, properties, &m, 1);
  if ((*env)->ExceptionCheck(env)) (*env)->ExceptionClear(env);
  return r == JNI_OK;
}

static jboolean yes(void) { return JNI_TRUE; }

JNIEXPORT jboolean JNICALL Java_simee_host_Natives_unchangedApks(JNIEnv *env, jclass c, jclass assets) {
  JNINativeMethod m = {"nativeIsUpToDate", "(J)Z", (void *)yes};
  jint r = (*env)->RegisterNatives(env, assets, &m, 1);
  if ((*env)->ExceptionCheck(env)) (*env)->ExceptionClear(env);
  return r == JNI_OK;
}

static jobject no_fd(JNIEnv *env) {
  (*env)->ThrowNew(env, (*env)->FindClass(env, "java/io/FileNotFoundException"), "no file descriptor for an asset on the host");
  return 0;
}
static jobject no_non_asset_fd(JNIEnv *env, jclass c, jlong p, jint cookie, jstring n, jlongArray o) { return no_fd(env); }
static jobject no_asset_fd(JNIEnv *env, jclass c, jlong p, jstring n, jlongArray o) { return no_fd(env); }

// layoutlib 15's throw UnsupportedOperationException. The exception for a compressed asset makes a caller read
// it as a stream instead: an app's own fonts load that way.
JNIEXPORT jboolean JNICALL Java_simee_host_Natives_streamedAssets(JNIEnv *env, jclass c, jclass assets) {
  JNINativeMethod m[] = {{"nativeOpenNonAssetFd", "(JILjava/lang/String;[J)Landroid/os/ParcelFileDescriptor;", (void *)no_non_asset_fd},
                         {"nativeOpenAssetFd", "(JLjava/lang/String;[J)Landroid/os/ParcelFileDescriptor;", (void *)no_asset_fd}};
  jint r = (*env)->RegisterNatives(env, assets, m, 2);
  if ((*env)->ExceptionCheck(env)) (*env)->ExceptionClear(env);
  return r == JNI_OK;
}

JNIEXPORT jintArray JNICALL Java_simee_host_Natives_calls(JNIEnv *env, jclass c) {
  jintArray a = (*env)->NewIntArray(env, STUBS);
  if (a) (*env)->SetIntArrayRegion(env, a, 0, STUBS, (const jint *)calls);
  return a;
}

// A VirtualLightRefBase, as the renderer's objects behind VirtualRefBasePtr are: a virtual table whose second
// entry deletes, then the count.
struct counted { void (**virtuals)(struct counted *); int count; };
static void inc(JNIEnv *env, jclass c, jlong p) {
  struct counted *o = (struct counted *)p;
  if (o && p != (jlong)(uintptr_t)nothing) __atomic_fetch_add(&o->count, 1, __ATOMIC_RELAXED);
}
static void dec(JNIEnv *env, jclass c, jlong p) {
  struct counted *o = (struct counted *)p;
  if (o && p != (jlong)(uintptr_t)nothing && __atomic_fetch_sub(&o->count, 1, __ATOMIC_ACQ_REL) == 1) o->virtuals[1](o);
}

// Counts Java's references to the renderer's objects. layoutlib has the class but aborts when asked to register
// it; stubbed, a vector drawable's tree is freed with the first display list that drew it, while Java still draws it.
JNIEXPORT jboolean JNICALL Java_simee_host_Natives_strongRefs(JNIEnv *env, jclass c, jclass pointer) {
  JNINativeMethod m[] = {{"nIncStrong", "(J)V", (void *)inc}, {"nDecStrong", "(J)V", (void *)dec}};
  jint r = (*env)->RegisterNatives(env, pointer, m, 2);
  if ((*env)->ExceptionCheck(env)) (*env)->ExceptionClear(env);
  return r == JNI_OK;
}
