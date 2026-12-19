/* <linux/userfaultfd.h> for macOS: enough for ART's mark_compact.cc to compile. Off Linux ART
 * never selects the userfaultfd (CMC) collector (ShouldUseUserfaultfd() returns false and the
 * concurrent copying collector runs), so none of this is used at run time. Field names and
 * values follow Linux's UAPI. */
#ifndef SIMEE_DARWIN_LINUX_USERFAULTFD_H
#define SIMEE_DARWIN_LINUX_USERFAULTFD_H

#include <stdint.h>

#define UFFD_API ((uint64_t)0xAA)
#define UFFD_USER_MODE_ONLY 1
#define UFFD_FEATURE_MISSING_SHMEM (1 << 5)
#define UFFD_FEATURE_SIGBUS (1 << 7)
#define UFFD_FEATURE_MINOR_SHMEM (1 << 10)
#define UFFD_FEATURE_MOVE (1 << 15)

#define UFFDIO_REGISTER_MODE_MISSING ((uint64_t)1 << 0)
#define UFFDIO_COPY_MODE_DONTWAKE ((uint64_t)1 << 0)
#define UFFDIO_ZEROPAGE_MODE_DONTWAKE ((uint64_t)1 << 0)
#define UFFDIO_MOVE_MODE_DONTWAKE ((uint64_t)1 << 0)
#define UFFDIO_MOVE_MODE_ALLOW_SRC_HOLES ((uint64_t)1 << 1)

/* ioctl numbers: never issued on macOS */
#define UFFDIO_API 0xc018aa3fUL
#define UFFDIO_REGISTER 0xc020aa00UL
#define UFFDIO_UNREGISTER 0x8010aa01UL
#define UFFDIO_COPY 0xc028aa03UL
#define UFFDIO_ZEROPAGE 0xc020aa04UL
#define UFFDIO_MOVE 0xc028aa05UL

struct uffdio_api {
  uint64_t api;
  uint64_t features;
  uint64_t ioctls;
};

struct uffdio_range {
  uint64_t start;
  uint64_t len;
};

struct uffdio_register {
  struct uffdio_range range;
  uint64_t mode;
  uint64_t ioctls;
};

struct uffdio_copy {
  uint64_t dst;
  uint64_t src;
  uint64_t len;
  uint64_t mode;
  int64_t copy;
};

struct uffdio_zeropage {
  struct uffdio_range range;
  uint64_t mode;
  int64_t zeropage;
};

struct uffdio_move {
  uint64_t dst;
  uint64_t src;
  uint64_t len;
  uint64_t mode;
  int64_t move;
};

#endif
