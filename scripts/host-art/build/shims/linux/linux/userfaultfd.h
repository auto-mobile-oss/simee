/* <linux/userfaultfd.h> for hosts whose kernel headers predate UFFDIO_MOVE (Linux 6.8), as on
 * Ubuntu 22.04's 5.15: what ART's mark_compact.cc names, from Linux's UAPI. At run time the
 * runtime asks the kernel for UFFD_FEATURE_MOVE and falls back to copying without it. */
#include_next <linux/userfaultfd.h>

#ifndef UFFDIO_MOVE
#include <linux/ioctl.h>
#include <linux/types.h>

#define _UFFDIO_MOVE (0x05)
#define UFFDIO_MOVE _IOWR(UFFDIO, _UFFDIO_MOVE, struct uffdio_move)
#define UFFD_FEATURE_MOVE (1 << 16)
#define UFFDIO_MOVE_MODE_DONTWAKE ((__u64)1 << 0)
#define UFFDIO_MOVE_MODE_ALLOW_SRC_HOLES ((__u64)1 << 1)

struct uffdio_move {
  __u64 dst;
  __u64 src;
  __u64 len;
  __u64 mode;
  /* written by the ioctl: the bytes moved, or a negative errno */
  __s64 move;
};
#endif
