// A library with thread-local variables as an app built for Android 10 and later has them: the ELF's own (an index that
// R_X86_64_DTPMOD64 and DTPOFF64 write, and a call to __tls_get_addr), where an older minSdk has emulated ones that go
// through pthread's keys (fixture.c). Built by build.sh as libtls.so.
#include <string.h>

#define EXPORT __attribute__((visibility("default")))

__thread int counter = 5;
__thread char text[24] = "thread";
static __thread long zeroed[4];

EXPORT int bump(void) { return ++counter; }
EXPORT int *counter_address(void) { return &counter; }
EXPORT const char *text_address(void) { return text; }
EXPORT long sum_zeroed(void) {
  zeroed[1] += 3;
  return zeroed[0] + zeroed[1] + zeroed[2] + zeroed[3];
}
// The stack protector's guard, and a call that is not in this library.
EXPORT int guarded(const char *s) {
  char buf[48];
  strncpy(buf, s, sizeof buf - 1);
  buf[sizeof buf - 1] = 0;
  return (int)strlen(buf);
}
