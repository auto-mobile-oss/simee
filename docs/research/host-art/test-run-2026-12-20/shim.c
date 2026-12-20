// Scratch JNI shim for the drawing probe: no-op android.os.Trace natives, which the layoutlib
// native runtime does not register, and a SystemProperties table of its own. Each further missing native the views attempt finds is added
// here and listed in the report. Not product code.
#include <jni.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

// A small android.os.SystemProperties of its own: layoutlib's native runtime presets
// ro.product.cpu.abilist* as empty at load and refuses to set a ro.* key twice, so
// android.os.Build's initializer reads an empty ABI list and throws. This table holds the image's
// build.prop (SHIM_PROPS) with the ABI lists filled in, and replaces the five natives that
// read and write properties.
#define MAXP 4096
static char* keys[MAXP];
static char* vals[MAXP];
static int np;
static void put(const char* k, const char* v) {
  for (int i = 0; i < np; i++)
    if (!strcmp(keys[i], k)) { free(vals[i]); vals[i] = strdup(v); return; }
  if (np < MAXP) { keys[np] = strdup(k); vals[np++] = strdup(v); }
}
static const char* get(const char* k) {
  for (int i = 0; i < np; i++) if (!strcmp(keys[i], k)) return vals[i];
  return NULL;
}
static void load_props(const char* path) {
  FILE* f = path ? fopen(path, "r") : NULL;
  char line[1024];
  while (f && fgets(line, sizeof line, f)) {
    char* eq = strchr(line, '=');
    if (line[0] == '#' || !eq) continue;
    *eq = 0;
    char* v = eq + 1;
    v[strcspn(v, "\r\n")] = 0;
    put(line, v);
  }
  if (f) fclose(f);
  put("ro.product.cpu.abilist", "x86_64");
  put("ro.product.cpu.abilist64", "x86_64");
  put("ro.product.cpu.abilist32", "");
}
static jstring p_get(JNIEnv* e, jclass c, jstring k, jstring d) {
  const char* ks = (*e)->GetStringUTFChars(e, k, NULL);
  const char* v = get(ks);
  (*e)->ReleaseStringUTFChars(e, k, ks);
  return v && *v ? (*e)->NewStringUTF(e, v) : d;
}
static jint p_get_int(JNIEnv* e, jclass c, jstring k, jint d) {
  const char* ks = (*e)->GetStringUTFChars(e, k, NULL);
  const char* v = get(ks);
  (*e)->ReleaseStringUTFChars(e, k, ks);
  return v && *v ? atoi(v) : d;
}
static jlong p_get_long(JNIEnv* e, jclass c, jstring k, jlong d) {
  const char* ks = (*e)->GetStringUTFChars(e, k, NULL);
  const char* v = get(ks);
  (*e)->ReleaseStringUTFChars(e, k, ks);
  return v && *v ? atoll(v) : d;
}
static jboolean p_get_bool(JNIEnv* e, jclass c, jstring k, jboolean d) {
  const char* ks = (*e)->GetStringUTFChars(e, k, NULL);
  const char* v = get(ks);
  (*e)->ReleaseStringUTFChars(e, k, ks);
  if (!v || !*v) return d;
  return !strcmp(v, "1") || !strcmp(v, "true") || !strcmp(v, "y") || !strcmp(v, "yes") || !strcmp(v, "on");
}
static void p_set(JNIEnv* e, jclass c, jstring k, jstring v) {
  const char* ks = (*e)->GetStringUTFChars(e, k, NULL);
  const char* vs = v ? (*e)->GetStringUTFChars(e, v, NULL) : "";
  put(ks, vs);
  if (v) (*e)->ReleaseStringUTFChars(e, v, vs);
  (*e)->ReleaseStringUTFChars(e, k, ks);
}

// @CriticalNative: no JNIEnv, no jclass.
static jboolean is_tag_enabled(jlong tag) { return JNI_FALSE; }
static void set_flag(jboolean v) {}
// @FastNative: the ordinary JNI signature.
static void counter(JNIEnv* e, jclass c, jlong t, jstring n, jlong v) {}
static void begin(JNIEnv* e, jclass c, jlong t, jstring n) {}
static void end(JNIEnv* e, jclass c, jlong t) {}
static void abegin(JNIEnv* e, jclass c, jlong t, jstring n, jint i) {}
static void aend(JNIEnv* e, jclass c, jlong t, jstring n, jint i) {}
static void trbegin(JNIEnv* e, jclass c, jlong t, jstring n, jstring m, jint i) {}
static void trend(JNIEnv* e, jclass c, jlong t, jstring n, jint i) {}
static void instant(JNIEnv* e, jclass c, jlong t, jstring n) {}
static void instant_track(JNIEnv* e, jclass c, jlong t, jstring n, jstring m) {}
static void perfetto(JNIEnv* e, jclass c) {}

jint JNI_OnLoad(JavaVM* vm, void* reserved) {
  JNIEnv* env;
  if ((*vm)->GetEnv(vm, (void**)&env, JNI_VERSION_1_6) != JNI_OK) return JNI_ERR;
  jclass t = (*env)->FindClass(env, "android/os/Trace");
  if (t == NULL) return JNI_ERR;
  JNINativeMethod m[] = {
      {"nativeIsTagEnabled", "(J)Z", (void*)is_tag_enabled},
      {"nativeSetAppTracingAllowed", "(Z)V", (void*)set_flag},
      {"nativeSetTracingEnabled", "(Z)V", (void*)set_flag},
      {"nativeTraceCounter", "(JLjava/lang/String;J)V", (void*)counter},
      {"nativeTraceBegin", "(JLjava/lang/String;)V", (void*)begin},
      {"nativeTraceEnd", "(J)V", (void*)end},
      {"nativeAsyncTraceBegin", "(JLjava/lang/String;I)V", (void*)abegin},
      {"nativeAsyncTraceEnd", "(JLjava/lang/String;I)V", (void*)aend},
      {"nativeAsyncTraceForTrackBegin", "(JLjava/lang/String;Ljava/lang/String;I)V", (void*)trbegin},
      {"nativeAsyncTraceForTrackEnd", "(JLjava/lang/String;I)V", (void*)trend},
      {"nativeInstant", "(JLjava/lang/String;)V", (void*)instant},
      {"nativeInstantForTrack", "(JLjava/lang/String;Ljava/lang/String;)V", (void*)instant_track},
      {"nativeRegisterWithPerfetto", "()V", (void*)perfetto},
  };
  // One at a time: the set differs between releases (API 36 has no nativeRegisterWithPerfetto).
  for (size_t i = 0; i < sizeof m / sizeof m[0]; i++) {
    if ((*env)->RegisterNatives(env, t, &m[i], 1) != JNI_OK) (*env)->ExceptionClear(env);
  }
  load_props(getenv("SHIM_PROPS"));
  jclass sp = (*env)->FindClass(env, "android/os/SystemProperties");
  if (sp != NULL) {
    JNINativeMethod pm[] = {
        {"native_get", "(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;", (void*)p_get},
        {"native_get_int", "(Ljava/lang/String;I)I", (void*)p_get_int},
        {"native_get_long", "(Ljava/lang/String;J)J", (void*)p_get_long},
        {"native_get_boolean", "(Ljava/lang/String;Z)Z", (void*)p_get_bool},
        {"native_set", "(Ljava/lang/String;Ljava/lang/String;)V", (void*)p_set},
    };
    for (size_t i = 0; i < sizeof pm / sizeof pm[0]; i++)
      if ((*env)->RegisterNatives(env, sp, &pm[i], 1) != JNI_OK) (*env)->ExceptionClear(env);
  } else (*env)->ExceptionClear(env);
  return JNI_VERSION_1_6;
}
