// The first program of a small Linux guest that only runs tcg-coherence.c: for a machine without a disk or Android.
//
//   gcc -O2 -static -o init coherence-init.c
//
// An initramfs holds it as /init and the test as /tcg-coherence. From the kernel's command line, as `NAME=value`:
//   COHERENCE_SECONDS  for each test, default 3
//   COHERENCE_TESTS    names with commas between them; default all
// It prints what the test prints, each line with the seconds since boot, then all of it again without them, in case
// the kernel wrote into the middle of one, then "coherence: exit <status>" (or "signal <n>") and "coherence: over".
// Then it powers off.
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

#define THP "/sys/kernel/mm/transparent_hugepage/"

static double uptime(void) {
    struct timespec t;
    clock_gettime(CLOCK_BOOTTIME, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}
static void mounted(const char *type, const char *at) {
    mkdir(at, 0755);
    if (mount(type, at, type, 0, NULL) && errno != EBUSY) printf("coherence: no %s: %s\n", type, strerror(errno));
}
static void set(const char *file, const char *value) {
    int fd = open(file, O_WRONLY);
    if (fd < 0 || write(fd, value, strlen(value)) < 0) printf("coherence: %s not set: %s\n", file, strerror(errno));
    if (fd >= 0) close(fd);
}
static void show(const char *file) {
    char text[256] = "";
    FILE *f = fopen(file, "r");
    if (!f || !fgets(text, sizeof text, f)) strcpy(text, "not there\n");
    if (f) fclose(f);
    printf("coherence: %s: %s", file, text);
}

int main(void) {
    mounted("devtmpfs", "/dev");
    int console = open("/dev/console", O_RDWR);
    for (int fd = 0; console >= 0 && fd < 3; fd++) dup2(console, fd);
    setvbuf(stdout, NULL, _IOLBF, 0);
    mounted("proc", "/proc");
    mounted("sysfs", "/sys");
    set(THP "enabled", "always");
    set(THP "defrag", "always");
    show(THP "enabled");
    printf("coherence: %ld CPUs online\n", sysconf(_SC_NPROCESSORS_ONLN));

    char *args[16] = {"/tcg-coherence", getenv("COHERENCE_SECONDS")}, *tests = getenv("COHERENCE_TESTS");
    if (!args[1]) args[1] = "3";
    int n = 2;
    for (char *t = tests ? strtok(tests, ",") : NULL; t && n < 15; t = strtok(NULL, ",")) args[n++] = t;

    int out[2];
    if (pipe(out)) return 1;
    pid_t child = fork();
    if (child < 0) return 1;
    if (!child) {
        dup2(out[1], 1);
        dup2(out[1], 2);
        close(out[0]);
        close(out[1]);
        execv(args[0], args);
        perror(args[0]);
        _exit(127);
    }
    close(out[1]);
    static char all[1 << 16];
    size_t held = 0;
    char line[512];
    // Until the test's own end, not the pipe's: a test that dies in `huge` leaves a child that holds it open for ever.
    FILE *from = fdopen(out[0], "r");
    int status = 0, over = 0;
    fcntl(out[0], F_SETFL, O_NONBLOCK);
    while (!over) {
        over = waitpid(child, &status, WNOHANG) == child;
        while (fgets(line, sizeof line, from)) {
            printf("[%.1f] %s", uptime(), line);
            size_t len = strlen(line);
            if (held + len < sizeof all) memcpy(all + held, line, len), held += len;
        }
        clearerr(from);
        if (!over) usleep(50000);
    }
    printf("coherence: again:\n%s", all);
    if (WIFSIGNALED(status))
        printf("coherence: signal %d\n", WTERMSIG(status));
    else
        printf("coherence: exit %d\n", WEXITSTATUS(status));
    printf("coherence: over\n");
    tcdrain(1);
    sleep(1);
    reboot(RB_POWER_OFF);
    for (;;) pause();
}
