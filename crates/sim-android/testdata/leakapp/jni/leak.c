#include <jni.h>
#include <stdlib.h>
#include <string.h>

/* Each call allocates and drops the pointer (a global sink is overwritten), so the earlier blocks are unreachable. */
static volatile char* sink;
__attribute__((noinline)) static void* site_a(int size) { char* p = malloc(size); memset(p, 0xA1, size); return p; }
__attribute__((noinline)) static void* site_b(int size) { char* p = malloc(size); memset(p, 0xB2, size); return p; }

JNIEXPORT void JNICALL Java_com_rl01_leak_MainActivity_leakA(JNIEnv* e, jclass c, jint n, jint size) {
    for (int i = 0; i < n; i++) sink = site_a(size);
    sink = NULL;
}
JNIEXPORT void JNICALL Java_com_rl01_leak_MainActivity_leakB(JNIEnv* e, jclass c, jint n, jint size) {
    for (int i = 0; i < n; i++) sink = site_b(size);
    sink = NULL;
}
