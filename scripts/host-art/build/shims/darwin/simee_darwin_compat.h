/* Force-included (-include) into every C and C++ file of the macOS host ART build.
 * Maps glibc's large-file names to the plain macOS ones: off_t, struct stat and the file
 * calls are already 64-bit there. */
#ifndef SIMEE_DARWIN_COMPAT_H
#define SIMEE_DARWIN_COMPAT_H
#if defined(__APPLE__)

#include <sys/types.h>
#include <sys/stat.h>
#include <fcntl.h>
#include <unistd.h>
#include <dirent.h>
#include <signal.h>

#include <errno.h>
#include <pthread.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/socket.h>

/* Field names of struct stat's timespecs */
#define st_atim st_atimespec
#define st_mtim st_mtimespec
#define st_ctim st_ctimespec

/* glibc's (with _GNU_SOURCE) for C; libbase defines it for C++ */
#if !defined(TEMP_FAILURE_RETRY) && !defined(__cplusplus)
#define TEMP_FAILURE_RETRY(exp)            \
  ({                                       \
    __typeof__(exp) _rc;                   \
    do {                                   \
      _rc = (exp);                         \
    } while (_rc == -1 && errno == EINTR); \
    _rc;                                   \
  })
#endif

/* macOS has no real-time signals. libcore interrupts blocked I/O threads with SIGRTMAX - 2
 * (AsynchronousCloseMonitor, linux_close.cpp, NativeThread.c); SIGRTMAX - 2 is SIGUSR2 here,
 * which neither ART on a host nor libcore uses for anything else. (OpenJDK's macOS port uses
 * SIGIO for the same job.) */
#ifndef SIGRTMAX
#define SIGRTMAX (SIGUSR2 + 2)
#endif

#ifndef IPV6_ADD_MEMBERSHIP
#define IPV6_ADD_MEMBERSHIP IPV6_JOIN_GROUP
#define IPV6_DROP_MEMBERSHIP IPV6_LEAVE_GROUP
#endif

/* Linux-only memory and file-sealing calls ART reaches only in a zygote or with the CMC
 * collector, neither of which runs on a macOS host. The constants are Linux's; the calls fail
 * with ENOSYS (fcntl rejects the unknown command with EINVAL). */
#define F_ADD_SEALS 1033
#define F_GET_SEALS 1034
#define F_SEAL_SEAL 0x0001
#define F_SEAL_SHRINK 0x0002
#define F_SEAL_GROW 0x0004
#define F_SEAL_WRITE 0x0008
#define F_SEAL_FUTURE_WRITE 0x0010
#ifndef MFD_CLOEXEC
#define MFD_CLOEXEC 0x0001U
#define MFD_ALLOW_SEALING 0x0002U
#endif
#define MREMAP_MAYMOVE 1
#define MREMAP_FIXED 2
#define MREMAP_DONTUNMAP 4
#ifndef MAP_FIXED_NOREPLACE
#define MAP_FIXED_NOREPLACE 0x100000
#endif
/* getrusage() of the calling thread, for a GC trace counter: the process's on macOS */
#define RUSAGE_THREAD RUSAGE_SELF
/* Linux's async MTE fault code, which no macOS SIGSEGV carries */
#ifndef SEGV_MTEAERR
#define SEGV_MTEAERR 8
#endif
#define __NR_userfaultfd 282
#define __NR_ioctl 29
static inline void* mremap(void* old_address, size_t old_size, size_t new_size, int flags, ...) {
  (void)old_address;
  (void)old_size;
  (void)new_size;
  (void)flags;
  errno = ENOSYS;
  return MAP_FAILED;
}

typedef off_t off64_t;
#define stat64 stat
#define fstat64 fstat
#define lstat64 lstat
#define fstatat64 fstatat
#define lseek64 lseek
#define pread64 pread
#define pwrite64 pwrite
#define ftruncate64 ftruncate
#define truncate64 truncate
#define open64 open
#define openat64 openat
#define creat64 creat
#define flock64 flock
#define F_SETLK64 F_SETLK
#define F_SETLKW64 F_SETLKW
#define F_GETLK64 F_GETLK
#define dirent64 dirent
#define readdir64 readdir
#define readdir64_r readdir_r
#define statvfs64 statvfs
#define fstatvfs64 fstatvfs
#define mmap64 mmap
#define fopen64 fopen

#endif
#endif
