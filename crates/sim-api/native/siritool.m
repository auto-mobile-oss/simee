// simee's in-device Siri tool (#2486): starts a Siri request with typed text, the way XCTest's
// XCUISiriService.activate(voiceRecognitionText:) does. XCTest asks testmanagerd, whose
// XCTDSiriInterface sends AssistantServices' -[AFSettingsConnection startUIRequestWithText:] to
// assistantd; this tool sends the same message itself. Siri opens over the screen and answers the
// text as if it had been spoken.
//
// Usage: siritool ask <text>
//
// Prints "ok" once assistantd has the request (the connection's barrier) and Siri can take it, not
// when Siri's answer is on screen. Prints "off: ..." when Siri is turned off on the device
// (assistantd ignores a request then, and testmanagerd refuses one), "unavailable: ..." when this
// runtime has no such class or method (each is looked up and checked first), and "declined: <why>"
// when SpringBoard will dismiss the request at once: its +[AFUISiriSession availabilityState]
// refuses a request while the device hasn't been unlocked since boot ("locked"), or while
// +[AFConnection isAvailable] is NO ("no-network": no network path, and no on-device understanding
// for the device's language). iOS 26.5's simulator is the second: Siri flashes "Siri Not Available:
// Data for using Siri is downloading" and SpringBoard logs "No network. Not starting the request".
// The tool reads the same AssistantServices inputs SpringBoard does (AssistantUI itself takes a
// third of a second to load). AFConnection's network monitor starts optimistic, so the tool waits
// for Network.framework's first path update (a few milliseconds) before it reads it.
//
// assistantd serves the settings connection only to clients with the com.apple.assistant.settings
// (or com.apple.assistant.client) entitlement; simee links it into __TEXT,__entitlements, where the
// simulator reads a program's entitlements. Without it assistantd drops the connection and nothing
// opens.
#import <Foundation/Foundation.h>
#import <Network/Network.h>
#import <dlfcn.h>
#import <objc/message.h>
#import <objc/runtime.h>

static const char *ASSISTANT_SERVICES = "/System/Library/PrivateFrameworks/AssistantServices.framework/AssistantServices";

// The longest wait for Network.framework's first path update: it comes in a few milliseconds; a
// device whose network stack is wedged must not hang the tool.
static const int64_t FIRST_PATH_TIMEOUT_NS = 500 * NSEC_PER_MSEC;

// Starts AFConnection's network monitor (the one +[AFConnection isAvailable] reads), then waits for
// a path monitor of our own to deliver its first update: both start from the same evaluation, so
// by then AFConnection's has left its optimistic start.
static void settle_network(Class connectionClass) {
    SEL begin = sel_registerName("beginMonitoringAvailability");
    if ([connectionClass respondsToSelector:begin]) {
        ((void (*)(id, SEL))objc_msgSend)(connectionClass, begin);
    }
    nw_path_monitor_t monitor = nw_path_monitor_create();
    dispatch_semaphore_t first = dispatch_semaphore_create(0);
    __block BOOL seen = NO;
    nw_path_monitor_set_queue(monitor, dispatch_queue_create("simee.siri.path", DISPATCH_QUEUE_SERIAL));
    nw_path_monitor_set_update_handler(monitor, ^(nw_path_t path) {
        (void)path;
        if (!seen) {
            seen = YES;
            dispatch_semaphore_signal(first);
        }
    });
    nw_path_monitor_start(monitor);
    dispatch_semaphore_wait(first, dispatch_time(DISPATCH_TIME_NOW, FIRST_PATH_TIMEOUT_NS));
    nw_path_monitor_cancel(monitor);
}

// Why SpringBoard will refuse a Siri request now, as +[AFUISiriSession availabilityState] decides
// it, or NULL when it will take one. Each input is looked up first; a missing one isn't a refusal.
static const char *decline_reason(void *services, Class connectionClass) {
    BOOL (*unlocked)(void) = (BOOL (*)(void))dlsym(services, "AFHasUnlockedSinceBoot");
    if (unlocked && !unlocked()) {
        return "locked";
    }
    SEL available = sel_registerName("isAvailable");
    if ([connectionClass respondsToSelector:available] && !((BOOL(*)(id, SEL))objc_msgSend)(connectionClass, available)) {
        return "no-network";
    }
    return NULL;
}

int main(int argc, char **argv) {
    @autoreleasepool {
        if (argc != 3 || strcmp(argv[1], "ask") != 0) {
            fprintf(stderr, "usage: siritool ask <text>\n");
            return 2;
        }
        void *services = dlopen(ASSISTANT_SERVICES, RTLD_NOW);
        if (!services) {
            printf("unavailable: this runtime has no AssistantServices framework\n");
            return 0;
        }
        Class prefsClass = NSClassFromString(@"AFPreferences");
        SEL shared = sel_registerName("sharedPreferences");
        SEL enabled = sel_registerName("assistantIsEnabled");
        if (!prefsClass || ![prefsClass respondsToSelector:shared]) {
            printf("unavailable: this runtime has no AFPreferences.sharedPreferences\n");
            return 0;
        }
        id prefs = ((id(*)(id, SEL))objc_msgSend)(prefsClass, shared);
        if (![prefs respondsToSelector:enabled]) {
            printf("unavailable: this runtime's AFPreferences has no assistantIsEnabled\n");
            return 0;
        }
        if (!((BOOL(*)(id, SEL))objc_msgSend)(prefs, enabled)) {
            printf("off: Siri is turned off on this device; turn it on in Settings > Apple Intelligence & Siri (or Siri)\n");
            return 0;
        }
        Class connectionClass = NSClassFromString(@"AFSettingsConnection");
        SEL start = sel_registerName("startUIRequestWithText:");
        SEL barrier = sel_registerName("barrier");
        if (!connectionClass || ![connectionClass instancesRespondToSelector:start]) {
            printf("unavailable: this runtime has no -[AFSettingsConnection startUIRequestWithText:]\n");
            return 0;
        }
        // Without the barrier the tool can't tell when assistantd has the request, and exiting
        // first drops it: don't send one that may never arrive.
        if (![connectionClass instancesRespondToSelector:barrier]) {
            printf("unavailable: this runtime has no -[AFSettingsConnection barrier]\n");
            return 0;
        }
        Class afConnection = NSClassFromString(@"AFConnection");
        if (afConnection) {
            settle_network(afConnection);
        }
        id connection = [[connectionClass alloc] init];
        NSString *text = [NSString stringWithUTF8String:argv[2]];
        if (!connection || !text) {
            printf("unavailable: AFSettingsConnection didn't start\n");
            return 0;
        }
        ((void (*)(id, SEL, id))objc_msgSend)(connection, start, text);
        // The request is sent asynchronously: wait until assistantd has it before exiting, which
        // would otherwise drop it with the connection.
        ((void (*)(id, SEL))objc_msgSend)(connection, barrier);
        // SpringBoard decides at once whether to start it: read the same inputs it reads.
        const char *declined = afConnection ? decline_reason(services, afConnection) : NULL;
        if (declined) {
            printf("declined: %s\n", declined);
            return 0;
        }
        printf("ok\n");
    }
    return 0;
}
