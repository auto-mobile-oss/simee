// The natives that do something: a virtual vsync source, the surface behind a window and a few
// process facts. Each calls a static method of dev.simee.hostart.Natives (Natives.java).
#include <jni.h>
#include <stdlib.h>
#include <unistd.h>
#include <sys/syscall.h>

#include "stubs.h"

extern JavaVM *simee_vm;
extern jclass simee_natives;

static jmethodID m_vsync_init, m_vsync_schedule, m_vsync_data, m_blast_create, m_blast_surface,
    m_blast_update;

static void noop_free(void *p) { (void)p; }

void simee_special_init(JNIEnv *env) {
  m_vsync_init = (*env)->GetStaticMethodID(env, simee_natives, "vsyncInit", "(Ljava/lang/Object;)J");
  m_vsync_schedule = (*env)->GetStaticMethodID(env, simee_natives, "vsyncSchedule", "(J)V");
  m_vsync_data = (*env)->GetStaticMethodID(env, simee_natives, "vsyncData", "(J)Ljava/lang/Object;");
  m_blast_create = (*env)->GetStaticMethodID(env, simee_natives, "blastCreate", "(Ljava/lang/String;)J");
  m_blast_surface = (*env)->GetStaticMethodID(env, simee_natives, "blastSurface", "(J)Ljava/lang/Object;");
  m_blast_update = (*env)->GetStaticMethodID(env, simee_natives, "blastUpdate", "(JII)V");
}

// android.view.DisplayEventReceiver
jlong sp_android_view_DisplayEventReceiver__nativeInit(JNIEnv *env, jclass c, jobject receiver,
                                                         jobject data, jobject queue, jint src,
                                                         jint reg, jlong layer) {
  (void)c; (void)data; (void)queue; (void)src; (void)reg; (void)layer;
  return (*env)->CallStaticLongMethod(env, simee_natives, m_vsync_init, receiver);
}
jlong sp_android_view_DisplayEventReceiver__nativeGetDisplayEventReceiverFinalizer(JNIEnv *env, jclass c) {
  (void)env; (void)c;
  return (jlong)(intptr_t)noop_free;
}
void sp_android_view_DisplayEventReceiver__nativeScheduleVsync(JNIEnv *env, jclass c, jlong ptr) {
  (void)c;
  (*env)->CallStaticVoidMethod(env, simee_natives, m_vsync_schedule, ptr);
}
jobject sp_android_view_DisplayEventReceiver__nativeGetLatestVsyncEventData(JNIEnv *env, jclass c, jlong ptr) {
  (void)c;
  return (*env)->CallStaticObjectMethod(env, simee_natives, m_vsync_data, ptr);
}

// android.graphics.BLASTBufferQueue: the buffer queue behind a window's surface is the runner's
// own (an ImageReader), so the app's frames land where the runner reads them.
jlong sp_android_graphics_BLASTBufferQueue__nativeCreate(JNIEnv *env, jclass c, jstring name, jboolean upd) {
  (void)c; (void)upd;
  return (*env)->CallStaticLongMethod(env, simee_natives, m_blast_create, name);
}
void sp_android_graphics_BLASTBufferQueue__nativeDestroy(JNIEnv *env, jclass c, jlong ptr) {
  (void)env; (void)c; (void)ptr;
}
jobject sp_android_graphics_BLASTBufferQueue__nativeGetSurface(JNIEnv *env, jclass c, jlong ptr, jboolean inc) {
  (void)c; (void)inc;
  return (*env)->CallStaticObjectMethod(env, simee_natives, m_blast_surface, ptr);
}
void sp_android_graphics_BLASTBufferQueue__nativeUpdate(JNIEnv *env, jclass c, jlong ptr, jlong sc,
                                                          jlong w, jlong h, jint fmt) {
  (void)c; (void)sc; (void)fmt;
  (*env)->CallStaticVoidMethod(env, simee_natives, m_blast_update, ptr, (jint)w, (jint)h);
}
