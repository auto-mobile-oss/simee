// simee's in-device accessibility helper (#2118; docs/research/a11y-tree.md "In-device helper
// spikes"): reads the accessibility tree of SpringBoard and of every focused app, the way XCTest
// does, and answers over a Unix socket.
//
// Run with one argument, the socket's host path (an in-device program shares the host's file
// system). It prints "ready" once it listens, or "unavailable: <what>" and exits 69 when a framework,
// class or symbol it needs is missing (each is looked up with dlopen, dlsym and respondsToSelector:
// first). It exits when its stdin reaches EOF, removing the socket and turning ApplicationAccessibility
// back off if it turned it on (below).
//
// Frames, both ways: a 4-byte big-endian length, then that many bytes of UTF-8 JSON. Requests:
//   {"op":"ping"}                                  -> {"t":"pong"}
//   {"op":"observe","springboard":<pid>,"wait_ms":<n>} -> {"t":"observe", ...} (below)
// Anything else answers {"t":"error","code":"bad_request","message":...}.
//
// An observation reads one tree per process (one call each; pid 0, the system-wide element, gives
// nothing): SpringBoard (its pid comes from the host, which knows the device's process tree), then
// each app on screen: RunningBoard's applications holding FrontBoard's visibility endowment (simee
// links axserver.entitlements, com.apple.runningboard.process-state, into __TEXT,__entitlements; the
// reads themselves need no entitlement), else the apps AXSpringBoardServer names as focused (iOS
// 26.5 answers; 27.2's list is empty). The keyboard is in the app's own tree and SpringBoard's
// alerts are in SpringBoard's. A node owned by another process (a web view's
// WebContent, a remote view service) is an AXRemoteElement leaf: it is read with one more call and
// its tree hung under it, once per remote element (its own tree holds a placeholder back to the host).
//
// Before a read it turns ApplicationAccessibility on when it is off (a process answers only once its
// accessibility server is loaded, and keeps it after); until then reads fail with
// kAXErrorServerNotFound (-25215), and for a few seconds after with -25218, so a read is retried until
// `wait_ms` has passed. An answer's "enabled_app_accessibility" says whether that read turned it on.
// When the helper turned it on, it turns it back off when it exits (stdin's EOF, or the listener
// closing), so the device is left as it was found; a device that had it on keeps it on. It creates
// no AXObserver: a process that does resets the switches when it exits, whoever set them.
//
// The deadline is shared: processes are read in order, each retried until `wait_ms` from the
// request has passed, so a SpringBoard that takes all of it leaves each later app one attempt (its
// error says so). The servers load at the same time once the switch is on, so splitting the wait
// would cut SpringBoard's in the window it needs most.
//
// sim_core::a11y::ios_ax parses the answer:
//   {"t":"observe","v":1,"ms":..,"enabled_app_accessibility":bool,
//    "processes":[{"pid","bundle","role":"springboard"|"app","attempts","ms",
//                  "error":string|null,"tree":node|null}]}
//   node: {"ax":"{pid=..} {uid=..}","pid","class","base","label","value","identifier","placeholder",
//          "traits","frame":[x,y,w,h] (points),"type" (XCUIElementType),"interactive","native_focus",
//          "window_context","window_display","vc","vc_title","url","remote":true (not read),
//          "remote_error","children":[node]}
//   A number that isn't finite (NaN, an infinity: JSON can't carry it) leaves its field out, as a
//   frame that isn't finite does.
#import <Foundation/Foundation.h>
#import <dlfcn.h>
#import <mach/mach_time.h>
#import <objc/message.h>
#import <objc/runtime.h>
#import <sys/socket.h>
#import <sys/un.h>
#import <unistd.h>

typedef const void *AXUIElementRef;

static AXUIElementRef (*CreateAppElement)(pid_t);
static int (*PidOf)(AXUIElementRef, pid_t *);
static int (*ValueGetValue)(CFTypeRef, int, void *);
static Boolean (*AppAxEnabled)(void);
static void (*SetAppAxEnabled)(Boolean);
static id gFramework;
static NSDictionary *gOptions;
static const char *gSocketPath;
// Whether this helper turned ApplicationAccessibility on (it turns it off again when it exits).
static volatile BOOL gEnabledByUs;

// XCTest's attribute numbers (XCTElementSnapshotRequest's, iOS 26.5 and 27.2).
enum {
    A_LABEL = 2001, A_FRAME = 2003, A_TRAITS = 2004, A_URL = 2020, A_WINDOW_CONTEXT = 2021,
    A_HSIZE = 2086, A_VSIZE = 2087, A_NATIVE_FOCUS = 2094, A_WINDOW_DISPLAY = 2123, A_BANNER = 2129,
    A_VALUE = 2158, A_PARENT = 5002, A_CLASS = 5003, A_BASE = 5004, A_USER_TESTING = 5009,
    A_IDENTIFIER = 5019, A_INTERACTIVE = 5034, A_VC_TITLE = 5041, A_VC = 5042, A_PLACEHOLDER = 5043,
    A_TYPE = 5058, A_AUTOMATION = 5063,
};
// kAXValueTypeCGRect.
static const int AX_VALUE_RECT = 3;
// The most remote subtrees one process's read follows, and the most nodes it keeps.
static NSString *const VISIBILITY = @"com.apple.frontboard.visibility";
static const NSUInteger MAX_REMOTE_READS = 32, MAX_NODES = 50000, MAX_DEPTH = 256;

static double now_ms(void) {
    static mach_timebase_info_data_t tb;
    if (!tb.denom) mach_timebase_info(&tb);
    return (double)mach_absolute_time() * tb.numer / tb.denom / 1e6;
}

static int unavailable(NSString *what) {
    printf("unavailable: %s\n", what.UTF8String);
    return 69;
}

// Loads what a read needs; nil, or what is missing.
static NSString *load(void) {
    const char *libs[] = {
        "/Developer/Library/PrivateFrameworks/XCTAutomationSupport.framework/XCTAutomationSupport",
        "/System/Library/PrivateFrameworks/AXRuntime.framework/AXRuntime",
        "/System/Library/PrivateFrameworks/AccessibilityUtilities.framework/AccessibilityUtilities",
        "/usr/lib/libAccessibility.dylib",
    };
    // RunningBoard says which apps are on screen; without it, AXSpringBoardServer does.
    dlopen("/System/Library/PrivateFrameworks/RunningBoardServices.framework/RunningBoardServices", RTLD_NOW);
    for (unsigned i = 0; i < sizeof libs / sizeof *libs; i++)
        if (!dlopen(libs[i], RTLD_NOW)) return [NSString stringWithFormat:@"%s", libs[i]];
    CreateAppElement = dlsym(RTLD_DEFAULT, "_AXUIElementCreateAppElementWithPid");
    PidOf = dlsym(RTLD_DEFAULT, "AXUIElementGetPid");
    ValueGetValue = dlsym(RTLD_DEFAULT, "AXValueGetValue");
    AppAxEnabled = dlsym(RTLD_DEFAULT, "_AXSApplicationAccessibilityEnabled");
    SetAppAxEnabled = dlsym(RTLD_DEFAULT, "_AXSApplicationAccessibilitySetEnabled");
    if (!CreateAppElement) return @"_AXUIElementCreateAppElementWithPid";
    if (!PidOf) return @"AXUIElementGetPid";
    if (!AppAxEnabled || !SetAppAxEnabled) return @"_AXSApplicationAccessibilitySetEnabled";
    Class fw = NSClassFromString(@"XCTAccessibilityFramework");
    if (!fw || ![fw instancesRespondToSelector:@selector(initForRemoteAccess)] ||
        ![fw instancesRespondToSelector:@selector(userTestingSnapshotForElement:options:error:)])
        return @"XCTAccessibilityFramework userTestingSnapshotForElement:options:error:";
    gFramework = ((id(*)(id, SEL))objc_msgSend)([fw alloc], @selector(initForRemoteAccess));
    if (!gFramework) return @"XCTAccessibilityFramework initForRemoteAccess";
    Class server = NSClassFromString(@"AXSpringBoardServer");
    if (!server || ![server respondsToSelector:@selector(server)] ||
        ![server instancesRespondToSelector:@selector(focusedApps)])
        return @"AXSpringBoardServer focusedApps";
    // XCTest's own options: its request object's parameters (the attribute numbers it derives
    // from the element snapshot's attribute names) with every bound open. `{}` reads nothing.
    Class snapshot = NSClassFromString(@"XCElementSnapshot"), request = NSClassFromString(@"XCTElementSnapshotRequest"),
          element = NSClassFromString(@"XCAccessibilityElement");
    SEL attrsSel = @selector(sanitizedElementSnapshotHierarchyAttributesForAttributes:isMacOS:);
    SEL initSel = @selector(initWithAccessibilityFramework:element:attributes:parameters:);
    if (![snapshot respondsToSelector:attrsSel] || ![request instancesRespondToSelector:initSel] ||
        ![element respondsToSelector:@selector(elementWithProcessIdentifier:)])
        return @"XCTElementSnapshotRequest";
    id attrs = ((id(*)(id, SEL, id, BOOL))objc_msgSend)(snapshot, attrsSel, nil, NO);
    id me = ((id(*)(id, SEL, pid_t))objc_msgSend)(element, @selector(elementWithProcessIdentifier:), getpid());
    NSDictionary *bounds = @{@"maxArrayCount": @INT_MAX, @"maxChildren": @INT_MAX, @"maxDepth": @INT_MAX,
                             @"traverseFromParentsToChildren": @YES};
    id req = ((id(*)(id, SEL, id, id, id, id))objc_msgSend)([request alloc], initSel, gFramework, me, attrs, bounds);
    id params = [req valueForKey:@"parameters"];
    if (![params isKindOfClass:NSDictionary.class] || ![params[@"attributes"] count]) return @"XCTElementSnapshotRequest parameters";
    gOptions = params;
    return nil;
}

// ---- Reading -------------------------------------------------------------------------------

static id attr(NSDictionary *attrs, int n) {
    id v = attrs[@(n)];
    if (!v) v = attrs[[@(n) stringValue]];
    return v == NSNull.null ? nil : v;
}

static NSString *text(id v) {
    if ([v isKindOfClass:NSString.class]) return [v length] ? v : nil;
    if ([v isKindOfClass:NSAttributedString.class]) return [v length] ? [v string] : nil;
    if ([v isKindOfClass:NSNumber.class]) return [v stringValue];
    if ([v isKindOfClass:NSURL.class]) return [v absoluteString];
    return nil;
}

// A number JSON can carry: nil when it isn't one, or isn't finite.
static NSNumber *number(id v) {
    return [v isKindOfClass:NSNumber.class] && isfinite([v doubleValue]) ? v : nil;
}

// A frame in points; nil when there is none or it isn't finite (an offscreen element's can be
// infinite, which JSON can't carry).
static NSArray *frame(id v) {
    if (!v) return nil;
    CGRect r;
    if (ValueGetValue && CFGetTypeID((__bridge CFTypeRef)v) != CFStringGetTypeID() &&
        ValueGetValue((__bridge CFTypeRef)v, AX_VALUE_RECT, &r)) {
    } else if ([v respondsToSelector:@selector(CGRectValue)]) {
        r = ((CGRect(*)(id, SEL))objc_msgSend)(v, @selector(CGRectValue));
    } else {
        return nil;
    }
    if (!isfinite(r.origin.x) || !isfinite(r.origin.y) || !isfinite(r.size.width) || !isfinite(r.size.height)) return nil;
    return @[@(r.origin.x), @(r.origin.y), @(r.size.width), @(r.size.height)];
}

// The element's AX identity, `{pid=..} {uid=[ID:n hash:0x..]}`: its description without the address.
static NSString *identity(AXUIElementRef el) {
    NSString *d = [(__bridge id)el description];
    NSRange r = [d rangeOfString:@"{"];
    return r.location == NSNotFound ? d : [d substringFromIndex:r.location];
}

// The AX error behind a read's error: XCTest's domain (code 5) carries it as "accessibility-error".
static NSInteger axCode(NSError *e) {
    id ax = e.userInfo[@"accessibility-error"];
    return [ax respondsToSelector:@selector(integerValue)] ? [ax integerValue] : e.code;
}

static NSString *describe(NSError *e) {
    return e ? [NSString stringWithFormat:@"%@ %ld (AX %ld)", e.domain, (long)e.code, (long)axCode(e)] : @"no answer";
}

static BOOL retryable(NSError *e) {
    // No answer; kAXErrorServerNotFound (-25215: the process's accessibility server isn't loaded
    // yet), -25218 (it is loading, for a few seconds after ApplicationAccessibility goes on) and
    // kAXErrorCannotComplete (-25204: busy).
    if (!e) return YES;
    NSInteger c = axCode(e);
    return c == -25215 || c == -25218 || c == -25204;
}

static id snapshotOf(AXUIElementRef el, NSError **error) {
    return ((id(*)(id, SEL, AXUIElementRef, id, NSError **))objc_msgSend)(
        gFramework, @selector(userTestingSnapshotForElement:options:error:), el, gOptions, error);
}

typedef struct {
    NSMutableSet *seen;
    NSUInteger remoteReads, nodes;
    double deadline;
} Walk;

static NSMutableDictionary *convert(NSDictionary *snap, pid_t owner, Walk *w, NSUInteger depth);

// The node a remote element is, with the tree its own process answers hung under it.
static void readRemote(NSMutableDictionary *node, AXUIElementRef el, pid_t pid, Walk *w, NSUInteger depth) {
    NSString *key = identity(el);
    if ([w->seen containsObject:key] || w->remoteReads >= MAX_REMOTE_READS) {
        node[@"remote"] = @YES;
        return;
    }
    [w->seen addObject:key];
    w->remoteReads++;
    NSError *error = nil;
    id sub = snapshotOf(el, &error);
    while (!sub && retryable(error) && now_ms() < w->deadline) {
        usleep(100 * 1000);
        error = nil;
        sub = snapshotOf(el, &error);
    }
    if (![sub isKindOfClass:NSDictionary.class]) {
        node[@"remote"] = @YES;
        node[@"remote_error"] = describe(error);
        return;
    }
    // The remote root is the element itself, seen from its own process: its children hang here.
    NSMutableArray *kids = node[@"children"];
    id children = sub[@"UIAccessibilitySnapshotKeyChildren"];
    if ([children isKindOfClass:NSArray.class])
        for (id c in children) {
            NSMutableDictionary *k = convert(c, pid, w, depth + 1);
            if (k) [kids addObject:k];
        }
}

static NSMutableDictionary *convert(NSDictionary *snap, pid_t owner, Walk *w, NSUInteger depth) {
    if (![snap isKindOfClass:NSDictionary.class] || w->nodes >= MAX_NODES || depth > MAX_DEPTH) return nil;
    w->nodes++;
    NSMutableDictionary *node = [NSMutableDictionary dictionary];
    AXUIElementRef el = (__bridge AXUIElementRef)snap[@"UIAccessibilitySnapshotKeyElement"];
    pid_t pid = 0;
    if (el) {
        PidOf(el, &pid);
        node[@"ax"] = identity(el);
    }
    node[@"pid"] = @(pid ? pid : owner);
    NSDictionary *attrs = snap[@"UIAccessibilitySnapshotKeyAttributes"];
    if (![attrs isKindOfClass:NSDictionary.class]) attrs = @{};
    struct { const char *name; int n; } texts[] = {
        {"class", A_CLASS}, {"base", A_BASE}, {"label", A_LABEL}, {"value", A_VALUE},
        {"identifier", A_IDENTIFIER}, {"placeholder", A_PLACEHOLDER}, {"vc", A_VC}, {"vc_title", A_VC_TITLE},
        {"url", A_URL},
    };
    for (unsigned i = 0; i < sizeof texts / sizeof *texts; i++) {
        NSString *s = text(attr(attrs, texts[i].n));
        if (s) node[@(texts[i].name)] = s;
    }
    struct { const char *name; int n; } numbers[] = {
        {"traits", A_TRAITS}, {"type", A_TYPE}, {"interactive", A_INTERACTIVE}, {"native_focus", A_NATIVE_FOCUS},
        {"window_context", A_WINDOW_CONTEXT}, {"window_display", A_WINDOW_DISPLAY},
    };
    for (unsigned i = 0; i < sizeof numbers / sizeof *numbers; i++) {
        NSNumber *v = number(attr(attrs, numbers[i].n));
        if (v) node[@(numbers[i].name)] = v;
    }
    NSArray *f = frame(attr(attrs, A_FRAME));
    if (f) node[@"frame"] = f;
    NSMutableArray *kids = [NSMutableArray array];
    node[@"children"] = kids;
    if (el && pid && pid != owner) {
        readRemote(node, el, pid, w, depth);
        return node;
    }
    id children = snap[@"UIAccessibilitySnapshotKeyChildren"];
    if ([children isKindOfClass:NSArray.class])
        for (id c in children) {
            NSMutableDictionary *k = convert(c, owner, w, depth + 1);
            if (k) [kids addObject:k];
        }
    return node;
}

// One process's tree, retried while its accessibility server loads.
static NSDictionary *readProcess(pid_t pid, NSString *bundle, NSString *role, double deadline) {
    NSMutableDictionary *out = [@{@"pid": @(pid), @"role": role} mutableCopy];
    if (bundle) out[@"bundle"] = bundle;
    double t0 = now_ms();
    AXUIElementRef el = CreateAppElement(pid);
    if (!el) {
        out[@"error"] = @"no application element";
        return out;
    }
    NSError *error = nil;
    id snap = nil;
    int attempts = 0;
    for (;;) {
        attempts++;
        error = nil;
        snap = snapshotOf(el, &error);
        if (snap || !retryable(error) || now_ms() >= deadline) break;
        usleep(200 * 1000);
    }
    Walk w = {[NSMutableSet set], 0, 0, deadline};
    NSMutableDictionary *tree = [snap isKindOfClass:NSDictionary.class] ? convert(snap, pid, &w, 0) : nil;
    CFRelease(el);
    out[@"attempts"] = @(attempts);
    if (tree) out[@"tree"] = tree;
    else out[@"error"] = describe(error);
    out[@"ms"] = @(now_ms() - t0);
    return out;
}

// The apps on screen, each {pid, bundle}: RunningBoard's applications holding FrontBoard's
// visibility endowment (it needs com.apple.runningboard.process-state), else AXSpringBoardServer's
// focused apps (which answers on iOS 26.5 but is empty on 27.2).
static NSArray<NSDictionary *> *visibleApps(void) {
    NSMutableArray *out = [NSMutableArray array];
    Class pred = NSClassFromString(@"RBSProcessPredicate"), desc = NSClassFromString(@"RBSProcessStateDescriptor"),
          conn = NSClassFromString(@"RBSConnection");
    SEL states = @selector(statesForPredicate:withDescriptor:error:);
    if ([pred respondsToSelector:@selector(predicateMatchingProcessTypeApplication)] && [desc respondsToSelector:@selector(descriptor)] &&
        [conn respondsToSelector:@selector(sharedInstance)] && [conn instancesRespondToSelector:states]) {
        id p = ((id(*)(id, SEL))objc_msgSend)(pred, @selector(predicateMatchingProcessTypeApplication));
        id d = ((id(*)(id, SEL))objc_msgSend)(desc, @selector(descriptor));
        NSError *error = nil;
        NSArray *found = nil;
        @try {
            [d setValue:@[VISIBILITY] forKey:@"endowmentNamespaces"];
            ((void (*)(id, SEL, unsigned long))objc_msgSend)(d, @selector(setValues:), 1);
            id c = ((id(*)(id, SEL))objc_msgSend)(conn, @selector(sharedInstance));
            found = ((id(*)(id, SEL, id, id, NSError **))objc_msgSend)(c, states, p, d, &error);
            for (id state in found) {
                id ns = [state valueForKey:@"endowmentNamespaces"];
                if (![ns respondsToSelector:@selector(containsObject:)] || ![ns containsObject:VISIBILITY]) continue;
                id handle = [state valueForKey:@"process"];
                NSNumber *pid = number([handle valueForKey:@"pid"]);
                NSString *bundle = text([[handle valueForKey:@"bundle"] valueForKey:@"identifier"]);
                if (pid) [out addObject:bundle ? @{@"pid": pid, @"bundle": bundle} : @{@"pid": pid}];
            }
        } @catch (NSException *e) {
            found = nil;
        }
        if (found) return out;
    }
    id server = ((id(*)(id, SEL))objc_msgSend)(NSClassFromString(@"AXSpringBoardServer"), @selector(server));
    NSArray *apps = ((id(*)(id, SEL))objc_msgSend)(server, @selector(focusedApps));
    for (id app in [apps isKindOfClass:NSArray.class] ? apps : @[]) {
        if (![app respondsToSelector:@selector(pid)]) continue;
        NSNumber *pid = @(((int (*)(id, SEL))objc_msgSend)(app, @selector(pid)));
        NSString *bundle = [app respondsToSelector:@selector(bundleIdentifier)] ? text([app valueForKey:@"bundleIdentifier"]) : nil;
        [out addObject:bundle ? @{@"pid": pid, @"bundle": bundle} : @{@"pid": pid}];
    }
    return out;
}

static NSDictionary *observe(NSDictionary *req) {
    double t0 = now_ms();
    NSNumber *wait = number(req[@"wait_ms"]);
    double deadline = t0 + (wait ? wait.doubleValue : 8000);
    BOOL enabledNow = NO;
    if (!AppAxEnabled()) {
        // Marked first, so a stop that lands between the two still turns it back off.
        gEnabledByUs = YES;
        SetAppAxEnabled(1);
        enabledNow = YES;
    }
    NSMutableArray *processes = [NSMutableArray array];
    NSMutableSet *done = [NSMutableSet set];
    NSNumber *sb = number(req[@"springboard"]);
    if (sb.intValue > 0) {
        [done addObject:sb];
        [processes addObject:readProcess(sb.intValue, @"com.apple.springboard", @"springboard", deadline)];
    }
    for (NSDictionary *app in visibleApps()) {
        NSNumber *pid = app[@"pid"];
        if (pid.intValue <= 0 || [done containsObject:pid]) continue;
        [done addObject:pid];
        [processes addObject:readProcess(pid.intValue, app[@"bundle"], @"app", deadline)];
    }
    return @{@"t": @"observe", @"v": @1, @"processes": processes, @"enabled_app_accessibility": @(enabledNow),
             @"ms": @(now_ms() - t0)};
}

// ---- Transport -----------------------------------------------------------------------------

static BOOL readAll(int fd, void *buf, size_t n) {
    for (size_t got = 0; got < n;) {
        ssize_t r = read(fd, (char *)buf + got, n - got);
        if (r <= 0) return NO;
        got += (size_t)r;
    }
    return YES;
}

static BOOL writeAll(int fd, const void *buf, size_t n) {
    for (size_t put = 0; put < n;) {
        ssize_t r = write(fd, (const char *)buf + put, n - put);
        if (r <= 0) return NO;
        put += (size_t)r;
    }
    return YES;
}

static const uint32_t MAX_REQUEST = 1 << 20;

static BOOL answer(int fd, NSDictionary *msg) {
    NSData *body = nil;
    @try {
        body = [NSJSONSerialization dataWithJSONObject:msg options:0 error:nil];
    } @catch (NSException *e) {
        body = nil;
    }
    if (!body) body = [@"{\"t\":\"error\",\"code\":\"encode\",\"message\":\"the answer isn't JSON\"}" dataUsingEncoding:NSUTF8StringEncoding];
    uint32_t len = htonl((uint32_t)body.length);
    return writeAll(fd, &len, 4) && writeAll(fd, body.bytes, body.length);
}

static void serve(int fd) {
    for (;;) {
        uint32_t len;
        if (!readAll(fd, &len, 4)) return;
        len = ntohl(len);
        if (len > MAX_REQUEST) {
            answer(fd, @{@"t": @"error", @"code": @"bad_request", @"message": @"request too large"});
            return;
        }
        NSMutableData *body = [NSMutableData dataWithLength:len];
        if (!readAll(fd, body.mutableBytes, len)) return;
        @autoreleasepool {
            id req = [NSJSONSerialization JSONObjectWithData:body options:0 error:nil];
            NSString *op = [req isKindOfClass:NSDictionary.class] ? req[@"op"] : nil;
            NSDictionary *msg;
            if ([op isEqual:@"ping"]) msg = @{@"t": @"pong"};
            else if ([op isEqual:@"observe"]) msg = observe(req);
            else msg = @{@"t": @"error", @"code": @"bad_request", @"message": @"unknown op"};
            if (!answer(fd, msg)) return;
        }
    }
}

// Leaves the device as the helper found it: ApplicationAccessibility goes back off if it turned it on.
static void restore(void) {
    if (gEnabledByUs) {
        gEnabledByUs = NO;
        SetAppAxEnabled(0);
    }
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    signal(SIGPIPE, SIG_IGN);
    @autoreleasepool {
        if (argc != 2) return unavailable(@"usage: axserver <socket path>");
        NSString *missing = load();
        if (missing) return unavailable(missing);
        gSocketPath = argv[1];
        struct sockaddr_un addr = {.sun_family = AF_UNIX};
        if (strlen(gSocketPath) >= sizeof addr.sun_path) return unavailable(@"socket path too long");
        strcpy(addr.sun_path, gSocketPath);
        int s = socket(AF_UNIX, SOCK_STREAM, 0);
        unlink(gSocketPath);
        if (s < 0 || bind(s, (struct sockaddr *)&addr, sizeof addr) || listen(s, 4)) {
            printf("error: socket %s: %s\n", gSocketPath, strerror(errno));
            return 1;
        }
        // Stopped by closing stdin: the host's end goes away with the host process too.
        dispatch_async(dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^{
            char buf[256];
            while (read(STDIN_FILENO, buf, sizeof buf) > 0) {}
            restore();
            unlink(gSocketPath);
            _exit(0);
        });
        // A device shutdown or a plain kill sends SIGTERM (or SIGINT, SIGHUP): put the setting back
        // then too. Only SIGKILL skips it.
        static dispatch_source_t stops[3];
        int sigs[3] = {SIGTERM, SIGINT, SIGHUP};
        for (int i = 0; i < 3; i++) {
            signal(sigs[i], SIG_IGN);
            stops[i] = dispatch_source_create(DISPATCH_SOURCE_TYPE_SIGNAL, (uintptr_t)sigs[i], 0,
                                              dispatch_get_global_queue(QOS_CLASS_UTILITY, 0));
            dispatch_source_set_event_handler(stops[i], ^{
                restore();
                unlink(gSocketPath);
                _exit(0);
            });
            dispatch_resume(stops[i]);
        }
        printf("ready\n");
        for (;;) {
            int c = accept(s, NULL, NULL);
            if (c < 0) {
                if (errno == EINTR) continue;
                break;
            }
            serve(c);
            close(c);
        }
        restore();
        unlink(gSocketPath);
    }
    return 0;
}
