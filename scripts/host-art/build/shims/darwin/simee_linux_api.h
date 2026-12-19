/* Linux socket families, structures and calls that libcore's natives name, for macOS.
 * The address families take values macOS doesn't use, so a socket() of one fails with
 * EAFNOSUPPORT, and the Linux-only calls fail with ENOSYS. Included by simee's
 * <netpacket/packet.h>, <linux/rtnetlink.h>, <sys/capability.h>, <sys/prctl.h> and
 * <sys/sendfile.h> shims. */
#ifndef SIMEE_LINUX_API_H
#define SIMEE_LINUX_API_H

#include <errno.h>
#include <stdint.h>
#include <sys/socket.h>
#include <sys/types.h>
#include <unistd.h>

/* Above macOS's AF_MAX, so never a family macOS reports. */
#define AF_PACKET 250
#define PF_PACKET AF_PACKET
#define AF_NETLINK 251
#define PF_NETLINK AF_NETLINK

struct sockaddr_ll {
  unsigned short sll_family;
  unsigned short sll_protocol;
  int sll_ifindex;
  unsigned short sll_hatype;
  unsigned char sll_pkttype;
  unsigned char sll_halen;
  unsigned char sll_addr[8];
};

struct sockaddr_nl {
  unsigned short nl_family;
  unsigned short nl_pad;
  uint32_t nl_pid;
  uint32_t nl_groups;
};

#define NETLINK_ROUTE 0
#define NETLINK_INET_DIAG 4
#define RTMGRP_LINK 0x1
#define RTMGRP_NEIGH 0x4
#define RTMGRP_IPV4_IFADDR 0x10
#define RTMGRP_IPV6_IFADDR 0x100
#define RTMGRP_IPV6_ROUTE 0x400

struct ucred {
  pid_t pid;
  uid_t uid;
  gid_t gid;
};

#define _LINUX_CAPABILITY_VERSION_3 0x20080522
#define _LINUX_CAPABILITY_U32S_3 2
typedef struct __user_cap_header_struct {
  uint32_t version;
  int pid;
} * cap_user_header_t;
typedef struct __user_cap_data_struct {
  uint32_t effective;
  uint32_t permitted;
  uint32_t inheritable;
} * cap_user_data_t;

static inline int capget(cap_user_header_t h, cap_user_data_t d) {
  (void)h;
  (void)d;
  errno = ENOSYS;
  return -1;
}
static inline int capset(cap_user_header_t h, const cap_user_data_t d) {
  (void)h;
  (void)d;
  errno = ENOSYS;
  return -1;
}

static inline int prctl(int option, ...) {
  (void)option;
  errno = ENOSYS;
  return -1;
}
#define PR_GET_DUMPABLE 3
#define PR_SET_DUMPABLE 4
#define PR_SET_NO_NEW_PRIVS 38
#define PR_CAPBSET_DROP 24

/* Linux's sendfile: copies with pread/write (macOS's sendfile only sends to sockets). */
static inline ssize_t simee_sendfile(int out_fd, int in_fd, off_t* offset, size_t count) {
  char buf[64 * 1024];
  size_t done = 0;
  off_t pos = offset ? *offset : 0;
  while (done < count) {
    size_t want = count - done < sizeof(buf) ? count - done : sizeof(buf);
    ssize_t n = offset ? pread(in_fd, buf, want, pos) : read(in_fd, buf, want);
    if (n < 0) {
      if (done) break;
      return -1;
    }
    if (n == 0) break;
    ssize_t w = 0;
    while (w < n) {
      ssize_t r = write(out_fd, buf + w, (size_t)(n - w));
      if (r < 0) {
        if (done + (size_t)w) goto out;
        return -1;
      }
      w += r;
    }
    done += (size_t)n;
    pos += n;
  }
out:
  if (offset) *offset = pos;
  return (ssize_t)done;
}
#define sendfile64 simee_sendfile

#endif
