// The library of the fixture app's `Native` screen (crates/emu-hostart/app/fixture/Native.kt): what an app's own library does through JNI, the same on a phone.
// Built by build.sh with the NDK, committed as libjnidemo.so, and packed into an APK as lib/x86_64/libjnidemo.so.
#include <android/log.h>
#include <jni.h>
#include <pthread.h>
#include <stdexcept>
#include <string>
#include <thread>

#define SAY(...) __android_log_print(ANDROID_LOG_INFO, "simee.jnidemo", __VA_ARGS__)

static JavaVM *vm;

// Registered by JNI_OnLoad.
static jint thrower(JNIEnv *env, jclass, jint n) {
  if (n < 0) {
    env->ThrowNew(env->FindClass("java/lang/IllegalStateException"), "negative from the library");
    return 0;
  }
  return n * 2;
}

// A C++ exception thrown through a function and caught above it: the unwinder finds the library's tables by dl_iterate_phdr.
static int deep(int n) {
  if (n == 0) throw std::runtime_error("boom from C++");
  return deep(n - 1) + 1;
}
static jstring cpp_throw(JNIEnv *env, jclass) {
  try {
    deep(3);
  } catch (const std::exception &e) {
    return env->NewStringUTF(e.what());
  }
  return env->NewStringUTF("no exception");
}

// A thread-local of this library: one count for each thread.
static thread_local int count = 0;
static jint counter(JNIEnv *, jclass) { return ++count; }

// A thread the library starts attaches itself, calls Java with variable arguments and detaches.
static jstring attached(JNIEnv *env, jclass cls) {
  jmethodID from_thread = env->GetStaticMethodID(cls, "fromThread", "(Ljava/lang/String;ID)Ljava/lang/String;");
  jclass global = (jclass)env->NewGlobalRef(cls);
  static std::string answer;
  std::thread t([global, from_thread] {
    JNIEnv *e = nullptr;
    if (vm->AttachCurrentThread(&e, nullptr) != 0) return;
    jstring s = e->NewStringUTF("from a thread");
    jstring r = (jstring)e->CallStaticObjectMethod(global, from_thread, s, 7, 2.5);
    const char *chars = e->GetStringUTFChars(r, nullptr);
    answer = chars;
    e->ReleaseStringUTFChars(r, chars);
    vm->DetachCurrentThread();
  });
  t.join();
  env->DeleteGlobalRef(global);
  return env->NewStringUTF(answer.c_str());
}

// Found by its name, as System.loadLibrary's natives are when nothing registered them.
extern "C" JNIEXPORT jstring JNICALL Java_simee_fixture_broadcasts_Native_greet(JNIEnv *env, jclass, jstring name) {
  const char *chars = env->GetStringUTFChars(name, nullptr);
  std::string text = std::string("hello, ") + chars;
  env->ReleaseStringUTFChars(name, chars);
  SAY("greeted %s", text.c_str());
  return env->NewStringUTF(text.c_str());
}

extern "C" JNIEXPORT jint JNICALL JNI_OnLoad(JavaVM *v, void *) {
  vm = v;
  JNIEnv *env;
  if (v->GetEnv((void **)&env, JNI_VERSION_1_6) != JNI_OK) return JNI_ERR;
  jclass cls = env->FindClass("simee/fixture/broadcasts/Native");
  if (!cls) return JNI_ERR;
  static const JNINativeMethod methods[] = {
      {"thrower", "(I)I", (void *)thrower},
      {"cppThrow", "()Ljava/lang/String;", (void *)cpp_throw},
      {"counter", "()I", (void *)counter},
      {"attached", "()Ljava/lang/String;", (void *)attached},
  };
  if (env->RegisterNatives(cls, methods, 4) != 0) return JNI_ERR;
  return JNI_VERSION_1_6;
}
