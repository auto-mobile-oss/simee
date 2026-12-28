// simee's iOS navigation reader: a library `launch {nav_reader: true}` inserts into an app
// (DYLD_INSERT_LIBRARIES) so simee can tell which screen is showing, in any language, with no simee
// code in the app (#4038, #4086; docs/research/ios-screen-identity.md).
//
// When a view controller appears or disappears it schedules one read of the window's controller
// tree on the main queue; every appearance of one transition (a tab switch makes three) folds into
// that read, and a read equal to the last one writes nothing. Each read that changed appends a JSON
// line to
//
//   $TMPDIR/simee-nav/<pid>.jsonl
//
// which `sim_core::ios_screen` turns into screens with a key, a name and where each came from:
//
//   {"kind":"hello","v":1,"executable":"…","modules":["…"]}             once, at load
//   {"kind":"body","type":"Mod.View","body":"<View.Body's type>"}       once per root view type
//   {"kind":"state","seq":N,"t":<s>,"read_us":N,"root":<node>}           per change
//
// A node is one controller of the front window's tree, from its root to what is visible: its class (Swift
// names demangled), its role (root, tab, top, column, child, presented), its content (the type a SwiftUI
// hosting controller shows: its generic argument, or for an `AnyView` the type its storage boxes),
// and the developer's own identifiers (nib, storyboard, restoration identifier) beside the titles.
// Titles are localized, so they are names, never keys.
//
// Nothing here is a Mirror walk: every name comes from a class name, one ivar read (`_rootView`, the
// hosting view's root view, looked up by name and passed over when absent), or one Swift runtime
// call (`View.Body`'s witness for a root type, once per type). The spike's hook in Swift's throw
// path, which crashed an app, is gone: errors are #4042's.

#import <UIKit/UIKit.h>
#import <dlfcn.h>
#import <fcntl.h>
#import <malloc/malloc.h>
#import <mach-o/dyld.h>
#import <mach-o/getsect.h>
#import <mach-o/loader.h>
#import <mach/mach_time.h>
#import <objc/runtime.h>
#import <stdatomic.h>
#import <sys/stat.h>
#import <unistd.h>

#define PROTOCOL 1

static int g_fd = -1;
static char g_dir[PATH_MAX];

// ---- output ------------------------------------------------------------------------------------

struct out {
    char *buf;
    size_t len, cap;
    int full;
};

static void put_raw(struct out *o, const char *s, size_t n) {
    if (o->full || o->len + n + 1 >= o->cap) {
        o->full = 1;
        return;
    }
    memcpy(o->buf + o->len, s, n);
    o->len += n;
    o->buf[o->len] = 0;
}

static void put_s(struct out *o, const char *s) { put_raw(o, s, strlen(s)); }

// A JSON string, escaped; NULL is `null`.
static void put_json(struct out *o, const char *s) {
    if (!s) {
        put_s(o, "null");
        return;
    }
    put_raw(o, "\"", 1);
    for (const unsigned char *p = (const unsigned char *)s; *p; p++) {
        char esc[8];
        if (*p == '"' || *p == '\\') {
            esc[0] = '\\';
            esc[1] = (char)*p;
            put_raw(o, esc, 2);
        } else if (*p < 0x20) {
            snprintf(esc, sizeof esc, "\\u%04x", *p);
            put_s(o, esc);
        } else {
            put_raw(o, (const char *)p, 1);
        }
    }
    put_raw(o, "\"", 1);
}

static void put_key(struct out *o, const char *key) {
    if (o->len && o->buf[o->len - 1] != '{') put_raw(o, ",", 1);
    put_json(o, key);
    put_raw(o, ":", 1);
}

static void put_field(struct out *o, const char *key, const char *value) {
    if (!value) return;
    put_key(o, key);
    put_json(o, value);
}

static void put_int(struct out *o, const char *key, long value) {
    char n[32];
    snprintf(n, sizeof n, "%ld", value);
    put_key(o, key);
    put_s(o, n);
}

// The report's size cap: past it nothing more is appended and one `full` line says so, so a long
// session that keeps switching screens can't grow a file nobody deletes without bound.
#define REPORT_CAP (8L * 1024 * 1024)
static long g_written;

static void emit(const char *line, size_t len) {
    if (g_fd < 0) return;
    static const char full[] = "{\"kind\":\"full\",\"bytes\":8388608}\n";
    if (g_written < 0) return;
    // Reserve room for the marker, so it is always the last line.
    if (g_written + (long)len > REPORT_CAP - (long)sizeof full) {
        (void)write(g_fd, full, sizeof full - 1);
        g_written = -1;
        return;
    }
    g_written += (long)len;
    // O_APPEND: one write is one line, whole, for a reader that tails the file.
    (void)write(g_fd, line, len);
}

// ---- names -------------------------------------------------------------------------------------

typedef char *(*demangle_fn)(const char *, size_t, char *, size_t *, uint32_t);
static demangle_fn g_demangle;

// Demangled class names, kept per class: a class's name never changes, and the read runs on every
// transition. Open addressing over a fixed table and arena; a full table names without keeping.
#define NAME_SLOTS 512
#define NAME_ARENA (256 * 1024)
static struct {
    const void *cls;
    uint32_t at;
} g_names[NAME_SLOTS];
static char g_arena[NAME_ARENA];
static size_t g_arena_len;

static void demangle_into(const char *raw, char *buf, size_t size) {
    buf[0] = 0;
    if (!raw) return;
    if (g_demangle && strncmp(raw, "_Tt", 3) == 0) {
        size_t n = size;
        if (g_demangle(raw, strlen(raw), buf, &n, 0)) return;
    }
    snprintf(buf, size, "%s", raw);
}

static const char *class_name(Class cls) {
    if (!cls) return NULL;
    size_t h = ((uintptr_t)(__bridge const void *)cls >> 4) % NAME_SLOTS;
    for (size_t i = 0; i < NAME_SLOTS; i++) {
        size_t s = (h + i) % NAME_SLOTS;
        if (g_names[s].cls == (__bridge const void *)cls) return g_arena + g_names[s].at;
        if (!g_names[s].cls) {
            char buf[4096];
            demangle_into(class_getName(cls), buf, sizeof buf);
            size_t n = strlen(buf) + 1;
            if (g_arena_len + n > NAME_ARENA) break;
            memcpy(g_arena + g_arena_len, buf, n);
            g_names[s].cls = (__bridge const void *)cls;
            g_names[s].at = (uint32_t)g_arena_len;
            g_arena_len += n;
            return g_arena + g_names[s].at;
        }
    }
    static char spill[4096];
    demangle_into(class_getName(cls), spill, sizeof spill);
    return spill;
}

// The storage object of a SwiftUI hosting controller whose root view starts with an `AnyView`
// (`Hosting…<AnyView>`, or `<ModifiedContent<AnyView, …>>`, iOS 18's root): read from the hosting
// view's `_rootView` ivar, whose first word is then the `AnyView`'s one stored property, its
// storage (`AnyViewStorage<V>`). 0 for any other controller, when the ivar isn't there (another
// SwiftUI) or the word isn't a heap object.
static uintptr_t any_view_storage(UIViewController *vc, const char *cls) {
    static const char modified[] = "SwiftUI.ModifiedContent<", any[] = "SwiftUI.AnyView";
    const char *arg = cls ? strstr(cls, "Hosting") : NULL;
    arg = arg ? strchr(arg, '<') : NULL;
    if (!arg) return 0;
    arg++;
    while (strncmp(arg, modified, sizeof modified - 1) == 0) arg += sizeof modified - 1;
    if (strncmp(arg, any, sizeof any - 1) != 0 || (arg[sizeof any - 1] != '>' && arg[sizeof any - 1] != ',')) return 0;
    UIView *view = vc.viewIfLoaded;
    if (!view) return 0;
    Ivar root = class_getInstanceVariable(object_getClass(view), "_rootView");
    if (!root) return 0;
    uintptr_t word = *(const uintptr_t *)((const char *)(__bridge const void *)view + ivar_getOffset(root));
    if (!word || (word & 7) || !malloc_zone_from_ptr((const void *)word)) return 0;
    const char *name = class_name(object_getClass((__bridge id)(const void *)word));
    return name && strstr(name, "AnyViewStorage") ? word : 0;
}

// ---- View.Body -------------------------------------------------------------------------------

typedef const void *(*by_name_fn)(const char *, size_t, const void *, const void *const *);
typedef const void *(*conforms_fn)(const void *, const void *);
typedef struct {
    const void *value;
    uintptr_t state;
} md_response;
typedef __attribute__((swiftcall)) md_response (*assoc_fn)(uintptr_t, const void *, const void *, const void *, const void *);
typedef struct {
    const char *data;
    uintptr_t length;
} name_pair;
typedef __attribute__((swiftcall)) name_pair (*type_name_fn)(const void *, bool);
typedef __attribute__((swiftcall)) const char *(*case_name_fn)(const void *, const void *);

static struct {
    by_name_fn by_name;
    conforms_fn conforms;
    assoc_fn assoc;
    type_name_fn type_name;
    case_name_fn case_name;
    const void *view, *base, *body;
} g_swift;

// View's requirements follow its requirement base; Body is the one associated type (kind 7).
static void find_body_requirement(void) {
    g_swift.by_name = (by_name_fn)dlsym(RTLD_DEFAULT, "swift_getTypeByMangledNameInContext");
    g_swift.conforms = (conforms_fn)dlsym(RTLD_DEFAULT, "swift_conformsToProtocol");
    g_swift.assoc = (assoc_fn)dlsym(RTLD_DEFAULT, "swift_getAssociatedTypeWitness");
    g_swift.type_name = (type_name_fn)dlsym(RTLD_DEFAULT, "swift_getTypeName");
    g_swift.case_name = (case_name_fn)dlsym(RTLD_DEFAULT, "swift_EnumCaseName");
    g_swift.view = dlsym(RTLD_DEFAULT, "$s7SwiftUI4ViewMp");
    g_swift.base = dlsym(RTLD_DEFAULT, "$s7SwiftUI4ViewTL");
    if (!g_swift.base) return;
    for (int i = 1; i <= 16; i++) {
        uint32_t flags = ((const uint32_t *)g_swift.base)[i * 2];
        if ((flags & 0xf) == 7) {
            g_swift.body = (const uint32_t *)g_swift.base + i * 2;
            return;
        }
    }
}

// Module names that are Apple's frameworks: their types are never the app's screen.
static int framework_module(const char *m, size_t n) {
    static const char *const names[] = {"Swift", "SwiftUI", "SwiftUICore", "UIKit", "Foundation", "Combine", "Observation", "_Concurrency", "CoreGraphics", "CoreFoundation"};
    for (size_t i = 0; i < sizeof names / sizeof *names; i++)
        if (strlen(names[i]) == n && strncmp(names[i], m, n) == 0) return 1;
    return 0;
}

// The metadata of `Module.Name` (one level, no generic arguments), looked up as a struct, a
// class, then an enum; NULL when it isn't one or isn't loaded.
#define TYPE_SLOTS 64
static struct {
    char name[128];
    const void *metadata;
} g_types[TYPE_SLOTS];
static int g_types_len;

static const void *lookup_type_uncached(const char *type, size_t n);

// Kept per name, found or not: a lookup that misses searches every image (milliseconds on iOS 18).
static const void *lookup_type(const char *type, size_t n) {
    for (int i = 0; i < g_types_len; i++)
        if (strlen(g_types[i].name) == n && strncmp(g_types[i].name, type, n) == 0) return g_types[i].metadata;
    const void *metadata = lookup_type_uncached(type, n);
    if (g_types_len < TYPE_SLOTS && n < sizeof g_types[0].name) {
        memcpy(g_types[g_types_len].name, type, n);
        g_types[g_types_len].name[n] = 0;
        g_types[g_types_len++].metadata = metadata;
    }
    return metadata;
}

static const void *lookup_type_uncached(const char *type, size_t n) {
    if (!g_swift.by_name) return NULL;
    const char *dot = memchr(type, '.', n);
    if (!dot || dot == type || memchr(dot + 1, '.', n - (size_t)(dot + 1 - type))) return NULL;
    size_t module = (size_t)(dot - type), name = n - module - 1;
    static const char kinds[] = {'V', 'C', 'O'};
    for (size_t k = 0; k < sizeof kinds; k++) {
        char mangled[512];
        int len = snprintf(mangled, sizeof mangled, "%zu%.*s%zu%.*s%c", module, (int)module, type, name, (int)name, dot + 1, kinds[k]);
        if (len <= 0 || (size_t)len >= sizeof mangled) return NULL;
        const void *metadata = g_swift.by_name(mangled, (size_t)len, NULL, NULL);
        if (metadata) return metadata;
    }
    return NULL;
}

#define BODY_SLOTS 64
static char *g_bodies_done[BODY_SLOTS];
static int g_bodies;

// Writes a `body` line for `type` (`Module.Name`), once: the type is looked up as a struct, a
// class, then an enum; a type that isn't a View, or isn't found, writes nothing.
static void report_body(const char *type, size_t n) {
    if (!g_swift.by_name || !g_swift.conforms || !g_swift.assoc || !g_swift.type_name || !g_swift.view || !g_swift.body) return;
    for (int i = 0; i < g_bodies; i++)
        if (strlen(g_bodies_done[i]) == n && strncmp(g_bodies_done[i], type, n) == 0) return;
    if (g_bodies == BODY_SLOTS) return;
    char *kept = strndup(type, n);
    if (!kept) return;
    g_bodies_done[g_bodies++] = kept;
    const void *metadata = lookup_type(type, n);
    if (!metadata) return;
    const void *witnesses = g_swift.conforms(metadata, g_swift.view);
    if (!witnesses) return;
    md_response body = g_swift.assoc(0, witnesses, metadata, g_swift.base, g_swift.body);
    if (!body.value) return;
    name_pair named = g_swift.type_name(body.value, true);
    size_t cap = named.length + n + 64;
    char *line = malloc(cap);
    if (!line) return;
    struct out o = {line, 0, cap, 0};
    put_s(&o, "{");
    put_field(&o, "kind", "body");
    put_field(&o, "type", kept);
    put_key(&o, "body");
    char *text = strndup(named.data, named.length);
    put_json(&o, text);
    free(text);
    put_s(&o, "}\n");
    if (!o.full) emit(line, o.len);
    free(line);
}

// The case of the value a `navigationDestination(for:)` destination was pushed with, when that
// value is an enum of the app's: SwiftUI hosts it as `ParameterizedLazyView<Value, Content>`, whose
// first stored property is the value, at the start of the view `AnyViewStorage` keeps (each
// `ModifiedContent` around it keeps its content first). NULL for anything else. The name is the
// runtime's own (`swift_EnumCaseName`), a static string.
static const char *value_case(uintptr_t storage, const char *content) {
    static const char lazy[] = "SwiftUI.ParameterizedLazyView<", modified[] = "SwiftUI.ModifiedContent<";
    // The storage's own argument: the lazy view must lead it, behind any `ModifiedContent<`.
    const char *at = content ? strchr(content, '<') : NULL;
    if (!storage || !at || !g_swift.case_name) return NULL;
    at++;
    while (strncmp(at, modified, sizeof modified - 1) == 0) at += sizeof modified - 1;
    if (strncmp(at, lazy, sizeof lazy - 1) != 0) return NULL;
    at += sizeof lazy - 1;
    size_t n = strcspn(at, "<>, ()");
    if (at[n] != ',') return NULL;
    const void *metadata = lookup_type(at, n);
    // Enum metadata's kind is 0x201, Optional's 0x202.
    if (!metadata || (*(const uintptr_t *)metadata != 0x201 && *(const uintptr_t *)metadata != 0x202)) return NULL;
    Ivar view = class_getInstanceVariable(object_getClass((__bridge id)(const void *)storage), "view");
    if (!view) return NULL;
    return g_swift.case_name((const char *)storage + ivar_getOffset(view), metadata);
}

// The `Module.Name` tokens of a demangled type that aren't Apple's, each reported once.
static void report_bodies_in(const char *type) {
    if (!type) return;
    const char *p = type;
    while (*p) {
        size_t n = strcspn(p, "<>, ()");
        if (n) {
            const char *dot = memchr(p, '.', n);
            if (dot && dot != p && !framework_module(p, (size_t)(dot - p)) && !memchr(p, '$', n)) report_body(p, n);
            p += n;
        } else {
            p++;
        }
    }
}

// ---- the read --------------------------------------------------------------------------------

static const char *style_name(UIModalPresentationStyle s) {
    switch (s) {
    case UIModalPresentationFullScreen: return "full_screen";
#if !TARGET_OS_TV
    case UIModalPresentationPageSheet: return "page_sheet";
    case UIModalPresentationFormSheet: return "form_sheet";
    case UIModalPresentationPopover: return "popover";
#endif
    case UIModalPresentationCurrentContext: return "current_context";
    case UIModalPresentationCustom: return "custom";
    case UIModalPresentationOverFullScreen: return "over_full_screen";
    case UIModalPresentationOverCurrentContext: return "over_current_context";
    case UIModalPresentationNone: return "none";
    case UIModalPresentationAutomatic: return "automatic";
    default: return "other";
    }
}

static const char *utf8(NSString *s) { return s.length ? s.UTF8String : NULL; }

// One controller's own fields (no braces).
static void put_controller(struct out *o, UIViewController *vc) {
    const char *cls = class_name(object_getClass(vc));
    put_field(o, "class", cls);
    uintptr_t storage = any_view_storage(vc, cls);
    const char *content = storage ? class_name(object_getClass((__bridge id)(const void *)storage)) : NULL;
    put_field(o, "content", content);
    put_field(o, "value_case", value_case(storage, content));
    put_field(o, "nib", utf8(vc.nibName));
    if (vc.storyboard && [vc.storyboard respondsToSelector:NSSelectorFromString(@"name")]) {
        id name = [vc.storyboard valueForKey:@"name"];
        if ([name isKindOfClass:NSString.class]) put_field(o, "storyboard", utf8(name));
    }
    put_field(o, "restoration_id", utf8(vc.restorationIdentifier));
    put_field(o, "title", utf8(vc.title));
    put_field(o, "nav_title", utf8(vc.navigationItem.title));
    put_field(o, "tab_title", utf8(vc.tabBarItem.title));
}

// A controller's node: its fields, its navigation stack, then `next`, what it shows inside it
// (the selected tab, the top of a stack, each column of a split view, a custom container's last
// child), and `presented`, what it presents over itself.
static void put_node(struct out *o, UIViewController *vc, const char *role, long index, long count, int depth) {
    put_s(o, "{");
    put_field(o, "role", role);
    if (index >= 0) put_int(o, "index", index);
    if (count >= 0) put_int(o, "count", count);
    put_controller(o, vc);
    if (strcmp(role, "presented") == 0) {
        const char *style = style_name(vc.modalPresentationStyle);
        if ([vc isKindOfClass:UIAlertController.class])
            style = ((UIAlertController *)vc).preferredStyle == UIAlertControllerStyleActionSheet ? "action_sheet" : "alert";
        put_field(o, "style", style);
    }
    if ([vc isKindOfClass:UINavigationController.class]) {
        put_key(o, "stack");
        put_s(o, "[");
        for (UIViewController *entry in ((UINavigationController *)vc).viewControllers) {
            if (o->buf[o->len - 1] != '[') put_raw(o, ",", 1);
            put_s(o, "{");
            put_controller(o, entry);
            put_s(o, "}");
        }
        put_s(o, "]");
    }
    if (depth < 24) {
        NSArray<UIViewController *> *next = nil;
        const char *next_role = "child";
        long next_index = -1;
        if ([vc isKindOfClass:UITabBarController.class]) {
            UITabBarController *tabs = (UITabBarController *)vc;
            if (tabs.selectedViewController) next = @[ tabs.selectedViewController ];
            next_role = "tab";
            next_index = (long)tabs.selectedIndex;
            count = (long)tabs.viewControllers.count;
            // SwiftUI's tab bar on iOS 18 and later lists `tabs`, not view controllers.
            if (@available(iOS 18.0, *))
                if (!count) count = (long)tabs.tabs.count;
        } else if ([vc isKindOfClass:UINavigationController.class]) {
            UINavigationController *nav = (UINavigationController *)vc;
            if (nav.topViewController) next = @[ nav.topViewController ];
            next_role = "top";
            next_index = (long)nav.viewControllers.count - 1;
            count = -1;
        } else if ([vc isKindOfClass:UISplitViewController.class]) {
            next = vc.childViewControllers;
            next_role = "column";
            count = (long)next.count;
        } else if (vc.childViewControllers.count) {
            next = @[ vc.childViewControllers.lastObject ];
            next_index = (long)vc.childViewControllers.count - 1;
            count = (long)vc.childViewControllers.count;
        }
        if (next.count) {
            put_key(o, "next");
            put_s(o, "[");
            for (NSUInteger i = 0; i < next.count; i++) {
                if (o->buf[o->len - 1] != '[') put_raw(o, ",", 1);
                put_node(o, next[i], next_role, next.count > 1 ? (long)i : next_index, count, depth + 1);
            }
            put_s(o, "]");
        }
        UIViewController *presented = vc.presentedViewController;
        if (presented && presented.presentingViewController == vc && !presented.isBeingDismissed) {
            put_key(o, "presented");
            put_node(o, presented, "presented", -1, -1, depth + 1);
        }
    }
    put_s(o, "}");
}

static char g_line[128 * 1024], g_last[128 * 1024];
static size_t g_last_len;
static long g_seq;
static atomic_int g_pending;
static int g_bodies_scanned;

static double uptime_s(void) {
    static mach_timebase_info_data_t tb;
    if (!tb.denom) mach_timebase_info(&tb);
    return (double)mach_absolute_time() * tb.numer / tb.denom / 1e9;
}

static UIWindow *front_window(void) {
    UIWindow *best = nil;
    for (UIScene *scene in UIApplication.sharedApplication.connectedScenes) {
        if (![scene isKindOfClass:UIWindowScene.class]) continue;
        for (UIWindow *w in ((UIWindowScene *)scene).windows) {
            if (w.hidden || !w.rootViewController) continue;
            if (w.isKeyWindow) return w;
            if (!best) best = w;
        }
    }
    return best;
}

static void read_now(void *unused) {
    (void)unused;
    atomic_store(&g_pending, 0);
    double started = uptime_s();
    @autoreleasepool {
        UIWindow *window = front_window();
        if (!window) return;
        struct out body = {g_line, 0, sizeof g_line, 0};
        put_node(&body, window.rootViewController, "root", -1, -1, 0);
        if (body.full) return;
        // A read equal to the last one is the same screen: the second half of a transition.
        if (body.len == g_last_len && memcmp(g_line, g_last, body.len) == 0) return;
        memcpy(g_last, g_line, body.len);
        g_last_len = body.len;
        if (!g_bodies_scanned) {
            g_bodies_scanned = 1;
            // The root hosting controller's own views declare the tabs and links below them.
            UIViewController *rvc = window.rootViewController;
            const char *root = class_name(object_getClass(rvc));
            if (root && strstr(root, "Hosting")) {
                report_bodies_in(root);
                uintptr_t storage = any_view_storage(rvc, root);
                if (storage) report_bodies_in(class_name(object_getClass((__bridge id)(const void *)storage)));
            }
        }
        char head[128];
        // `read_us`: this read's own time on the main thread, the body lookup on the first included.
        int n = snprintf(head, sizeof head, "{\"kind\":\"state\",\"seq\":%ld,\"t\":%.6f,\"read_us\":%.0f,\"root\":", ++g_seq, started,
                         (uptime_s() - started) * 1e6);
        static char line[sizeof g_line + 128];
        if (n <= 0 || (size_t)n + g_last_len + 3 > sizeof line) return;
        memcpy(line, head, (size_t)n);
        memcpy(line + n, g_last, g_last_len);
        memcpy(line + n + g_last_len, "}\n", 2);
        emit(line, (size_t)n + g_last_len + 2);
    }
}

// The hot path: called on every appearance in the app. One flag and, the first time in a turn,
// one main-queue callout with no block (no allocation here).
static void schedule(void) {
    int expected = 0;
    if (atomic_compare_exchange_strong(&g_pending, &expected, 1)) dispatch_async_f(dispatch_get_main_queue(), NULL, read_now);
}

static void (*g_appeared)(id, SEL, BOOL);
static void (*g_disappeared)(id, SEL, BOOL);

static void appeared(id self, SEL cmd, BOOL animated) {
    g_appeared(self, cmd, animated);
    schedule();
}

static void disappeared(id self, SEL cmd, BOOL animated) {
    g_disappeared(self, cmd, animated);
    schedule();
}

// ---- load --------------------------------------------------------------------------------------

// The Swift modules the app's own images (inside its bundle) declare: the app's types are theirs.
static void put_modules(struct out *o) {
    char bundle[PATH_MAX] = {0};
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
    put_key(o, "modules");
    put_s(o, "[");
    char seen[32][128];
    int count = 0;
    size_t prefix = strlen(bundle);
    for (uint32_t i = 0; prefix && i < images; i++) {
        const char *name = _dyld_get_image_name(i);
        const struct mach_header *mh = _dyld_get_image_header(i);
        if (!mh || !name || strncmp(name, bundle, prefix) != 0) continue;
        unsigned long size = 0;
        const int32_t *records = (const int32_t *)getsectiondata((const struct mach_header_64 *)mh, "__TEXT", "__swift5_types", &size);
        for (unsigned long r = 0; records && r < size / 4; r++) {
            int32_t off = records[r];
            const char *at = (const char *)&records[r] + (off & ~3);
            const uint32_t *d = (off & 3) == 0 ? (const uint32_t *)at : (off & 3) == 1 ? *(const uint32_t *const *)at : NULL;
            // Up the parent chain to the module (kind 0): flags, then a relative parent pointer.
            for (int hops = 0; d && hops < 16; hops++) {
                // An extension's parent is the extended type's module, not the app's.
                if ((d[0] & 0x1f) == 1) break;
                if ((d[0] & 0x1f) == 0) {
                    int32_t name_off = (int32_t)d[2];
                    const char *module = name_off ? (const char *)&d[2] + name_off : NULL;
                    int known = !module || strncmp(module, "__", 2) == 0;
                    for (int k = 0; module && k < count && !known; k++) known = strcmp(seen[k], module) == 0;
                    if (!known && count < 32) {
                        snprintf(seen[count++], sizeof seen[0], "%s", module);
                        if (o->buf[o->len - 1] != '[') put_raw(o, ",", 1);
                        put_json(o, module);
                    }
                    break;
                }
                int32_t parent = (int32_t)d[1];
                if (!parent) break;
                const char *p = (const char *)&d[1] + (parent & ~1);
                d = (parent & 1) ? *(const uint32_t *const *)p : (const uint32_t *)p;
            }
        }
    }
    put_s(o, "]");
}

__attribute__((constructor)) static void simee_navreader_init(void) {
    Class vc = objc_getClass("UIViewController");
    if (!vc) return;
    const char *tmp = getenv("TMPDIR");
    if (!tmp || !*tmp) tmp = "/tmp";
    size_t n = strlen(tmp);
    snprintf(g_dir, sizeof g_dir, "%s%ssimee-nav", tmp, n && tmp[n - 1] == '/' ? "" : "/");
    mkdir(g_dir, 0700);
    char path[PATH_MAX];
    snprintf(path, sizeof path, "%s/%d.jsonl", g_dir, (int)getpid());
    // O_TRUNC: each process owns its pid's file, so a reused pid starts a fresh report.
    g_fd = open(path, O_WRONLY | O_CREAT | O_APPEND | O_TRUNC | O_CLOEXEC, 0600);
    if (g_fd < 0) return;
    g_demangle = (demangle_fn)dlsym(RTLD_DEFAULT, "swift_demangle");
    find_body_requirement();
    static char hello[8192];
    struct out o = {hello, 0, sizeof hello, 0};
    put_s(&o, "{");
    put_field(&o, "kind", "hello");
    put_int(&o, "v", PROTOCOL);
    put_field(&o, "executable", getprogname());
    put_modules(&o);
    put_s(&o, "}\n");
    if (!o.full) emit(hello, o.len);
    Method appear = class_getInstanceMethod(vc, @selector(viewDidAppear:));
    Method disappear = class_getInstanceMethod(vc, @selector(viewDidDisappear:));
    if (!appear || !disappear) return;
    g_appeared = (void (*)(id, SEL, BOOL))method_setImplementation(appear, (IMP)appeared);
    g_disappeared = (void (*)(id, SEL, BOOL))method_setImplementation(disappear, (IMP)disappeared);
}
