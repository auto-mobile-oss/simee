// simee's SwiftUI update tracer: a library `launch {ui_trace: true}` inserts into an app
// (DYLD_INSERT_LIBRARIES) so `ui_updates` can ask the app's AttributeGraph to trace its own updates
// for a window of time. Nothing runs until it is asked: it adds no thread and no timer, and
// tracing is off until `start`.
//
// The host talks to it through files, because a simulator app's files are the host's:
//
//   $TMPDIR/simee-uitrace/<pid>.ready   written at load: the protocol version
//   $TMPDIR/simee-uitrace/<pid>.cmd     the host renames a file here: `start` or `stop`
//   $TMPDIR/simee-uitrace/<pid>.ack     the answer: `<command> ok` or `<command> error: <why>`
//   $TMPDIR/simee-uitrace/<pid>-NNNN.ag-trace   what AttributeGraph writes between start and stop
//
// A kqueue watch on the directory wakes the main queue when a file is renamed into it; the command
// runs there, between the app's own main-thread work. AttributeGraph's tracing entry points are
// private, so they are looked up by name each time and their absence is an answer, not a crash.

#include <dispatch/dispatch.h>
#include <dlfcn.h>
#include <fcntl.h>
#include <limits.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define PROTOCOL "1"

// AGGraphStartTracing(graph, flags): a NULL graph is every graph of the process; the flags are the trace level (1 enables).
typedef void (*start_fn)(void *graph, uint32_t flags);
// AGGraphStopTracing(graph): ends the trace and closes its file.
typedef void (*stop_fn)(void *graph);

static char g_dir[PATH_MAX];
static int g_tracing;

static void path_for(char *out, size_t size, const char *suffix) {
    snprintf(out, size, "%s/%d%s", g_dir, (int)getpid(), suffix);
}

// Writes `text` to <pid><suffix> whole: a reader sees the old file or the new one.
static void put(const char *suffix, const char *text) {
    char path[PATH_MAX], tmp[PATH_MAX];
    path_for(path, sizeof path, suffix);
    snprintf(tmp, sizeof tmp, "%s.tmp", path);
    FILE *f = fopen(tmp, "w");
    if (!f) return;
    fputs(text, f);
    fclose(f);
    rename(tmp, path);
}

static const char *run(const char *command) {
    start_fn start = (start_fn)dlsym(RTLD_DEFAULT, "AGGraphStartTracing");
    stop_fn stop = (stop_fn)dlsym(RTLD_DEFAULT, "AGGraphStopTracing");
    if (!start || !stop) return "error: AttributeGraph is not loaded in this process (not a SwiftUI app)";
    // `start` or `start <level>`: AttributeGraph's trace level (1 updates, 3 also writes and
    // invalidations, which `ui_updates` reads for skips and causes).
    if (strncmp(command, "start", 5) == 0 && (command[5] == 0 || command[5] == ' ')) {
        if (g_tracing) return "error: already tracing";
        long level = command[5] ? strtol(command + 6, NULL, 10) : 1;
        if (level < 1 || level > 7) return "error: level must be 1 to 7";
        char prefix[PATH_MAX];
        path_for(prefix, sizeof prefix, "");
        // AttributeGraph names its file <AG_TRACE_FILE>-NNNN.ag-trace.
        setenv("AG_TRACE_FILE", prefix, 1);
        start(NULL, (uint32_t)level);
        g_tracing = 1;
        return "ok";
    }
    if (strcmp(command, "stop") == 0) {
        if (!g_tracing) return "error: not tracing";
        stop(NULL);
        g_tracing = 0;
        return "ok";
    }
    return "error: unknown command";
}

// Runs the command file, if there is one, and answers it.
static void check(void) {
    char path[PATH_MAX], claimed[PATH_MAX], command[32] = {0}, answer[256];
    path_for(path, sizeof path, ".cmd");
    path_for(claimed, sizeof claimed, ".cmd.claimed");
    // Claimed by rename, then read: a command renamed over the file after this point is a new file
    // that stays for the next check, never one read-then-unlinked unseen.
    if (rename(path, claimed) != 0) return;
    FILE *f = fopen(claimed, "r");
    if (!f) return;
    if (fgets(command, sizeof command, f)) command[strcspn(command, "\r\n")] = 0;
    fclose(f);
    unlink(claimed);
    snprintf(answer, sizeof answer, "%s %s\n", command, run(command));
    put(".ack", answer);
}

__attribute__((constructor)) static void simee_uitrace_init(void) {
    const char *tmp = getenv("TMPDIR");
    if (!tmp || !*tmp) tmp = "/tmp";
    size_t n = strlen(tmp);
    snprintf(g_dir, sizeof g_dir, "%s%ssimee-uitrace", tmp, n && tmp[n - 1] == '/' ? "" : "/");
    mkdir(g_dir, 0700);
    int fd = open(g_dir, O_EVTONLY);
    if (fd < 0) return;
    dispatch_source_t watch = dispatch_source_create(DISPATCH_SOURCE_TYPE_VNODE, (uintptr_t)fd, DISPATCH_VNODE_WRITE, dispatch_get_main_queue());
    if (!watch) {
        close(fd);
        return;
    }
    dispatch_source_set_event_handler(watch, ^{
      check();
    });
    dispatch_resume(watch);
    put(".ready", PROTOCOL "\n");
}
