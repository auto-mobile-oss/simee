// simee's CarPlayApp shim (#831): works around an Apple bug in iOS 27 simulator runtimes.
//
// iOS 27's CarPlayApp (DashBoard's -[DBEnvironmentConfiguration effectiveVehicleAppearancePreference])
// calls -[CARSession appearancePreference], which the runtime's CarKit doesn't implement, so it
// dies with "unrecognized selector" on every connect and the car display stays black. This adds the
// method, returning 0 (the vehicle has no appearance preference), only where the class lacks it: a
// runtime whose CarKit has it is left untouched.
//
// simee inserts it with the device launchd's DYLD_INSERT_LIBRARIES while CarPlay is on, so every
// process started meanwhile loads it: it does nothing outside CarPlayApp (`CarPlay`), allocates
// nothing and links only libobjc.

#include <objc/runtime.h>
#include <os/log.h>
#include <stdlib.h>
#include <string.h>

static long simee_appearance_preference(id self, SEL cmd) {
    (void)self;
    (void)cmd;
    return 0;
}

__attribute__((constructor)) static void simee_carplay_shim(void) {
    const char *name = getprogname();
    if (name == NULL || strcmp(name, "CarPlay") != 0) {
        return;
    }
    Class session = objc_getClass("CARSession");
    SEL sel = sel_registerName("appearancePreference");
    if (session == Nil) {
        return;
    }
    if (class_respondsToSelector(session, sel)) {
        // The runtime's CarKit has the method: Apple fixed the bug, and the shim isn't needed
        // (scripts/bench/carplay-check.sh looks for this line).
        os_log(OS_LOG_DEFAULT, "simee-carplay-shim: not needed, CARSession has appearancePreference");
        return;
    }
    if (class_addMethod(session, sel, (IMP)simee_appearance_preference, "q16@0:8")) {
        os_log(OS_LOG_DEFAULT, "simee-carplay-shim: added -[CARSession appearancePreference]");
    }
}
