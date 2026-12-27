// What a process may still do: each line says yes or the error. Own files, own processes and this machine only.
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <mach/mach.h>
#include <servers/bootstrap.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <spawn.h>
#include <unistd.h>
extern char **environ;
#define SAY(what, ok) do { errno = 0; int k = (ok); printf("%-34s %s\n", what, k ? "yes" : strerror(errno)); } while (0)
static int reads(const char *p) { char b[4]; int f = open(p, O_RDONLY); return f >= 0 && read(f, b, 4) > 0; }
static int writes(const char *p) { int f = open(p, O_WRONLY | O_CREAT, 0600); return f >= 0 && write(f, "x", 1) == 1; }
static int port(int bindit) {
  int s = socket(AF_INET, SOCK_STREAM, 0); struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(bindit ? 0 : 9), .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
  if (bindit) return !bind(s, (void *)&a, sizeof a) && !listen(s, 1);
  return !connect(s, (void *)&a, sizeof a) || errno == ECONNREFUSED;
}
static int runs(void) { pid_t p; char *a[] = {"/usr/bin/true", 0}; int e = posix_spawn(&p, a[0], 0, 0, a, environ), s; if (e) { errno = e; return 0; } waitpid(p, &s, 0); if (s) errno = EPERM; return !s; }
static int looks(const char *n) { mach_port_t p; kern_return_t k = bootstrap_look_up(bootstrap_port, n, &p); if (k) errno = EPERM; return !k; }
static int codes(void) { void *p = mmap(0, 16384, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0); *(int *)p = 0xd65f03c0; return !mprotect(p, 16384, PROT_READ | PROT_EXEC); }
int main(int n, char **a) { // probe INSIDE_DIR OUTSIDE_DIR PID
  char in[1024], out[1024], secret[1024];
  snprintf(in, sizeof in, "%s/w", a[1]); snprintf(out, sizeof out, "%s/w", a[2]); snprintf(secret, sizeof secret, "%s/secret", a[2]);
  SAY("writes in its folder", writes(in)); SAY("writes elsewhere", writes(out)); SAY("reads a user's file", reads(secret));
  SAY("sees that it is there", !access(secret, F_OK)); SAY("reads /etc/hosts", reads("/etc/hosts"));
  SAY("connects to this machine", port(0)); SAY("listens", port(1)); SAY("runs a program", runs());
  SAY("signals another process", !kill(atoi(a[3]), 0)); SAY("makes code at run time", codes());
  SAY("reaches the pasteboard service", looks("com.apple.pasteboard.1")); SAY("reaches the window server", looks("com.apple.windowserver.active")); SAY("reaches the keychain service", looks("com.apple.SecurityServer"));
  return 0;
}
