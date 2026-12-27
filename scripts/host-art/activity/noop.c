// Gives every framework native that nothing registered a function that does nothing, so classes that
// call one (Binder, SurfaceControl, InputEventReceiver, ...) work as far as a process with no system
// behind it needs. A native returning a long answers the address of a function that does nothing:
// framework classes keep such longs as native pointers and free them through one another
// (NativeAllocationRegistry calls the "finalizer" long with the "object" long).
#include <jni.h>
#include <stdint.h>
#include <time.h>

static void nothing(void) {}
static jlong n_long(void) { return (jlong)(uintptr_t)nothing; }
static jint n_int(void) { return 0; }
static void *n_object(void) { return 0; }
static jfloat n_float(void) { return 0; }
static jdouble n_double(void) { return 0; }

// ArtMethod::data_, a native method's function: 16 bytes in on a 64-bit ART 15 and 16.
static void *entry(jlong art_method) { return *(void **)(uintptr_t)(art_method + 16); }

JNIEXPORT jlong JNICALL Java_simee_host_Natives_entry(JNIEnv *env, jclass c, jlong art_method) {
  return (jlong)(uintptr_t)entry(art_method);
}

JNIEXPORT jboolean JNICALL Java_simee_host_Natives_stub(JNIEnv *env, jclass c, jclass owner, jstring name, jstring sig) {
  const char *n = (*env)->GetStringUTFChars(env, name, 0), *s = (*env)->GetStringUTFChars(env, sig, 0);
  const char *ret = s;
  while (*ret != ')') ret++;
  void *f;
  switch (ret[1]) {
    case 'J': f = (void *)n_long; break;
    case 'F': f = (void *)n_float; break;
    case 'D': f = (void *)n_double; break;
    case 'L': case '[': f = (void *)n_object; break;
    default: f = (void *)n_int; break;
  }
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
