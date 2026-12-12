// simee's home-screen icon drag shim (#1841): lets a touch drag move icons on iOS 27.2.
//
// On iOS 27.2 SpringBoard pauses every home-screen icon view for reason 0x20 ("other"):
// -[SBHomeScreenController iconManager:configureIconView:forIcon:] is `[iconView setPaused:YES
// forReason:0x20]`, and nothing clears that bit. -[SBIconView canStartDrags] is NO while the view is
// paused, so a long press lifts the icon and the lift is cancelled at once: no touch, timing or force
// changes it (docs/research/icon-lift.md "The gate on iOS 27.2"). This wraps that configure method:
// after it runs, the icon view gets `setPaused:NO forReason:0x20`, which clears that one bit and
// keeps any other pause (content visibility, editing, reuse) as SpringBoard set it.
//
// simee inserts it with the device launchd's DYLD_INSERT_LIBRARIES (`drag_and_drop`'s icon_drags)
// and restarts SpringBoard, so every process started meanwhile loads it: it does nothing outside
// SpringBoard, allocates nothing and links only libobjc. Every class and selector is looked up at
// runtime and its type encoding checked: a runtime without them (or with another signature) is left
// untouched, never crashed.

#include <objc/message.h>
#include <objc/runtime.h>
#include <os/log.h>
#include <stdbool.h>
#include <stdlib.h>
#include <string.h>

// The pause reason SpringBoard's configure method sets on every icon view (SBIconViewPauseReason
// "other" on iOS 27.2).
#define SIMEE_PAUSE_REASON_OTHER 0x20ULL

typedef void (*configure_fn)(id, SEL, id, id, id);
typedef void (*set_paused_fn)(id, SEL, bool, unsigned long long);

static configure_fn g_configure;
static SEL g_set_paused;

static void simee_configure_icon_view(id self, SEL cmd, id manager, id icon_view, id icon) {
    g_configure(self, cmd, manager, icon_view, icon);
    if (icon_view != nil && class_respondsToSelector(object_getClass(icon_view), g_set_paused)) {
        ((set_paused_fn)objc_msgSend)(icon_view, g_set_paused, false, SIMEE_PAUSE_REASON_OTHER);
    }
}

// True when `types` (a method's type encoding) names a method returning void whose arguments after
// self and _cmd are `args`, in order: offsets are skipped. "v40@0:8@16@24@32" with args "@@@".
static bool simee_signature(const char *types, const char *args) {
    if (types == NULL || types[0] != 'v') {
        return false;
    }
    const char *p = types + 1;
    // self, _cmd, then each argument: one type character (no qualifiers, structs or pointers here),
    // then its offset digits.
    char seen[8];
    size_t n = 0;
    while (*p != '\0') {
        while (*p >= '0' && *p <= '9') {
            p++;
        }
        if (*p == '\0') {
            break;
        }
        if (n == sizeof(seen)) {
            return false;
        }
        seen[n++] = *p++;
    }
    size_t want = strlen(args);
    return n == want + 2 && seen[0] == '@' && seen[1] == ':' && memcmp(seen + 2, args, want) == 0;
}

__attribute__((constructor)) static void simee_icon_drag_shim(void) {
    const char *name = getprogname();
    if (name == NULL || strcmp(name, "SpringBoard") != 0) {
        return;
    }
    Class controller = objc_getClass("SBHomeScreenController");
    Class icon_view = objc_getClass("SBIconView");
    SEL configure = sel_registerName("iconManager:configureIconView:forIcon:");
    g_set_paused = sel_registerName("setPaused:forReason:");
    if (controller == Nil || icon_view == Nil) {
        os_log(OS_LOG_DEFAULT, "simee-icon-drag-shim: not installed, no SBHomeScreenController or SBIconView");
        return;
    }
    Method configure_method = class_getInstanceMethod(controller, configure);
    Method paused_method = class_getInstanceMethod(icon_view, g_set_paused);
    // setPaused:(BOOL)forReason:(unsigned long long): "v28@0:8B16Q20".
    if (configure_method == NULL || paused_method == NULL || !simee_signature(method_getTypeEncoding(configure_method), "@@@")
        || !simee_signature(method_getTypeEncoding(paused_method), "BQ")) {
        os_log(OS_LOG_DEFAULT, "simee-icon-drag-shim: not installed, SpringBoard has no configureIconView or setPaused:forReason: of the known signature");
        return;
    }
    g_configure = (configure_fn)method_getImplementation(configure_method);
    // class_replaceMethod overrides on the controller's own class even when the method is inherited.
    class_replaceMethod(controller, configure, (IMP)simee_configure_icon_view, method_getTypeEncoding(configure_method));
    os_log(OS_LOG_DEFAULT, "simee-icon-drag-shim: icon views stay unpaused for reason 0x20");
}
