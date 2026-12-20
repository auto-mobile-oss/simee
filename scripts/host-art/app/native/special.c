#define _GNU_SOURCE
// The natives that do something: a virtual vsync source, the surface behind a window and a few
// process facts. Each calls a static method of dev.simee.hostart.Natives (Natives.java).
#include <jni.h>
#include <stdlib.h>
#include <unistd.h>
#include <sys/syscall.h>
#include <fcntl.h>
#include <stdio.h>
#include <sys/mman.h>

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

// com.android.internal.os.ApplicationSharedMemory: the region system_server shares with every app
// process (the network time, the system nonces, the system features cache). A memfd mapped in the
// one process that plays both ends; its layout is this file's own: a header of two longs (the
// network time offset, the features count), the nonce block at NONCE_OFFSET, the features after it.
#define ASM_SIZE 65536
#define ASM_NONCE_OFFSET 4096
#define ASM_FEATURES_OFFSET 8192

#ifdef __linux__
jint sp_com_android_internal_os_ApplicationSharedMemory__nativeCreate(JNIEnv *env, jclass c) {
  (void)env; (void)c;
  int fd = memfd_create("simee-application-shared-memory", MFD_CLOEXEC);
  if (fd < 0 || ftruncate(fd, ASM_SIZE) != 0) return -1;
  return fd;
}
#else
jint sp_com_android_internal_os_ApplicationSharedMemory__nativeCreate(JNIEnv *env, jclass c) {
  (void)env; (void)c;
  char name[64];
  snprintf(name, sizeof name, "/simee-asm-%d", (int)getpid());
  int fd = shm_open(name, O_RDWR | O_CREAT | O_EXCL, 0600);
  if (fd < 0) return -1;
  shm_unlink(name);
  if (ftruncate(fd, ASM_SIZE) != 0) return -1;
  return fd;
}
#endif
jlong sp_com_android_internal_os_ApplicationSharedMemory__nativeMap(JNIEnv *env, jclass c, jint fd, jboolean mut) {
  (void)env; (void)c;
  void *p = mmap(NULL, ASM_SIZE, mut ? PROT_READ | PROT_WRITE : PROT_READ, MAP_SHARED, fd, 0);
  return p == MAP_FAILED ? 0 : (jlong)(intptr_t)p;
}
void sp_com_android_internal_os_ApplicationSharedMemory__nativeInit(JNIEnv *env, jclass c, jlong ptr) {
  (void)env; (void)c;
  jlong *h = (jlong *)(intptr_t)ptr;
  h[0] = -1; // ApplicationSharedMemory.INVALID_NETWORK_TIME
  h[1] = 0;
}
void sp_com_android_internal_os_ApplicationSharedMemory__nativeUnmap(JNIEnv *env, jclass c, jlong ptr) {
  (void)env; (void)c;
  munmap((void *)(intptr_t)ptr, ASM_SIZE);
}
jint sp_com_android_internal_os_ApplicationSharedMemory__nativeDupAsReadOnly(JNIEnv *env, jclass c, jint fd) {
  (void)env; (void)c;
  return dup(fd);
}
void sp_com_android_internal_os_ApplicationSharedMemory__nativeSetLatestNetworkTimeUnixEpochMillisAtZeroElapsedRealtimeMillis(
    JNIEnv *env, jclass c, jlong ptr, jlong v) {
  (void)env; (void)c;
  __atomic_store_n((jlong *)(intptr_t)ptr, v, __ATOMIC_RELEASE);
}
jlong sp_com_android_internal_os_ApplicationSharedMemory__nativeGetLatestNetworkTimeUnixEpochMillisAtZeroElapsedRealtimeMillis(
    JNIEnv *env, jclass c, jlong ptr) {
  (void)env; (void)c;
  return __atomic_load_n((jlong *)(intptr_t)ptr, __ATOMIC_ACQUIRE);
}
jlong sp_com_android_internal_os_ApplicationSharedMemory__nativeGetSystemNonceBlock(JNIEnv *env, jclass c, jlong ptr) {
  (void)env; (void)c;
  return ptr + ASM_NONCE_OFFSET;
}
void sp_com_android_internal_os_ApplicationSharedMemory__nativeWriteSystemFeaturesCache(JNIEnv *env, jclass c,
                                                                                         jlong ptr, jintArray a) {
  (void)c;
  jsize n = (*env)->GetArrayLength(env, a);
  if ((size_t)n * 4 + ASM_FEATURES_OFFSET > ASM_SIZE) return;
  ((jlong *)(intptr_t)ptr)[1] = n;
  (*env)->GetIntArrayRegion(env, a, 0, n, (jint *)((char *)(intptr_t)ptr + ASM_FEATURES_OFFSET));
}
jintArray sp_com_android_internal_os_ApplicationSharedMemory__nativeReadSystemFeaturesCache(JNIEnv *env, jclass c,
                                                                                             jlong ptr) {
  (void)c;
  jsize n = (jsize)((jlong *)(intptr_t)ptr)[1];
  jintArray a = (*env)->NewIntArray(env, n);
  if (n > 0) (*env)->SetIntArrayRegion(env, a, 0, n, (const jint *)((char *)(intptr_t)ptr + ASM_FEATURES_OFFSET));
  return a;
}
