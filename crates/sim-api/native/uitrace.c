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
//   $TMPDIR/simee-uitrace/<pid>.modules  written at stop, before the answer: the app's own types
//
// The trace names types without their module, so at `stop` the library lists the nominal types the
// app's own images (those inside its bundle) declare, from each image's `__swift5_types` (the
// stable Swift ABI: relative offsets to type context descriptors), with the module each is in, and
// the types of SwiftUI's images that share a name with one of them. `sim_core::agtrace::Modules`
// reads it: a version line, then `app\t<module>\t<Outer.Inner>` or `framework\t<module>\t<name>`.
//
// A kqueue watch on the directory wakes the main queue when a file is renamed into it; the command
// runs there, between the app's own main-thread work. AttributeGraph's tracing entry points are
// private, so they are looked up by name each time and their absence is an answer, not a crash.

#include <dispatch/dispatch.h>
#include <dlfcn.h>
#include <fcntl.h>
#include <limits.h>
#include <mach-o/dyld.h>
#include <mach-o/getsect.h>
#include <mach-o/loader.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define PROTOCOL "1"
#define MODULES_VERSION "1"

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

// Swift context descriptors (swift/ABI/Metadata.h): `flags` (the kind in its low 5 bits), then a
// relative pointer to the parent (indirect when its low bit is set), then, for modules and types,
// a relative pointer to the name.
enum { KIND_MODULE = 0, KIND_CLASS = 16, KIND_STRUCT = 17, KIND_ENUM = 18 };

static int is_type(uint32_t kind) { return kind == KIND_CLASS || kind == KIND_STRUCT || kind == KIND_ENUM; }

static const uint32_t *parent_of(const uint32_t *d) {
    int32_t off = (int32_t)d[1];
    if (!off) return NULL;
    const char *at = (const char *)&d[1] + (off & ~1);
    return (off & 1) ? *(const uint32_t *const *)at : (const uint32_t *)at;
}

static const char *name_of(const uint32_t *d) {
    int32_t off = (int32_t)d[2];
    return off ? (const char *)&d[2] + off : NULL;
}

// `<module>\t<Outer.Inner>` for a type descriptor into `out`; 0 if it isn't a nominal type or the
// chain is odd. Extensions and anonymous contexts (a private type's) add no name.
static int describe(const uint32_t *d, char *out, size_t size) {
    if (!is_type(d[0] & 0x1f)) return 0;
    const uint32_t *types[8];
    int n = 0;
    const char *module = NULL;
    for (int hops = 0; d && hops < 16; d = parent_of(d), hops++) {
        uint32_t kind = d[0] & 0x1f;
        if (kind == KIND_MODULE) {
            module = name_of(d);
            break;
        }
        if (is_type(kind)) {
            if (n == 8 || !name_of(d)) return 0;
            types[n++] = d;
        }
    }
    if (!module || !n) return 0;
    int at = snprintf(out, size, "%s\t", module);
    for (int i = n - 1; i >= 0 && at > 0 && (size_t)at < size; i--) at += snprintf(out + at, size - at, "%s%s", name_of(types[i]), i ? "." : "");
    return at > 0 && (size_t)at < size;
}

// Calls `each(descriptor, ctx)` for every type an image's `__swift5_types` (and `__swift5_types2`,
// noncopyable types) lists; Objective-C class entries are passed over.
static void each_type(const struct mach_header *mh, void (*each)(const uint32_t *, void *), void *ctx) {
    static const char *sections[] = {"__swift5_types", "__swift5_types2"};
    for (int s = 0; s < 2; s++) {
        unsigned long size = 0;
        const int32_t *records = (const int32_t *)getsectiondata((const struct mach_header_64 *)mh, "__TEXT", sections[s], &size);
        for (unsigned long i = 0; records && i < size / 4; i++) {
            int32_t off = records[i];
            const char *at = (const char *)&records[i] + (off & ~3);
            const uint32_t *d = (off & 3) == 0 ? (const uint32_t *)at : (off & 3) == 1 ? *(const uint32_t *const *)at : NULL;
            if (d) each(d, ctx);
        }
    }
}

// The app's own type names, kept to find SwiftUI's that share one.
struct listing {
    FILE *out;
    char **names;
    size_t count, cap;
};

static void list_app_type(const uint32_t *d, void *ctx) {
    struct listing *l = ctx;
    char line[1024];
    if (!describe(d, line, sizeof line)) return;
    fprintf(l->out, "app\t%s\n", line);
    if (l->count == l->cap) {
        size_t cap = l->cap ? l->cap * 2 : 256;
        char **grown = realloc(l->names, cap * sizeof *grown);
        if (!grown) return;
        l->names = grown;
        l->cap = cap;
    }
    char *name = strdup(strchr(line, '\t') + 1);
    if (name) l->names[l->count++] = name;
}

static void list_shared_type(const uint32_t *d, void *ctx) {
    struct listing *l = ctx;
    char line[1024];
    if (!describe(d, line, sizeof line)) return;
    const char *name = strchr(line, '\t') + 1;
    for (size_t i = 0; i < l->count; i++) {
        if (strcmp(l->names[i], name) == 0) {
            fprintf(l->out, "framework\t%s\n", line);
            return;
        }
    }
}

// Writes <pid>.modules: the types of the images inside the app's bundle (the directory of its
// executable), then SwiftUI's types of the same names.
static void write_modules(void) {
    char path[PATH_MAX], tmp[PATH_MAX], bundle[PATH_MAX] = {0};
    uint32_t images = _dyld_image_count();
    for (uint32_t i = 0; i < images; i++) {
        const struct mach_header *mh = _dyld_get_image_header(i);
        const char *name = _dyld_get_image_name(i);
        if (mh && name && mh->filetype == MH_EXECUTE) {
            snprintf(bundle, sizeof bundle, "%s", name);
            char *slash = strrchr(bundle, '/');
            if (slash) slash[1] = 0;
            break;
        }
    }
    if (!bundle[0]) return;
    path_for(path, sizeof path, ".modules");
    snprintf(tmp, sizeof tmp, "%s.tmp", path);
    struct listing l = {fopen(tmp, "w"), NULL, 0, 0};
    if (!l.out) return;
    fputs(MODULES_VERSION "\n", l.out);
    size_t prefix = strlen(bundle);
    for (uint32_t i = 0; i < images; i++) {
        const char *name = _dyld_get_image_name(i);
        const struct mach_header *mh = _dyld_get_image_header(i);
        if (mh && name && strncmp(name, bundle, prefix) == 0) each_type(mh, list_app_type, &l);
    }
    // A shared name's `framework` line carries the module the type's own metadata records:
    // "SwiftUICore" for most types SwiftUICore declares, "SwiftUI" for one it records as SwiftUI's.
    for (uint32_t i = 0; l.count && i < images; i++) {
        const char *name = _dyld_get_image_name(i);
        const struct mach_header *mh = _dyld_get_image_header(i);
        if (mh && name && (strstr(name, "/SwiftUI.framework/") || strstr(name, "/SwiftUICore.framework/"))) each_type(mh, list_shared_type, &l);
    }
    for (size_t i = 0; i < l.count; i++) free(l.names[i]);
    free(l.names);
    fclose(l.out);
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
        write_modules();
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
