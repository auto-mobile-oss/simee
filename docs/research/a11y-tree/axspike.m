// Throwaway spike for #2117 (docs/research/a11y-tree.md "In-device helper spikes"): not shipped.
//
// Build (iOS simulator SDK, entitlement linked into __TEXT,__entitlements as hingerelay does):
//   xcrun clang -target arm64-apple-ios15.0-simulator -isysroot "$(xcrun --sdk iphonesimulator --show-sdk-path)" \
//     -fobjc-arc -framework Foundation -Wl,-sectcreate,__TEXT,__entitlements,axspike.entitlements \
//     axspike.m -o axspike && codesign -fs - axspike
// Run in a device (the same spawnWithPath: as Device::spawn): xcrun simctl spawn <udid> $PWD/axspike <mode> ...
//   read <pid>...            one userTestingSnapshotForElement: per pid (0 = system-wide), node count and time
//   dump <pid> [maxlines]     the snapshot's nodes, one line each (S3 compares two dumps)
//   deep <pid>                the pid's snapshot, then one more call per remote subtree (web views)
//   request <pid>             how XCTest builds the call (its attributes and options) and its own snapshot
//   front                     the system-wide element's focused applications (empty in the spike)
//   keys <pid>                the snapshot's top-level keys and their value types
//   observe <seconds> [lo hi]...  AXObserverCreate(0) on the system-wide element for every id in each range,
//                             printing each notification received (S2)
//   ax [automation 0|1] [app 0|1]  print (and set) _AXSAutomationEnabled and _AXSApplicationAccessibilityEnabled (S4)
#import <Foundation/Foundation.h>
#import <dlfcn.h>
#import <mach/mach_time.h>
#import <objc/message.h>
#import <objc/runtime.h>

typedef const void *AXUIElementRef;
typedef const void *AXObserverRef;
typedef void (*ObserverCallback)(AXObserverRef, AXUIElementRef, int, CFTypeRef, void *);

static AXUIElementRef (*SystemWide)(void);
static AXUIElementRef (*CreateApplication)(pid_t);
static int (*ObserverCreate)(pid_t, ObserverCallback, AXObserverRef *);
static int (*ObserverAdd)(AXObserverRef, AXUIElementRef, int, void *);
static CFRunLoopSourceRef (*ObserverSource)(AXObserverRef);
static int (*PidOf)(AXUIElementRef, pid_t *);
static Boolean (*AutomationEnabled)(void);
static void (*SetAutomationEnabled)(Boolean);
static Boolean (*AppAxEnabled)(void);
static void (*SetAppAxEnabled)(Boolean);

static double now_ms(void) {
    static mach_timebase_info_data_t tb;
    if (!tb.denom) mach_timebase_info(&tb);
    return (double)mach_absolute_time() * tb.numer / tb.denom / 1e6;
}

static void *sym(const char *name) {
    void *p = dlsym(RTLD_DEFAULT, name);
    if (!p) printf("missing symbol %s\n", name);
    return p;
}

static id framework;

static int load(void) {
    const char *libs[] = {
        "/Developer/Library/PrivateFrameworks/XCTAutomationSupport.framework/XCTAutomationSupport",
        "/System/Library/PrivateFrameworks/AXRuntime.framework/AXRuntime",
        "/usr/lib/libAccessibility.dylib",
    };
    for (unsigned i = 0; i < 3; i++)
        if (!dlopen(libs[i], RTLD_NOW)) printf("dlopen %s: %s\n", libs[i], dlerror());
    SystemWide = sym("AXUIElementCreateSystemWide");
    CreateApplication = dlsym(RTLD_DEFAULT, "_AXUIElementCreateAppElementWithPid");
    if (!CreateApplication) CreateApplication = sym("AXUIElementCreateApplication");
    ObserverCreate = sym("AXObserverCreate");
    ObserverAdd = sym("AXObserverAddNotification");
    ObserverSource = sym("AXObserverGetRunLoopSource");
    PidOf = sym("AXUIElementGetPid");
    AutomationEnabled = sym("_AXSAutomationEnabled");
    SetAutomationEnabled = sym("_AXSSetAutomationEnabled");
    AppAxEnabled = sym("_AXSApplicationAccessibilityEnabled");
    SetAppAxEnabled = sym("_AXSApplicationAccessibilitySetEnabled");
    Class c = NSClassFromString(@"XCTAccessibilityFramework");
    if (!c || ![c instancesRespondToSelector:@selector(userTestingSnapshotForElement:options:error:)]) {
        printf("unavailable: XCTAccessibilityFramework userTestingSnapshotForElement:options:error:\n");
        return 0;
    }
    framework = ((id(*)(id, SEL))objc_msgSend)([c alloc], @selector(initForRemoteAccess));
    return SystemWide && CreateApplication;
}

static AXUIElementRef element(pid_t pid) { return pid ? CreateApplication(pid) : SystemWide(); }

static NSDictionary *options(void) {
    // XCTest's own options: its default parameters, all unbounded, plus the AX attribute numbers its
    // request object derives from the element-snapshot attribute names (the `request` mode prints them).
    // AXSPIKE_OPTS=empty|nil tries other shapes (empty: a nil snapshot and no error; nil: IllegalArgument).
    const char *o = getenv("AXSPIKE_OPTS");
    if (o && !strcmp(o, "empty")) return @{};
    if (o && !strcmp(o, "nil")) return nil;
    static NSDictionary *cached;
    if (cached) return cached;
    id attrs = ((id(*)(id, SEL, id, BOOL))objc_msgSend)(NSClassFromString(@"XCElementSnapshot"),
        @selector(sanitizedElementSnapshotHierarchyAttributesForAttributes:isMacOS:), nil, NO);
    id req = ((id(*)(id, SEL, id, id, id, id))objc_msgSend)([NSClassFromString(@"XCTElementSnapshotRequest") alloc],
        @selector(initWithAccessibilityFramework:element:attributes:parameters:), framework,
        ((id(*)(id, SEL, pid_t))objc_msgSend)(NSClassFromString(@"XCAccessibilityElement"), @selector(elementWithProcessIdentifier:), getpid()),
        attrs, @{@"maxArrayCount": @INT_MAX, @"maxChildren": @INT_MAX, @"maxDepth": @INT_MAX, @"traverseFromParentsToChildren": @YES});
    cached = [req valueForKey:@"parameters"];
    return cached;
}

static id snapshot(pid_t pid, NSError **error) {
    SEL s = @selector(userTestingSnapshotForElement:options:error:);
    return ((id(*)(id, SEL, AXUIElementRef, id, NSError **))objc_msgSend)(framework, s, element(pid), options(), error);
}

static NSArray *children(id node) {
    if (![node isKindOfClass:NSDictionary.class]) return @[];
    id c = node[@"UIAccessibilitySnapshotKeyChildren"];
    return [c isKindOfClass:NSArray.class] ? c : @[];
}

static void walk(id node, int depth, NSUInteger *count, NSUInteger *maxDepth, NSMutableArray *lines) {
    (*count)++;
    if ((NSUInteger)depth > *maxDepth) *maxDepth = depth;
    if (lines && [node isKindOfClass:NSDictionary.class]) {
        // The element (its description carries pid and the remote uid: S3), then every attribute.
        NSString *el = [[node[@"UIAccessibilitySnapshotKeyElement"] description] stringByReplacingOccurrencesOfString:@"\n" withString:@" "];
        NSMutableString *line = [NSMutableString stringWithFormat:@"%*s%@ |", depth, "", el];
        NSDictionary *attrs = node[@"UIAccessibilitySnapshotKeyAttributes"];
        for (id k in [[attrs allKeys] sortedArrayUsingSelector:@selector(compare:)]) {
            NSString *v = [[attrs[k] description] stringByReplacingOccurrencesOfString:@"\n" withString:@" "];
            v = [v stringByReplacingOccurrencesOfString:@"    " withString:@""];
            if (v.length > 60) v = [v substringToIndex:60];
            [line appendFormat:@" %@=%@", k, v];
        }
        [lines addObject:line];
    }
    for (id c in children(node)) walk(c, depth + 1, count, maxDepth, lines);
}

static int cmd_read(int argc, char **argv, BOOL dump, int maxLines) {
    for (int i = 0; i < argc; i++) {
        pid_t pid = atoi(argv[i]);
        NSError *error = nil;
        double t0 = now_ms();
        id snap = snapshot(pid, &error);
        double t1 = now_ms();
        NSUInteger count = 0, depth = 0;
        NSMutableArray *lines = dump ? [NSMutableArray array] : nil;
        if (snap) walk(snap, 0, &count, &depth, lines);
        printf("pid %d: %s nodes=%lu depth=%lu ms=%.1f error=%s\n", pid, snap ? class_getName([snap class]) : "nil",
               (unsigned long)count, (unsigned long)depth, t1 - t0, error ? error.description.UTF8String : "none");
        int n = 0;
        for (NSString *l in lines) {
            if (maxLines && n++ >= maxLines) break;
            printf("%s\n", l.UTF8String);
        }
    }
    return 0;
}

static int cmd_keys(pid_t pid) {
    NSError *error = nil;
    id snap = snapshot(pid, &error);
    if (![snap isKindOfClass:NSDictionary.class]) {
        printf("snapshot %s error=%s\n", snap ? [[snap description] UTF8String] : "nil", error.description.UTF8String);
        return 1;
    }
    for (NSString *k in snap) printf("%s: %s\n", k.UTF8String, class_getName([snap[k] class]));
    return 0;
}

static void callback(AXObserverRef o, AXUIElementRef el, int note, CFTypeRef info, void *refcon) {
    pid_t pid = 0;
    if (el && PidOf) PidOf(el, &pid);
    NSString *desc = info ? [[(__bridge id)info description] stringByReplacingOccurrencesOfString:@"\n" withString:@" "] : @"";
    if (desc.length > 120) desc = [desc substringToIndex:120];
    printf("%.0f note %d pid %d info %s\n", now_ms(), note, pid, desc.UTF8String);
    fflush(stdout);
}

static int cmd_observe(int seconds, int argc, char **argv) {
    if (!ObserverCreate || !ObserverAdd || !ObserverSource) return 69;
    AXObserverRef observer = NULL;
    int err = ObserverCreate(0, callback, &observer);
    printf("AXObserverCreate(0) = %d\n", err);
    if (err || !observer) return 1;
    AXUIElementRef sw = SystemWide();
    int ok = 0, failed = 0;
    NSMutableDictionary<NSNumber *, NSNumber *> *errors = [NSMutableDictionary dictionary];
    for (int i = 0; i + 1 < argc; i += 2) {
        for (int n = atoi(argv[i]); n <= atoi(argv[i + 1]); n++) {
            int e = ObserverAdd(observer, sw, n, NULL);
            if (e) { failed++; errors[@(e)] = @([errors[@(e)] intValue] + 1); } else ok++;
        }
    }
    printf("registered %d, refused %d %s\n", ok, failed, errors.description.UTF8String);
    CFRunLoopAddSource(CFRunLoopGetCurrent(), ObserverSource(observer), kCFRunLoopDefaultMode);
    printf("ready %.0f pid %d\n", now_ms(), getpid());
    fflush(stdout);
    CFRunLoopRunInMode(kCFRunLoopDefaultMode, seconds, false);
    return 0;
}

// How XCTest itself builds the call: its request object's attributes and parameters (what it passes
// as `options`), then its own snapshot.
static int cmd_request(pid_t pid) {
    id attrs = ((id(*)(id, SEL, id, BOOL))objc_msgSend)(NSClassFromString(@"XCElementSnapshot"),
        @selector(sanitizedElementSnapshotHierarchyAttributesForAttributes:isMacOS:), nil, NO);
    id el = ((id(*)(id, SEL, pid_t))objc_msgSend)(NSClassFromString(@"XCAccessibilityElement"), @selector(elementWithProcessIdentifier:), pid);
    id req = ((id(*)(id, SEL, id, id, id, id))objc_msgSend)([NSClassFromString(@"XCTElementSnapshotRequest") alloc],
        @selector(initWithAccessibilityFramework:element:attributes:parameters:), framework, el, attrs,
        @{@"maxArrayCount": @INT_MAX, @"maxChildren": @INT_MAX, @"maxDepth": @INT_MAX, @"traverseFromParentsToChildren": @YES});
    printf("attributes: %s\n", [[[req valueForKey:@"attributes"] description] UTF8String]);
    printf("parameters: %s\n", [[[req valueForKey:@"parameters"] description] UTF8String]);
    NSError *error = nil;
    double t0 = now_ms();
    id snap = ((id(*)(id, SEL, NSError **))objc_msgSend)(req, @selector(accessibilitySnapshotOrError:), &error);
    printf("accessibilitySnapshot: %s ms=%.1f error=%s\n", snap ? class_getName([snap class]) : "nil", now_ms() - t0, error.description.UTF8String);
    return 0;
}

// Remote subtrees: nodes whose element belongs to another process (WebContent, a remote view
// service, the keyboard) come back as a leaf (`AXRemoteElement`). Read each with one more call,
// recursively, and report per process.
// A remote subtree's own tree holds a placeholder for the parent it is hosted in: `seen` (pid and
// remote uid, the element's description without its address) keeps each element to one read.
static NSMutableSet *seen;
static NSString *identity(AXUIElementRef el) {
    NSString *d = [(__bridge id)el description];
    NSRange r = [d rangeOfString:@"{"];
    return r.location == NSNotFound ? d : [d substringFromIndex:r.location];
}
static void remotes(id node, pid_t owner, NSMutableArray *out) {
    AXUIElementRef el = (__bridge AXUIElementRef)node[@"UIAccessibilitySnapshotKeyElement"];
    pid_t pid = 0;
    if (el) PidOf(el, &pid);
    if (el && pid && pid != owner) {
        if (![seen containsObject:identity(el)]) { [seen addObject:identity(el)]; [out addObject:node]; }
        return;
    }
    for (id c in children(node)) remotes(c, owner, out);
}

static int cmd_deep(pid_t pid) {
    NSMutableArray *queue = [NSMutableArray array];
    seen = [NSMutableSet set];
    NSError *error = nil;
    double t0 = now_ms();
    id root = snapshot(pid, &error);
    NSUInteger total = 0, calls = 1;
    NSUInteger count = 0, depth = 0;
    if (root) walk(root, 0, &count, &depth, nil);
    total += count;
    printf("root pid %d: nodes=%lu error=%s\n", pid, (unsigned long)count, error ? error.description.UTF8String : "none");
    remotes(root, pid, queue);
    while (queue.count && calls < 50) {
        id node = queue.firstObject;
        [queue removeObjectAtIndex:0];
        AXUIElementRef el = (__bridge AXUIElementRef)node[@"UIAccessibilitySnapshotKeyElement"];
        pid_t rp = 0;
        PidOf(el, &rp);
        SEL s = @selector(userTestingSnapshotForElement:options:error:);
        NSError *e = nil;
        id sub = ((id(*)(id, SEL, AXUIElementRef, id, NSError **))objc_msgSend)(framework, s, el, options(), &e);
        calls++;
        count = 0; depth = 0;
        NSMutableArray *lines = getenv("AXSPIKE_DUMP") ? [NSMutableArray array] : nil;
        if (sub) walk(sub, 0, &count, &depth, lines);
        for (NSString *l in lines) printf("%s\n", l.UTF8String);
        total += count;
        printf("remote pid %d %s: nodes=%lu error=%s\n", rp, [[(__bridge id)el description] UTF8String], (unsigned long)count,
               e ? e.description.UTF8String : "none");
        if (sub) {
            [seen addObject:identity(el)];
            for (id c in children(sub)) remotes(c, rp, queue);
        }
    }
    printf("total nodes=%lu calls=%lu ms=%.1f\n", (unsigned long)total, (unsigned long)calls, now_ms() - t0);
    return 0;
}

// The system-wide element's focused applications (what is frontmost), without RunningBoard.
static int cmd_front(void) {
    NSError *error = nil;
    id sw = ((id(*)(id, SEL, AXUIElementRef))objc_msgSend)(NSClassFromString(@"XCAccessibilityElement"), @selector(elementWithAXUIElement:), SystemWide());
    id v = ((id(*)(id, SEL, id, id, NSError **))objc_msgSend)(framework, @selector(attributesForElement:attributes:error:),
        sw, @[@"XC_kAXXCAttributeFocusedApplications"], &error);
    printf("focused: %s error=%s\n", [[v description] UTF8String], error.description.UTF8String);
    return 0;
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    @autoreleasepool {
        if (!load()) return 69;
        if (argc < 2) return 2;
        NSString *mode = @(argv[1]);
        if ([mode isEqualToString:@"read"]) return cmd_read(argc - 2, argv + 2, NO, 0);
        if ([mode isEqualToString:@"dump"]) return cmd_read(1, argv + 2, YES, argc > 3 ? atoi(argv[3]) : 0);
        if ([mode isEqualToString:@"request"]) return cmd_request(atoi(argv[2]));
        if ([mode isEqualToString:@"front"]) return cmd_front();
        if ([mode isEqualToString:@"deep"]) return cmd_deep(atoi(argv[2]));
        if ([mode isEqualToString:@"keys"]) return cmd_keys(atoi(argv[2]));
        if ([mode isEqualToString:@"observe"]) return cmd_observe(atoi(argv[2]), argc - 3, argv + 3);
        // `ax [automation 0|1] [app 0|1]`: print both switches, set the ones named, print them again.
        if ([mode isEqualToString:@"ax"]) {
            printf("before: automation=%d app_accessibility=%d\n", AutomationEnabled(), AppAxEnabled());
            for (int i = 2; i + 1 < argc; i += 2) {
                Boolean on = atoi(argv[i + 1]) != 0;
                if (!strcmp(argv[i], "automation")) SetAutomationEnabled(on);
                if (!strcmp(argv[i], "app")) SetAppAxEnabled(on);
            }
            printf("after: automation=%d app_accessibility=%d\n", AutomationEnabled(), AppAxEnabled());
            return 0;
        }
    }
    return 2;
}
