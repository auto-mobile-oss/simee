/* <linux/futex.h> for macOS: the futex operations ART uses, over os_sync_wait_on_address
 * (macOS 14.4 and later). ART's locks, thread parking and barriers need futexes; its non-futex
 * fallback is gone (monitor.cc static_asserts ART_USE_FUTEXES).
 *
 * simee_darwin_futex() follows Linux's return convention: a wait returns 0 when woken (or when
 * the value already differed, which callers treat as a spurious wakeup), -1 with errno ETIMEDOUT
 * or EINTR; a wake returns how many it woke as 0 or 1 (waking more than asked is allowed: every
 * caller re-checks its state). A requeue wakes the waiters instead of moving them, so they retake
 * the mutex themselves. */
#ifndef SIMEE_DARWIN_LINUX_FUTEX_H
#define SIMEE_DARWIN_LINUX_FUTEX_H

#include <errno.h>
#include <limits.h>
#include <stdint.h>
#include <time.h>
#include <mach/mach_time.h>
#include <os/os_sync_wait_on_address.h>

#define FUTEX_WAIT 0
#define FUTEX_WAKE 1
#define FUTEX_REQUEUE 3
#define FUTEX_WAIT_BITSET 9
#define FUTEX_PRIVATE_FLAG 128
#define FUTEX_CLOCK_REALTIME 256
#define FUTEX_CMD_MASK (~(FUTEX_PRIVATE_FLAG | FUTEX_CLOCK_REALTIME))
#define FUTEX_WAIT_PRIVATE (FUTEX_WAIT | FUTEX_PRIVATE_FLAG)
#define FUTEX_WAKE_PRIVATE (FUTEX_WAKE | FUTEX_PRIVATE_FLAG)
#define FUTEX_REQUEUE_PRIVATE (FUTEX_REQUEUE | FUTEX_PRIVATE_FLAG)
#define FUTEX_WAIT_BITSET_PRIVATE (FUTEX_WAIT_BITSET | FUTEX_PRIVATE_FLAG)
#define FUTEX_BITSET_MATCH_ANY 0xffffffff

static inline uint64_t simee_ns_to_mach(uint64_t ns) {
  static mach_timebase_info_data_t tb;
  if (tb.denom == 0) {
    mach_timebase_info(&tb);
  }
  return (uint64_t)((__uint128_t)ns * tb.denom / tb.numer);
}

static inline int simee_darwin_futex(volatile int* uaddr, int op, int val,
                                     const struct timespec* timeout) {
  void* addr = (void*)uaddr;
  int cmd = op & FUTEX_CMD_MASK;
  if (cmd == FUTEX_WAKE || cmd == FUTEX_REQUEUE) {
    int r = (cmd == FUTEX_WAKE && val == 1) ? os_sync_wake_by_address_any(addr, sizeof(int), OS_SYNC_WAKE_BY_ADDRESS_NONE)
                                            : os_sync_wake_by_address_all(addr, sizeof(int), OS_SYNC_WAKE_BY_ADDRESS_NONE);
    if (r == 0) {
      return 1;
    }
    return errno == ENOENT ? 0 : -1;
  }
  if (cmd != FUTEX_WAIT && cmd != FUTEX_WAIT_BITSET) {
    errno = ENOSYS;
    return -1;
  }
  int r;
  if (timeout == NULL) {
    r = os_sync_wait_on_address(addr, (uint64_t)(uint32_t)val, sizeof(int), OS_SYNC_WAIT_ON_ADDRESS_NONE);
  } else {
    int64_t ns = (int64_t)timeout->tv_sec * 1000000000 + timeout->tv_nsec;
    if (cmd == FUTEX_WAIT_BITSET) {
      /* an absolute deadline, on CLOCK_REALTIME when asked (else CLOCK_MONOTONIC) */
      struct timespec now;
      clock_gettime((op & FUTEX_CLOCK_REALTIME) ? CLOCK_REALTIME : CLOCK_MONOTONIC, &now);
      ns -= (int64_t)now.tv_sec * 1000000000 + now.tv_nsec;
    }
    if (ns <= 0) {
      errno = ETIMEDOUT;
      return -1;
    }
    r = os_sync_wait_on_address_with_timeout(addr, (uint64_t)(uint32_t)val, sizeof(int), OS_SYNC_WAIT_ON_ADDRESS_NONE,
                                             OS_CLOCK_MACH_ABSOLUTE_TIME, simee_ns_to_mach((uint64_t)ns));
  }
  return r >= 0 ? 0 : -1;
}

#endif
