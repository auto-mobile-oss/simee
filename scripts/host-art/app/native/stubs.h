// Shared by natives_gen.c (generated) and special.c: the stub shapes and the registration table.
#ifndef SIMEE_STUBS_H
#define SIMEE_STUBS_H

#include <jni.h>
#include <stdio.h>
#include <stdatomic.h>

struct stub_class {
  const char *name;
  const JNINativeMethod *methods;
  int count;
};

extern const struct stub_class *simee_stub_classes(void);

// The first call of each stub says so once on stderr: a native the app reached that nothing
// implements. The return shapes are the four a C ABI distinguishes: nothing, an integer or pointer,
// a float, a double.
#define STUB_LOG(label)                                                          \
  do {                                                                           \
    static atomic_flag said = ATOMIC_FLAG_INIT;                                  \
    if (!atomic_flag_test_and_set(&said)) fprintf(stderr, "host-art: stubbed native %s\n", label); \
  } while (0)
#define STUB_V(fn, label) static void fn(void *env, void *self) { (void)env; (void)self; STUB_LOG(label); }
#define STUB_I(fn, label) static long fn(void *env, void *self) { (void)env; (void)self; STUB_LOG(label); return 0; }
// A native object: a distinct block that nothing reads, and the function that frees one.
#include <stdlib.h>
static void stub_free(void *p) { (void)p; }
#define STUB_P(fn, label) static long fn(void *env, void *self) { (void)env; (void)self; STUB_LOG(label); return (long)calloc(1, 256); }
#define STUB_X(fn, label) static long fn(void *env, void *self) { (void)env; (void)self; STUB_LOG(label); return (long)(void *)stub_free; }
#define STUB_F(fn, label) static float fn(void *env, void *self) { (void)env; (void)self; STUB_LOG(label); return 0.0f; }
#define STUB_D(fn, label) static double fn(void *env, void *self) { (void)env; (void)self; STUB_LOG(label); return 0.0; }

#endif
