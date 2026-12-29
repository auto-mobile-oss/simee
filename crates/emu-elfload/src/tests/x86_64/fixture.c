// A library for the x86-64 loader's tests (src/tests/linux.rs): built by build.sh with the NDK, committed as
// libfixture.so. Each function is what one test calls, and what the library holds is what that test checks.
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define EXPORT __attribute__((visibility("default")))

// R_X86_64_RELATIVE: pointers into the library; R_X86_64_64: a pointer that has a symbol's addend.
EXPORT int counter = 40;
static int numbers[4] = {1, 2, 3, 4};
EXPORT int *const into_numbers[2] = {&numbers[1], &numbers[3]};
EXPORT const char *const greeting = "hello from the fixture";
EXPORT int add(int a, int b) { return a + b; }
EXPORT int (*const adder)(int, int) = add;

// R_X86_64_GLOB_DAT and JUMP_SLOT: a function of the C library called, and its address taken.
EXPORT size_t length_of(const char *s) { return strlen(s); }
EXPORT size_t (*const strlen_address)(const char *) = strlen;
EXPORT int *heap_copy(const int *from, int n) {
  int *to = malloc(n * sizeof(int));
  memcpy(to, from, n * sizeof(int));
  return to;
}
EXPORT void release(void *p) { free(p); }

// R_X86_64_DTPMOD64 and DTPOFF64, through __tls_get_addr.
__thread int tls_counter = 5;
__thread char tls_text[24] = "thread";
EXPORT int bump(void) { return ++tls_counter; }
EXPORT const char *thread_text(void) { return tls_text; }
EXPORT int *thread_counter(void) { return &tls_counter; }

// Variable arguments, and a long double, which is IEEE binary128 here and the x87's 80 bits in glibc.
EXPORT int format(char *out, size_t size, int n, long double v, const char *s) {
  return snprintf(out, size, "%d|%Lf|%s|%.1f", n, v, s, 2.25);
}
EXPORT int format_stack(char *out, size_t size) {
  return snprintf(out, size, "%d %d %d %d %d %d %d %.1f %.1f %.1f %.1f %.1f %.1f %.1f %.1f %.1f %.1f", 1, 2, 3, 4, 5, 6, 7, 1.0, 2.0, 3.0, 4.0, 5.0,
                  6.0, 7.0, 8.0, 9.0, 10.0);
}

// A stack protector: this reads %fs:0x28.
EXPORT int guarded(const char *s) {
  char buf[48];
  strncpy(buf, s, sizeof buf - 1);
  buf[sizeof buf - 1] = 0;
  return (int)strlen(buf);
}

// A mutex that bionic initializes statically, as recursive.
static pthread_mutex_t recursive = PTHREAD_RECURSIVE_MUTEX_INITIALIZER_NP;
EXPORT int lock_twice(void) {
  int a = pthread_mutex_lock(&recursive);
  int b = pthread_mutex_lock(&recursive);
  int c = pthread_mutex_unlock(&recursive);
  int d = pthread_mutex_unlock(&recursive);
  return a | b << 4 | c << 8 | d << 12;
}

// What it does when it is loaded.
static int loaded;
__attribute__((constructor)) static void on_load(void) { loaded = 7; }
EXPORT int was_loaded(void) { return loaded; }
EXPORT int JNI_OnLoad(void *vm, void *reserved) { return 0x10006; }

// Something the host doesn't have: a call to it ends the run, naming it.
extern int no_such_function(int);
EXPORT int calls_missing(int n) { return no_such_function(n); }
