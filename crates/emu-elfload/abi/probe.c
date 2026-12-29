/* The size, alignment and field offsets of the C types bionic and glibc both name, for x86-64.
   `probe.sh` builds it twice and compares: as a program on the host's glibc (it prints), and for
   the NDK's bionic with clang's `-S` (a constant per row in the assembly; an NDK binary runs only
   on Android, and the numbers are compile-time ones). */
#define _GNU_SOURCE
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#ifdef __GLIBC__
/* The kernel's own B9600, a code in c_cflag: what an ioctl takes, and bionic's too. glibc's <termios.h> had the same
   until 2.42, whose B9600 is the plain number 9600. The kernel's structure gives way to glibc's of that name. */
#define termios kernel_termios
#include <asm/termbits.h>
#undef termios
enum { KERNEL_B9600 = B9600 };
#undef B9600
#endif
#include <string.h>
#include <wchar.h>
#include <locale.h>
#include <time.h>
#include <setjmp.h>
#include <signal.h>
#include <regex.h>
#include <glob.h>
#include <grp.h>
#include <pwd.h>
#include <netdb.h>
#include <poll.h>
#include <dirent.h>
#include <dlfcn.h>
#include <link.h>
#include <fcntl.h>
#include <ifaddrs.h>
#include <net/if.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <pthread.h>
#include <sched.h>
#include <semaphore.h>
#include <termios.h>
#include <ucontext.h>
#include <utime.h>
#include <malloc.h>
#include <fenv.h>
#include <fnmatch.h>
#include <sys/auxv.h>
#include <sys/random.h>
#include <sys/epoll.h>
#include <sys/inotify.h>
#include <sys/ioctl.h>
#include <sys/resource.h>
#include <sys/select.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/statvfs.h>
#include <sys/sysinfo.h>
#include <sys/time.h>
#include <sys/times.h>
#include <sys/types.h>
#include <sys/uio.h>
#include <sys/un.h>
#include <sys/utsname.h>
#include <sys/eventfd.h>
#include <sys/file.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/timerfd.h>
#include <sys/wait.h>
#include <errno.h>
#include <limits.h>
#include <unistd.h>
#ifdef __GLIBC__
#undef B9600
#define B9600 KERNEL_B9600
#endif

#ifdef PRINT
#define S(id, t) printf("size\t" #id "\t%zu\t%zu\n", sizeof(t), _Alignof(t));
#define F(id, t, f) printf("off\t" #id "." #f "\t%zu\t%zu\n", offsetof(t, f), sizeof(((t *)0)->f));
#define K(g, n) printf("const\t" #g "." #n "\t%lld\t0\n", (long long)(n));
int main(void) {
#include "layouts.def"
#include "constants.def"
    return 0;
}
#else
#define U __attribute__((used)) const unsigned long long
#define S(id, t) U sz_##id = sizeof(t); U al_##id = _Alignof(t);
#define F(id, t, f) U of_##id##__##f = offsetof(t, f); U fs_##id##__##f = sizeof(((t *)0)->f);
#define K(g, n) __attribute__((used)) const long long kc_##g##__##n = (long long)(n);
#include "layouts.def"
#include "constants.def"
#endif
