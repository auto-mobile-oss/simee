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
//   {"op":"screen"} -> {"t":"screen","screen":{"px":[w,h],"pt":[w,h],"scale":n}|null} (mainScreen; not
//                      behind the request in hand)
//   {"op":"observe","springboard":<pid>[,"springboard_bundle":<id>],"wait_ms":<n>} -> {"t":"observe", ...} (below;
//                     "screen" is the main display as it is now: mainScreen; "voiceover" is whether VoiceOver
//                     is switched on, null when this runtime can't say)
//   {"op":"settle","springboard":<pid>,"wait_ms":<n>}  -> {"t":"settle", ...} (Watching, below)
//   {"op":"automation","assert":bool[,"marker":path,"lock":path,"token":string]} or {"op":"automation","stop":true}
//                  -> {"t":"automation","automation":bool,"app_accessibility":bool,"prior_automation":bool,
//                      "prior_app_accessibility":bool,"turned_off":bool} (Automation mode, below)
//   {"op":"act","ax":<identity>,"action":<n>[,"value":v][,"custom":<name>]}
//                  -> {"t":"acted","accepted":bool,"ax_error":<n>[,"offered":bool,"custom_actions":[name]]}
//                     (Acting, below)
//   {"op":"point","ax":<identity>} -> {"t":"point","at":[x,y]|null} (Acting, below)
//   {"op":"reader_focus","timeout_ms":<n>} -> {"t":"reader_focus","ax":<identity>|null,"hint":string|null,
//                      "processes":[{"pid":<pid>,"elements":<n>,"answered":<n>,"ax_error":<n>}],"late":bool}
//                     (The screen reader's focus, below)
//   {"op":"watch"} -> {"t":"watching","automation":bool,"enabled_app_accessibility":bool}, then
//                     {"t":"trigger","n":<notification>,"pid":<pid>,"event":<4002's event>,"ms":<n>}
//                     and {"t":"event","type":"announcement","text":..,"pid":..,"bundle":..,"ms":<n>}
//                     frames until the client closes the connection (Watching, below)
//   {"op":"defaults","argv":[<defaults' arguments>]} -> {"t":"defaults","out":..,"err":..} or
//                     {"t":"defaults","stock":true,"why":..} (Preferences, below)
// Anything else answers {"t":"error","code":"bad_request","message":...}. Each connection is
// served on its own thread; requests run one at a time (a `defaults` doesn't wait for them).
//
// Preferences (#2744). `defaults` answers what the device's own `defaults` prints for the forms
// simee's locale, accessibility, keyboard_layout and defaults_read/defaults_write run, through
// CFPreferences (public API) in the current user's domain on any host, as `defaults` reads and
// writes: `read <domain>`, `read <domain> <key>`, `write <domain> <key> -string|-int|-integer|-float|
// -bool|-boolean|-array <value...>` and `delete <domain> <key>`, the domain a name or -g /
// NSGlobalDomain. A read synchronizes the domain first, so it sees another process's write. A
// string reads as itself, anything else as its description (a boolean as 1 or 0, an array as its
// old-style plist); a missing key's stderr is iOS 26's words (internal: see noKey). Every other
// form, a value that doesn't parse or that stock parses differently (an -array element that opens
// like a plist, a -bool of 1 or 0), and a domain with nothing in it answer "stock": the host runs
// the device's `defaults` for it, so its words are the stock tool's. A write or delete cfprefsd
// doesn't take puts the prior value back and answers an error, never "stock" (changed, below).
// The host asks on a connection of its own, so a preference never waits behind an observation.
//
// An observation reads one tree per process (one call each; pid 0, the system-wide element, gives
// nothing): SpringBoard (its pid comes from the host, which knows the device's process tree), then
// each app on screen: RunningBoard's applications holding FrontBoard's visibility endowment (simee
// links axserver.entitlements, com.apple.runningboard.process-state, into __TEXT,__entitlements; the
// reads themselves need no entitlement), else the apps AXSpringBoardServer names as focused (iOS
// 26.5 answers; 27.2's list is empty; the other platforms have no such method). The same program,
// built for its SDK, reads tvOS, watchOS and visionOS (#2522): "springboard" is then that platform's
// shell (PineBoard, Carousel, SurfBoard) and "springboard_bundle" its bundle id. The keyboard is in the app's own tree and SpringBoard's
// alerts are in SpringBoard's. A node owned by another process (a web view's
// WebContent, a remote view service) is an AXRemoteElement leaf: it is read with one more call and
// its tree hung under it, once per remote element (its own tree holds a placeholder back to the host).
//
// Before a read it turns ApplicationAccessibility on when it is off (a process answers only once its
// accessibility server is loaded, and keeps it after); until then reads fail with
// kAXErrorServerNotFound (-25215), and for a few seconds after with -25218, so a read is retried until
// `wait_ms` has passed (a web view's process that does not answer: by reading its app again). An answer's "enabled_app_accessibility" says whether that read turned it on.
// When the helper turned it on, it turns it back off when it exits (stdin's EOF, or the listener
// closing), so the device is left as it was found; a device that had it on keeps it on, unless it
// was watched (below).
//
// The deadline is shared: processes are read in order, each retried until `wait_ms` from the
// request has passed, so a SpringBoard that takes all of it leaves each later app one attempt (its
// error says so). The servers load at the same time once the switch is on, so splitting the wait
// would cut SpringBoard's in the window it needs most.
//
// Watching (#2119; sim_core::a11y::watch). The first `watch` or `settle` creates one pid-0
// AXObserver on the system-wide element, run on its own thread's run loop, for the notifications in
// NOTES (spike S2). Each becomes a trigger frame on every watching connection, except:
//   - 1021 (an app resumed or suspended) only for an app that is on screen or was at the last 1021
//     (or when the set on screen changed): background processes send several a second for about a
//     minute after boot;
//   - a 4002 whose event is RunLoopIsIdle or AnimationsNonActive: an app's answer to the settle
//     actions, counted for `settle`, never a trigger.
// The observer also gets UIAccessibility's announcements (1008, NOTE_ANNOUNCEMENT; #3048), with
// VoiceOver off once ApplicationAccessibility is on: each becomes an event frame with the announced
// text (the payload's "data"), the posting app's pid and, when it is on screen, its bundle. It
// changes nothing on screen, so it is never a trigger.
// A process that created a pid-0 AXObserver turns ApplicationAccessibility and automation mode off
// when it exits, whoever turned them on (spike S4): a watched device is left with both off.
//
// `settle` follows owner decision C on #2119: when automation mode is already on
// (_AXSAutomationEnabled), it runs the run-loop-idle (0x7fa) and animations-done (0x7fb) actions
// on each app on screen (SpringBoard when none is) and waits up to `wait_ms` for their 4002 answers,
// which come only in automation mode; it answers
//   {"t":"settle","automation":bool,"apps":n,"idle":n,"animations_done":n,"ms":n}
// at once with automation false and nothing run when automation mode is off. It never turns
// automation mode on: per settle it was unreliable, and it changes the tree.
//
// Automation mode (#2120; sim_core::a11y::ios_automation). `automation` answers the device's
// AutomationEnabled and ApplicationAccessibilityEnabled switches, now and as the helper found them
// (before its first assert). With "assert":true it turns automation mode on, and turns it on again
// before each observe or settle that finds it off (an XCUITest runner turns both off when its
// session ends). "turned_off" says something did, while asserting. At exit (stdin's EOF, SIGTERM,
// SIGINT, SIGHUP) it puts both back as it found them, or both off once something turned automation
// mode off (that runner's session is over: its end left both off). Unless the host sent
// {"op":"automation","stop":true} first (it restores, and removes the marker, itself), a restore
// that took removes the assert's marker (under its lock file, only while it still holds `token`):
// the host died, and the next start mustn't replay it. Seeing something turn automation mode off
// while asserting, it records "turned_off":true in the marker too, so the host's stop and a later
// recovery restore both off when its answer is lost. A reporting helper never sets automation
// mode. An observer's exit may reset the switches after the restore, and SIGKILL skips it: the
// host runs this program again as a one-shot setter once the helper is gone,
//   axserver --switches <automation 0|1> <app accessibility 0|1>
// which sets automation mode, then ApplicationAccessibility, holds them for SET_HOLD_MS against a
// reset still on its way, prints {"automation":bool,"app_accessibility":bool} and exits 0 (69 when
// the setters are missing). It creates no observer, so its exit changes nothing. `axserver
// --switches` alone only prints them.
// Every observe answer says whether automation mode was on ("automation").
//
// Acting (#2429; sim_a11y::ios_act). `act` performs one accessibility action on an element the last
// `observe` read, named by its identity ("ax", as that read gave it): AXUIElementPerformAction, or
// AXUIElementPerformActionWithValue with "value". The elements of the last read are kept (only
// until the next one), so the element is the one the host located in that read: an identity the
// last read didn't hold answers {"t":"error","code":"stale"}. The action numbers are UIKit's
// (UIAccessibility's _iosAccessibilityPerformAction:withValue:fencePort:, iOS 26.5 and 27.2):
// 2003 scroll to visible, 2004/2005 increment/decrement, 2006-2009 a page down/up/right/left,
// 2010 activate, 2013 escape, 2021 a custom action by its identifier, 2044 native focus. With
// "custom", the element's custom actions (attribute 2036) are read and the one whose name is
// "custom" is performed by its identifier (2021); "offered" says whether there was one, and
// "custom_actions" lists their names. "accepted" is whether the action's AX error was 0
// ("ax_error"); it is the app's answer to the action, not proof the screen changed.
//
// The screen reader's focus (#673; sim_a11y::screen_reader). `reader_focus` asks each element of
// the last read whether VoiceOver's focus is on it (attribute 2018, UIKit's
// accessibilityElementIsFocused, which AXElement's assistiveTechFocused reads) until one says yes,
// and that one for its accessibility hint (2002). It stops asking after "timeout_ms" ("late"), and
// asks a process nothing more after its first kAXErrorCannotComplete. Per process, "elements" counts
// what the read has of it, "answered" those that gave a value, and "ax_error" is the last error of one
// that didn't. "ax" null is no element having the focus only where every element answered.
//
// sim_core::a11y::ios_ax parses the answer:
//   {"t":"observe","v":1,"ms":..,"enabled_app_accessibility":bool,"automation":bool,
//    "processes":[{"pid","bundle","role":"springboard"|"app","attempts","ms",
//                  "error":string|null,"tree":node|null,
//                  "truncated":["max_depth"|"max_nodes"|"max_remote_reads"], sorted, (left out when no cap was hit)}],
//    "card_hits":[{"cards":[<identifier>],"context":<n>}] (what shows at points of SpringBoard's cards, cardHits)}
//   node: {"ax":"{pid=..} {uid=..}","pid","class","base","label","value","identifier","placeholder",
//          "traits","frame":[x,y,w,h] (points),"type" (XCUIElementType),"interactive","native_focus",
//          "window_context","window_display","vc","vc_title","url","remote":true (not read),
//          "remote_frame":[x,y,w,h] (a read remote element's own frame in its own process's space),
//          "remote_error","children":[node]}
//   "truncated" names the caps a process's read hit: nodes dropped past MAX_NODES or MAX_DEPTH, remote
//   elements left unread past MAX_REMOTE_READS (a remote element met twice isn't a cap).
//   An empty "value" is sent as "" (the other texts are left out when empty).
//   A number that isn't finite (NaN, an infinity: JSON can't carry it) leaves its field out, as a
//   frame that isn't finite does.
#import <Foundation/Foundation.h>
#import <dlfcn.h>
#import <mach/mach_time.h>
#import <objc/message.h>
#import <objc/runtime.h>
#import <fcntl.h>
#import <sys/file.h>
#import <sys/socket.h>
#import <sys/sysctl.h>
#import <pthread.h>
#import <stdatomic.h>
#import <sys/un.h>
#import <unistd.h>

typedef const void *AXUIElementRef;
typedef const void *AXObserverRef;
typedef void (*AXNoteCallback)(AXObserverRef, AXUIElementRef, int, CFTypeRef, void *);

static AXUIElementRef (*CreateAppElement)(pid_t);
static int (*PidOf)(AXUIElementRef, pid_t *);
static int (*ValueGetValue)(CFTypeRef, int, void *);
static Boolean (*AppAxEnabled)(void);
static void (*SetAppAxEnabled)(Boolean);
// Watching's: optional, so a runtime without one still observes (`watch` and `settle` refuse).
static int (*ObserverCreate)(pid_t, AXNoteCallback, AXObserverRef *);
static int (*ObserverAdd)(AXObserverRef, AXUIElementRef, int, void *);
static CFRunLoopSourceRef (*ObserverSource)(AXObserverRef);
static AXUIElementRef (*SystemWide)(void);
static int (*PerformAction)(AXUIElementRef, int);
// Acting's: optional, so a runtime without them still observes (`act` answers unavailable).
static int (*PerformActionWithValue)(AXUIElementRef, int, CFTypeRef);
static int (*CopyAttributeValue)(AXUIElementRef, int, CFTypeRef *);
// Hit testing's (cardHits): optional, so a runtime without them gives no hits.
static int (*CopyParameterized)(AXUIElementRef, int, CFTypeRef, CFTypeRef *);
static CFTypeRef (*ValueCreate)(int, const void *);
// The elements the last observe read, by identity (only `observe` and `act` touch it, under
// gRequestLock).
static NSMutableDictionary<NSString *, id> *gElements;
static Boolean (*AutomationEnabled)(void);
static void (*SetAutomationEnabled)(Boolean);
static Boolean (*VoiceOverEnabled)(void);
// The processes behind a remote element that gave no answer within a whole read's wait (an iPad's
// menu bar service, idle while SpringBoard keeps its view): asked once per read until they answer,
// or every read would take the whole wait. Under the request lock, as gElements.
static NSMutableSet<NSNumber *> *gSilent;
static id gFramework;
static NSDictionary *gOptions;
static const char *gSocketPath;
// Whether AXSpringBoardServer can name the focused apps (iOS only).
static BOOL gFocusedApps;
// Whether this helper turned ApplicationAccessibility on (it turns it off again when it exits).
static volatile BOOL gEnabledByUs;
// Automation mode: whether the helper asserts it, and the switches as the helper found them (read
// once, at the first `automation` request, before an assert changes them).
static volatile BOOL gAssert, gPriorRead;
static BOOL gPriorAutomation, gPriorApp;
// While asserting, something turned automation mode off (a runner's session ended).
static volatile BOOL gTurnedOff;
// The assert's marker, its lock file and token: removed at exit once the restore took, unless the
// host said it stops (it removes the marker itself). Guarded by gRequestLock.
static char *gMarker, *gMarkerLock, *gMarkerToken;

// XCTest's attribute numbers (XCTElementSnapshotRequest's, iOS 26.5 and 27.2).
enum {
    A_LABEL = 2001, A_FRAME = 2003, A_TRAITS = 2004, A_URL = 2020, A_WINDOW_CONTEXT = 2021,
    A_HSIZE = 2086, A_VSIZE = 2087, A_NATIVE_FOCUS = 2094, A_WINDOW_DISPLAY = 2123, A_BANNER = 2129,
    A_VALUE = 2158, A_PARENT = 5002, A_CLASS = 5003, A_BASE = 5004, A_USER_TESTING = 5009,
    A_IDENTIFIER = 5019, A_INTERACTIVE = 5034, A_VC_TITLE = 5041, A_VC = 5042, A_PLACEHOLDER = 5043,
    A_TYPE = 5058, A_AUTOMATION = 5063,
};
// kAXValueTypeCGRect.
static const int AX_VALUE_POINT = 1, AX_VALUE_RECT = 3;
// The most remote subtrees one process's read follows, and the most nodes it keeps.
static NSString *const VISIBILITY = @"com.apple.frontboard.visibility";
static const NSUInteger MAX_REMOTE_READS = 32, MAX_NODES = 50000, MAX_DEPTH = 256;
// How long a remote element is asked before the app it was found in is read again.
static const double REMOTE_WAIT_MS = 300;

static double now_ms(void) {
    static mach_timebase_info_data_t tb;
    if (!tb.denom) mach_timebase_info(&tb);
    return (double)mach_absolute_time() * tb.numer / tb.denom / 1e6;
}

static int unavailable(NSString *what) {
    printf("unavailable: %s\n", what.UTF8String);
    return 69;
}

// Whether RunningBoard's classes can say which apps are on screen (visibleApps).
static BOOL runningBoardAnswers(void) {
    return [NSClassFromString(@"RBSProcessPredicate") respondsToSelector:@selector(predicateMatchingProcessTypeApplication)] &&
           [NSClassFromString(@"RBSProcessStateDescriptor") respondsToSelector:@selector(descriptor)] &&
           [NSClassFromString(@"RBSConnection") respondsToSelector:@selector(sharedInstance)] &&
           [NSClassFromString(@"RBSConnection") instancesRespondToSelector:@selector(statesForPredicate:withDescriptor:error:)];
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
    ObserverCreate = dlsym(RTLD_DEFAULT, "AXObserverCreate");
    ObserverAdd = dlsym(RTLD_DEFAULT, "AXObserverAddNotification");
    ObserverSource = dlsym(RTLD_DEFAULT, "AXObserverGetRunLoopSource");
    SystemWide = dlsym(RTLD_DEFAULT, "AXUIElementCreateSystemWide");
    PerformAction = dlsym(RTLD_DEFAULT, "AXUIElementPerformAction");
    PerformActionWithValue = dlsym(RTLD_DEFAULT, "AXUIElementPerformActionWithValue");
    CopyAttributeValue = dlsym(RTLD_DEFAULT, "AXUIElementCopyAttributeValue");
    CopyParameterized = dlsym(RTLD_DEFAULT, "AXUIElementCopyParameterizedAttributeValue");
    ValueCreate = dlsym(RTLD_DEFAULT, "AXValueCreate");
    AutomationEnabled = dlsym(RTLD_DEFAULT, "_AXSAutomationEnabled");
    SetAutomationEnabled = dlsym(RTLD_DEFAULT, "_AXSSetAutomationEnabled");
    VoiceOverEnabled = dlsym(RTLD_DEFAULT, "_AXSVoiceOverTouchEnabled");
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
    // Only the fallback for a runtime whose RunningBoard can't be asked (visibleApps): tvOS, watchOS
    // and visionOS have no focusedApps, and their RunningBoard answers.
    gFocusedApps = [server respondsToSelector:@selector(server)] && [server instancesRespondToSelector:@selector(focusedApps)];
    if (!gFocusedApps && !runningBoardAnswers()) return @"RBSConnection statesForPredicate: and AXSpringBoardServer focusedApps";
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
// tvOS 26.5's carries only the message ("Error kAXErrorServerNotFound getting snapshot for ..."), so
// the errors a read is retried on are told by name there.
static NSInteger axCode(NSError *e) {
    id ax = e.userInfo[@"accessibility-error"];
    if ([ax respondsToSelector:@selector(integerValue)]) return [ax integerValue];
    NSString *said = e.localizedDescription;
    if ([said containsString:@"kAXErrorServerNotFound"]) return -25215;
    if ([said containsString:@"kAXErrorCannotComplete"]) return -25204;
    return e.code;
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
    // A remote element's process didn't answer yet: the tree is read again from the app (readProcess).
    BOOL unanswered;
    // A cap the walk hit: nodes left out (MAX_NODES, MAX_DEPTH) or remote elements left unread (MAX_REMOTE_READS).
    BOOL hitNodes, hitDepth, hitRemote;
} Walk;

static NSMutableDictionary *convert(NSDictionary *snap, pid_t owner, Walk *w, NSUInteger depth);

// Whether `pid` is one of the daemons whose windows hold only the pointer or a drag's previews. They
// have no accessibility server, so a read that asks them waits for its whole deadline: a helper's
// first read took 8 s on every iPad whose pointer had been used.
static BOOL drawsOnlyThePointer(pid_t pid) {
    int mib[] = {CTL_KERN, KERN_PROC, KERN_PROC_PID, pid};
    struct kinfo_proc info = {0};
    size_t size = sizeof info;
    if (sysctl(mib, 4, &info, &size, NULL, 0) != 0 || size < sizeof info) return NO;
    return !strcmp(info.kp_proc.p_comm, "pointeruid") || !strcmp(info.kp_proc.p_comm, "druid");
}

// The node a remote element is, with the tree its own process answers hung under it.
static void readRemote(NSMutableDictionary *node, AXUIElementRef el, pid_t pid, Walk *w, NSUInteger depth) {
    NSString *key = identity(el);
    if ([w->seen containsObject:key]) {
        node[@"remote"] = @YES;
        return;
    }
    if (drawsOnlyThePointer(pid)) {
        node[@"remote"] = @YES;
        return;
    }
    if (w->remoteReads >= MAX_REMOTE_READS) {
        w->hitRemote = YES;
        node[@"remote"] = @YES;
        return;
    }
    [w->seen addObject:key];
    w->remoteReads++;
    NSError *error = nil;
    id sub = snapshotOf(el, &error);
    if (!gSilent) gSilent = [NSMutableSet set];
    BOOL silent = [gSilent containsObject:@(pid)];
    // An element taken before its process loaded its accessibility server never answers, however long
    // it is asked, while one from a fresh read of the app does at once (Safari's page after a launch,
    // #4903): so it is asked briefly, then the app is read again.
    double until = MIN(now_ms() + REMOTE_WAIT_MS, w->deadline);
    while (!sub && !silent && retryable(error) && now_ms() < until) {
        usleep(100 * 1000);
        error = nil;
        sub = snapshotOf(el, &error);
    }
    if (sub) [gSilent removeObject:@(pid)];
    else if (retryable(error) && !silent) {
        if (now_ms() < w->deadline) w->unanswered = YES;
        else [gSilent addObject:@(pid)];
    }
    if (![sub isKindOfClass:NSDictionary.class]) {
        node[@"remote"] = @YES;
        node[@"remote_error"] = describe(error);
        return;
    }
    // The remote root is the element itself, seen from its own process: its children hang here.
    // Its frame there is in that process's space (a share sheet's view service has its own origin,
    // #2838): the host maps the subtree by where the element is here (sim_core's ios_ax).
    id subAttrs = sub[@"UIAccessibilitySnapshotKeyAttributes"];
    NSArray *own = [subAttrs isKindOfClass:NSDictionary.class] ? frame(attr(subAttrs, A_FRAME)) : nil;
    if (own) node[@"remote_frame"] = own;
    NSMutableArray *kids = node[@"children"];
    id children = sub[@"UIAccessibilitySnapshotKeyChildren"];
    if ([children isKindOfClass:NSArray.class])
        for (id c in children) {
            NSMutableDictionary *k = convert(c, pid, w, depth + 1);
            if (k) [kids addObject:k];
        }
}

static NSMutableDictionary *convert(NSDictionary *snap, pid_t owner, Walk *w, NSUInteger depth) {
    if (![snap isKindOfClass:NSDictionary.class]) return nil;
    if (w->nodes >= MAX_NODES || depth > MAX_DEPTH) {
        // A child the walk reached and dropped: the tree is cut here, and the host says so.
        if (w->nodes >= MAX_NODES) w->hitNodes = YES;
        else w->hitDepth = YES;
        return nil;
    }
    w->nodes++;
    NSMutableDictionary *node = [NSMutableDictionary dictionary];
    AXUIElementRef el = (__bridge AXUIElementRef)snap[@"UIAccessibilitySnapshotKeyElement"];
    pid_t pid = 0;
    if (el) {
        PidOf(el, &pid);
        NSString *ax = identity(el);
        node[@"ax"] = ax;
        if (gElements && !gElements[ax]) gElements[ax] = (__bridge id)el;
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
        id v = attr(attrs, texts[i].n);
        NSString *s = text(v);
        if (s) node[@(texts[i].name)] = s;
        // An empty value is kept as "": a text field's empty value is how the host tells empty from unreadable.
        else if (texts[i].n == A_VALUE && ([v isKindOfClass:NSString.class] || [v isKindOfClass:NSAttributedString.class])) node[@"value"] = @"";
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
    Walk w;
    NSMutableDictionary *tree = nil;
    do {
        for (;;) {
            attempts++;
            error = nil;
            snap = snapshotOf(el, &error);
            if (snap || !retryable(error) || now_ms() >= deadline) break;
            usleep(200 * 1000);
        }
        w = (Walk){[NSMutableSet set], 0, 0, deadline, NO, NO, NO, NO};
        NSMutableDictionary *read = [snap isKindOfClass:NSDictionary.class] ? convert(snap, pid, &w, 0) : nil;
        // A read again that fails keeps the tree before it, which lacks only the remote part.
        if (read || !tree) tree = read;
    } while (w.unanswered && now_ms() < deadline);
    CFRelease(el);
    out[@"attempts"] = @(attempts);
    if (tree) out[@"tree"] = tree;
    else out[@"error"] = describe(error);
    // The caps this read hit, named as AutoMobile's truncation reasons (`max_depth`) and sorted as it sends them.
    NSMutableArray *cut = [NSMutableArray array];
    if (w.hitDepth) [cut addObject:@"max_depth"];
    if (w.hitNodes) [cut addObject:@"max_nodes"];
    if (w.hitRemote) [cut addObject:@"max_remote_reads"];
    if (cut.count) out[@"truncated"] = cut;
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
    if (runningBoardAnswers()) {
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
    if (!gFocusedApps) return out;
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

// Whether apps were running when this helper turned ApplicationAccessibility on, and none was read since.
static BOOL gLabelsLoading;

// Turns ApplicationAccessibility on when it is off; whether it did.
static BOOL ensureEnabled(void) {
    if (AppAxEnabled()) return NO;
    gLabelsLoading = YES;
    // Marked first, so a stop that lands between the two still turns it back off.
    gEnabledByUs = YES;
    SetAppAxEnabled(1);
    return YES;
}

static void reassert(void);
static BOOL automationOn(void);

// How long after ApplicationAccessibility goes on a running app outside iOS may still answer its tree with
// no labels: its accessibility bundle loads after its server answers (HeadBoard on tvOS 26.5 named
// its cells 0.3 to 0.5 s later, three runs of three; iOS's apps don't answer until then, and are retried).
static const useconds_t LABELS_LOAD_US = 700 * 1000;

// How many times one observe lists the apps on screen: each time but the first only after a read.
static const int MAX_LISTS = 4;

// XCTest's kAXXCParameterizedAttributeContextIdForPoint: the window context drawn at a screen point.
static const int CONTEXT_AT_POINT = 91506;
// The points tried across and down each card, and the most asked about for one card.
enum { CARD_GRID = 5, CARD_ALONE = 4, CARD_SHARED = 2 };

// The cards of SpringBoard's switcher under `node` (sim_a11y's ios_windows): the app windows on an iPad.
static void collectCards(NSDictionary *node, NSMutableArray<NSDictionary *> *out) {
    NSString *name = text(node[@"identifier"]);
    if ([name hasPrefix:@"card:"] && [node[@"frame"] count] == 4) [out addObject:node];
    for (NSDictionary *child in node[@"children"]) collectCards(child, out);
}

static CGRect cardBox(NSDictionary *card) {
    NSArray<NSNumber *> *f = card[@"frame"];
    return (CGRect){{f[0].doubleValue, f[1].doubleValue}, {f[2].doubleValue, f[3].doubleValue}};
}

static BOOL inside(CGRect r, CGPoint p) {
    return p.x >= r.origin.x && p.x < r.origin.x + r.size.width && p.y >= r.origin.y && p.y < r.origin.y + r.size.height;
}

// Which window shows at points of the cards of an app with several (#4745): each hit names the
// cards the point is in and the context drawn there. Two windows of one size can't be told apart
// otherwise: an app gives each from (0, 0) and says nothing of its scene.
static NSArray<NSDictionary *> *cardHits(NSDictionary *home) {
    NSMutableArray<NSDictionary *> *cards = [NSMutableArray array], *hits = [NSMutableArray array];
    if (!CopyParameterized || !ValueCreate || !SystemWide || ![home[@"tree"] isKindOfClass:NSDictionary.class]) return hits;
    collectCards(home[@"tree"], cards);
    NSCountedSet<NSString *> *apps = [NSCountedSet set];
    NSString *(^app)(NSDictionary *) = ^(NSDictionary *card) { return [card[@"identifier"] componentsSeparatedByString:@":sceneID:"][0]; };
    for (NSDictionary *card in cards) [apps addObject:app(card)];
    AXUIElementRef screen = NULL;
    for (NSDictionary *card in cards) {
        if ([apps countForObject:app(card)] < 2) continue;
        if (!screen && !(screen = SystemWide())) break;
        CGRect box = cardBox(card);
        int alone = 0, shared = 0;
        for (int i = 0; i < CARD_GRID * CARD_GRID; i++) {
            CGPoint p = {box.origin.x + box.size.width * (i % CARD_GRID + 0.5) / CARD_GRID,
                         box.origin.y + box.size.height * (i / CARD_GRID + 0.5) / CARD_GRID};
            NSMutableArray<NSString *> *in = [NSMutableArray array];
            for (NSDictionary *other in cards)
                if (inside(cardBox(other), p)) [in addObject:other[@"identifier"]];
            int *tried = in.count == 1 ? &alone : &shared;
            if (*tried >= (in.count == 1 ? CARD_ALONE : CARD_SHARED)) continue;
            ++*tried;
            CFTypeRef at = ValueCreate(AX_VALUE_POINT, &p), found = NULL;
            if (!at) continue;
            if (CopyParameterized(screen, CONTEXT_AT_POINT, at, &found) == 0 && found) {
                NSNumber *context = number((__bridge id)found);
                if (context.unsignedIntValue) [hits addObject:@{@"cards": in, @"context": context}];
            }
            if (found) CFRelease(found);
            CFRelease(at);
        }
    }
    if (screen) CFRelease(screen);
    return hits;
}

// The main display as it is now, {"px":[w,h],"pt":[w,h],"scale":s}, or nil where FrontBoardServices
// doesn't say. Under Display Zoom the device type's scale is wrong: a zoomed iPhone 17 is 320x693
// points at 3x, drawn over 1206x2622 pixels, 3.77 pixels per point (iOS 27.2). Asked at each read:
// a zoom restarts SpringBoard, not this helper.
static NSDictionary *mainScreen(void) {
    static dispatch_once_t once;
    dispatch_once(&once, ^{ dlopen("/System/Library/PrivateFrameworks/FrontBoardServices.framework/FrontBoardServices", RTLD_NOW); });
    Class cls = NSClassFromString(@"FBSDisplayMonitor");
    if (![cls instancesRespondToSelector:@selector(mainConfiguration)]) return nil;
    id monitor = [cls new];
    NSDictionary *out = nil;
    @try {
        id c = [monitor valueForKey:@"mainConfiguration"];
        CGSize px;
        CGRect pt;
        NSValue *size = [c valueForKey:@"pixelSize"], *bounds = [c valueForKey:@"bounds"];
        NSNumber *scale = number([c valueForKey:@"scale"]);
        if (scale && strcmp(size.objCType ?: "", @encode(CGSize)) == 0 && strcmp(bounds.objCType ?: "", @encode(CGRect)) == 0) {
            [size getValue:&px size:sizeof px];
            [bounds getValue:&pt size:sizeof pt];
            out = @{@"px": @[@(px.width), @(px.height)], @"pt": @[@(pt.size.width), @(pt.size.height)], @"scale": scale};
        }
    } @catch (NSException *e) {
        out = nil;
    }
    if ([monitor respondsToSelector:@selector(invalidate)]) ((void (*)(id, SEL))objc_msgSend)(monitor, @selector(invalidate));
    return out;
}

static NSDictionary *observe(NSDictionary *req) {
    double t0 = now_ms();
    NSNumber *wait = number(req[@"wait_ms"]);
    double deadline = t0 + (wait ? wait.doubleValue : 8000);
    reassert();
    BOOL enabledNow = ensureEnabled();
#if !TARGET_OS_IOS
    if (gLabelsLoading) {
        gLabelsLoading = NO;
        // The first read starts the bundles loading; what it says is thrown away.
        for (NSDictionary *app in visibleApps()) readProcess([app[@"pid"] intValue], app[@"bundle"], @"app", deadline);
        usleep(LABELS_LOAD_US);
    }
#endif
    gElements = [NSMutableDictionary dictionary];
    NSNumber *sb = number(req[@"springboard"]);
    NSString *shell = text(req[@"springboard_bundle"]);
    if (!shell) shell = @"com.apple.springboard";
    NSDictionary *home = sb.intValue > 0 ? readProcess(sb.intValue, shell, @"springboard", deadline) : nil;
    // The apps are listed again once they are read (#4849): a new app's accessibility server loads
    // for about 4 s, and by then the app it replaced has left the screen. Its tree is dropped, an app
    // that came since is read, and SpringBoard, read before all that, is read again.
    NSMutableDictionary<NSNumber *, NSDictionary *> *read = [NSMutableDictionary dictionary];
    NSMutableArray *apps = nil;
    BOOL again = NO;
    for (int pass = 0; pass < MAX_LISTS; pass++) {
        apps = [NSMutableArray array];
        NSMutableSet *listed = [NSMutableSet set];
        BOOL fresh = NO;
        for (NSDictionary *app in visibleApps()) {
            NSNumber *pid = app[@"pid"];
            if (pid.intValue <= 0 || [pid isEqual:sb] || [listed containsObject:pid]) continue;
            [listed addObject:pid];
            NSDictionary *tree = read[pid];
            if (!tree) {
                fresh = YES;
                tree = read[pid] = readProcess(pid.intValue, app[@"bundle"], @"app", deadline);
                again = again || [number(tree[@"attempts"]) intValue] > 1;
            }
            [apps addObject:tree];
        }
        again = again || listed.count != read.count || (pass > 0 && fresh);
        if (!fresh) break;
    }
    if (home && again) home = readProcess(sb.intValue, shell, @"springboard", deadline);
    NSMutableArray *processes = [NSMutableArray array];
    if (home) [processes addObject:home];
    [processes addObjectsFromArray:apps];
    return @{@"t": @"observe", @"v": @1, @"screen": mainScreen() ?: NSNull.null, @"processes": processes, @"card_hits": cardHits(home), @"enabled_app_accessibility": @(enabledNow),
             @"automation": @(automationOn()), @"voiceover": VoiceOverEnabled ? @((BOOL)VoiceOverEnabled()) : (id)NSNull.null, @"ms": @(now_ms() - t0)};
}

// ---- Acting --------------------------------------------------------------------------------

static const int ACTION_CUSTOM = 2021, ATTRIBUTE_CUSTOM_ACTIONS = 2036;

// The action numbers this helper performs (sim_a11y::ios_act::ax, checked on iOS 26.5 and 27.2):
// scroll to visible through page left (2003-2010), escape (2013) and native focus (2044); custom
// actions go by name through 2021. Any other number is refused for every client: some abort the
// app that receives them (2014, scroll to a point, aborts SpringBoard without a point).
static BOOL allowedAction(int n) {
    return (n >= 2003 && n <= 2010) || n == 2013 || n == 2044;
}

static NSDictionary *act(NSDictionary *req) {
    if (!PerformAction || !PerformActionWithValue || !CopyAttributeValue)
        return @{@"t": @"error", @"code": @"unavailable", @"message": @"AXUIElementPerformActionWithValue"};
    NSString *ax = [req[@"ax"] isKindOfClass:NSString.class] ? req[@"ax"] : nil;
    NSNumber *action = number(req[@"action"]);
    NSString *custom = [req[@"custom"] isKindOfClass:NSString.class] ? req[@"custom"] : nil;
    if (!ax || (!action && !custom)) return @{@"t": @"error", @"code": @"bad_request", @"message": @"act needs ax and action or custom"};
    if (!custom && !allowedAction(action.intValue))
        return @{@"t": @"error", @"code": @"bad_request", @"message": [NSString stringWithFormat:@"action %d isn't one this helper performs", action.intValue]};
    id el = gElements[ax];
    if (!el) return @{@"t": @"error", @"code": @"stale", @"message": @"the last read holds no such element: observe again"};
    AXUIElementRef ref = (__bridge AXUIElementRef)el;
    if (custom) {
        CFTypeRef v = NULL;
        NSMutableArray *names = [NSMutableArray array];
        id identifier = nil;
        if (CopyAttributeValue(ref, ATTRIBUTE_CUSTOM_ACTIONS, &v) == 0 && v) {
            id list = CFBridgingRelease(v);
            for (id a in [list isKindOfClass:NSArray.class] ? list : @[]) {
                if (![a isKindOfClass:NSDictionary.class]) continue;
                NSString *name = text(a[@"CustomActionName"]);
                if (!name) continue;
                [names addObject:name];
                if (!identifier && [name isEqualToString:custom]) identifier = a[@"CustomActionIdentifier"];
            }
        }
        if (!identifier)
            return @{@"t": @"acted", @"accepted": @NO, @"ax_error": @0, @"offered": @NO, @"custom_actions": names};
        int rc = PerformActionWithValue(ref, ACTION_CUSTOM, (__bridge CFTypeRef)identifier);
        return @{@"t": @"acted", @"accepted": rc == 0 ? @YES : @NO, @"ax_error": @(rc), @"offered": @YES, @"custom_actions": names};
    }
    id value = req[@"value"];
    int rc = value && value != NSNull.null ? PerformActionWithValue(ref, action.intValue, (__bridge CFTypeRef)value)
                                           : PerformAction(ref, action.intValue);
    return @{@"t": @"acted", @"accepted": rc == 0 ? @YES : @NO, @"ax_error": @(rc)};
}

static const int ATTRIBUTE_FRAME = 2003, ATTRIBUTE_ACTIVATION_POINT = 2007;

// Where an app wants the element of the last read pressed (its accessibilityActivationPoint, its
// box's center unless it says otherwise), as parts of its box from its top left, so the host places
// it in the box as it reads it. Null when there is none inside the box.
static NSDictionary *point(NSDictionary *req) {
    NSString *ax = [req[@"ax"] isKindOfClass:NSString.class] ? req[@"ax"] : nil;
    id el = ax ? gElements[ax] : nil;
    if (!el) return @{@"t": @"error", @"code": @"stale", @"message": @"the last read holds no such element: observe again"};
    id at = NSNull.null;
    CFTypeRef f = NULL, p = NULL;
    CGRect r;
    CGPoint q;
    if (CopyAttributeValue && ValueGetValue && CopyAttributeValue((__bridge AXUIElementRef)el, ATTRIBUTE_FRAME, &f) == 0 && f &&
        CopyAttributeValue((__bridge AXUIElementRef)el, ATTRIBUTE_ACTIVATION_POINT, &p) == 0 && p &&
        ValueGetValue(f, AX_VALUE_RECT, &r) && ValueGetValue(p, AX_VALUE_POINT, &q) && r.size.width > 0 &&
        r.size.height > 0 && isfinite(r.size.width) && isfinite(r.size.height) && q.x >= r.origin.x && q.y >= r.origin.y &&
        q.x <= r.origin.x + r.size.width && q.y <= r.origin.y + r.size.height)
        at = @[@((q.x - r.origin.x) / r.size.width), @((q.y - r.origin.y) / r.size.height)];
    if (f) CFRelease(f);
    if (p) CFRelease(p);
    return @{@"t": @"point", @"at": at};
}

static const int ATTRIBUTE_HINT = 2002, ATTRIBUTE_READER_FOCUSED = 2018, AX_CANNOT_COMPLETE = -25204;

// Which element of the last read has VoiceOver's focus, within `timeout_ms`. A process that is busy
// (kAXErrorCannotComplete) is asked once: each further element of it would wait as long again.
static NSDictionary *readerFocus(NSDictionary *req) {
    if (!CopyAttributeValue)
        return @{@"t": @"error", @"code": @"unavailable", @"message": @"AXUIElementCopyAttributeValue is missing"};
    id timeout = req[@"timeout_ms"];
    if (![timeout isKindOfClass:NSNumber.class])
        return @{@"t": @"error", @"code": @"bad_request", @"message": @"reader_focus takes timeout_ms, a number"};
    double end = now_ms() + [timeout doubleValue];
    NSString *found = nil;
    BOOL late = NO;
    NSMutableDictionary<NSNumber *, NSMutableDictionary *> *processes = [NSMutableDictionary dictionary];
    NSMutableSet<NSNumber *> *busy = [NSMutableSet set];
    for (NSString *ax in gElements) {
        AXUIElementRef el = (__bridge AXUIElementRef)gElements[ax];
        pid_t pid = 0;
        PidOf(el, &pid);
        NSMutableDictionary *p = processes[@(pid)];
        if (!p) {
            p = [@{@"pid": @(pid), @"elements": @0, @"answered": @0, @"ax_error": @0} mutableCopy];
            processes[@(pid)] = p;
        }
        p[@"elements"] = @([p[@"elements"] integerValue] + 1);
        late = late || now_ms() >= end;
        // Still counted, so the answer says how many weren't asked.
        if (late || [busy containsObject:@(pid)]) continue;
        CFTypeRef v = NULL;
        int rc = CopyAttributeValue(el, ATTRIBUTE_READER_FOCUSED, &v);
        if (rc != 0) p[@"ax_error"] = @(rc);
        if (rc == AX_CANNOT_COMPLETE) [busy addObject:@(pid)];
        if (rc == 0 && v && [(__bridge id)v isKindOfClass:NSNumber.class]) {
            p[@"answered"] = @([p[@"answered"] integerValue] + 1);
            if ([(__bridge NSNumber *)v boolValue]) found = ax;
        }
        if (v) CFRelease(v);
        if (found) break;
    }
    id hint = NSNull.null;
    CFTypeRef h = NULL;
    if (found && CopyAttributeValue((__bridge AXUIElementRef)gElements[found], ATTRIBUTE_HINT, &h) == 0 && h) {
        id value = (__bridge id)h;
        // An attributed string where the app set one.
        if ([value isKindOfClass:NSAttributedString.class]) value = [value string];
        if ([value isKindOfClass:NSString.class]) hint = [value copy];
    }
    if (h) CFRelease(h);
    return @{@"t": @"reader_focus", @"ax": found ?: (id)NSNull.null, @"hint": hint, @"processes": processes.allValues, @"late": @(late)};
}

// ---- Watching ------------------------------------------------------------------------------

// The notifications that lead to a read (spike S2): screen changed, layout changed, value changed,
// focus moved, an app resumed or suspended, web load progress, input done or a view (dis)appeared,
// an app launched. 1025 fires 100+ times in 6 s on an idle screen and is left out.
static const int NOTES[] = {1000, 1001, 1005, 1017, 1021, 1072, 4002, 5000};
static const int NOTE_APP_SWITCH = 1021, NOTE_EVENT = 4002;
// UIAccessibility's announcement (#3048): an event with its text, not a trigger.
static const int NOTE_ANNOUNCEMENT = 1008;
// The settle actions: an app answers each with a 4002 once its run loop is idle and once its
// animations are done, in automation mode only.
static const int ACTION_RUN_LOOP_IDLE = 0x7fa, ACTION_ANIMATIONS_DONE = 0x7fb;
static NSString *const EVENT_IDLE = @"RunLoopIsIdle", *const EVENT_ANIMATIONS_DONE = @"AnimationsNonActive";

static BOOL answer(int fd, NSDictionary *msg);

// The watching connections' fds; held while a trigger is written, so none closes under a write.
static pthread_mutex_t gWatchersLock = PTHREAD_MUTEX_INITIALIZER;
static NSMutableArray<NSNumber *> *gWatchers;
// The settle answers seen from the app `settle` is waiting on (gSettlePid), counted on the
// observer's thread. Another app's answer, or one that comes after its settle gave up, isn't
// counted: it would satisfy the wait for the next app.
static pthread_mutex_t gSettleLock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t gSettleCond = PTHREAD_COND_INITIALIZER;
static pid_t gSettlePid;
static unsigned long gIdleAnswers, gAnimationAnswers;
// The apps on screen at the last 1021 (the observer's thread only).
static NSSet<NSNumber *> *gLastVisible;
static NSString *gObserverError;

static NSSet<NSNumber *> *visiblePids(void) {
    NSMutableSet *out = [NSMutableSet set];
    for (NSDictionary *app in visibleApps()) [out addObject:app[@"pid"]];
    return out;
}

static BOOL automationOn(void) {
    return AutomationEnabled && AutomationEnabled();
}

// ---- Automation mode -----------------------------------------------------------------------

static void recordTurnedOff(void);

// While asserting, turns automation mode back on when something turned it off, and records that in
// the marker (the host's stop, or a later start's recovery, then restores both off even when this
// helper's answer is lost).
static void reassert(void) {
    if (gAssert && SetAutomationEnabled && !automationOn()) {
        if (!gTurnedOff) {
            gTurnedOff = YES;
            recordTurnedOff();
        }
        // Automation mode turns ApplicationAccessibility on with it.
        if (!AppAxEnabled()) gLabelsLoading = YES;
        SetAutomationEnabled(1);
    }
}

static char *copyString(id v) {
    return [v isKindOfClass:[NSString class]] ? strdup([(NSString *)v UTF8String]) : NULL;
}

static void forgetMarker(void) {
    free(gMarker);
    free(gMarkerLock);
    free(gMarkerToken);
    gMarker = gMarkerLock = gMarkerToken = NULL;
}

static NSDictionary *automation(NSDictionary *req) {
    if (!AutomationEnabled) return @{@"t": @"error", @"code": @"unavailable", @"message": @"_AXSAutomationEnabled"};
    if (!gPriorRead) {
        gPriorAutomation = automationOn();
        gPriorApp = AppAxEnabled();
        gPriorRead = YES;
    }
    if ([req[@"stop"] isEqual:@YES]) {
        // The host restores and removes the marker after this helper exits.
        if (gAssert && !automationOn()) gTurnedOff = YES;
        forgetMarker();
    } else if ([req[@"assert"] isEqual:@YES]) {
        if (!SetAutomationEnabled) return @{@"t": @"error", @"code": @"unavailable", @"message": @"_AXSSetAutomationEnabled"};
        forgetMarker();
        // Off here is the prior, not something turning it off under the assert (and there is no
        // marker yet to record it in).
        BOOL wasAsserting = gAssert;
        gAssert = YES;
        if (!wasAsserting) {
            reassert();
            gTurnedOff = NO;
        }
        gMarker = copyString(req[@"marker"]);
        gMarkerLock = copyString(req[@"lock"]);
        gMarkerToken = copyString(req[@"token"]);
        if (gTurnedOff) recordTurnedOff();
    }
    return @{@"t": @"automation", @"automation": @(automationOn()), @"app_accessibility": @((BOOL)AppAxEnabled()),
             @"prior_automation": @(gPriorAutomation), @"prior_app_accessibility": @(gPriorApp),
             @"turned_off": @((BOOL)gTurnedOff)};
}

// Runs `f` on the assert's marker (parsed), under its lock file, if it still holds this assert's
// token.
static void withMarker(void (^f)(NSDictionary *m)) {
    if (!gMarker || !gMarkerLock || !gMarkerToken) return;
    int fd = open(gMarkerLock, O_RDWR | O_CREAT | O_CLOEXEC, 0600);
    if (fd < 0) return;
    if (flock(fd, LOCK_EX) == 0) {
        NSData *data = [NSData dataWithContentsOfFile:@(gMarker)];
        id m = data ? [NSJSONSerialization JSONObjectWithData:data options:0 error:nil] : nil;
        if ([m isKindOfClass:[NSDictionary class]] && [m[@"token"] isEqual:@(gMarkerToken)]) f(m);
    }
    close(fd);
}

// Removes the assert's marker.
static void removeMarker(void) {
    withMarker(^(NSDictionary *m) {
        (void)m;
        unlink(gMarker);
    });
}

// Records in the assert's marker that something turned automation mode off ("turned_off"), written
// whole (a temporary file renamed into place).
static void recordTurnedOff(void) {
    withMarker(^(NSDictionary *m) {
        if ([m[@"turned_off"] isEqual:@YES]) return;
        NSMutableDictionary *updated = [m mutableCopy];
        updated[@"turned_off"] = @YES;
        NSData *out = [NSJSONSerialization dataWithJSONObject:updated options:0 error:nil];
        [out writeToFile:@(gMarker) atomically:YES];
    });
}

// How long the one-shot setter holds the switches: an observer's exit resets them a moment after
// the process is gone, which may land after the setter's first write.
static const double SET_HOLD_MS = 300;

// `axserver --switches <automation> <app accessibility>`: sets both (automation first: turning it
// off turns ApplicationAccessibility off too), holds them, prints what it left, exits. With no
// values (a and b NULL) it only prints them.
static int setSwitches(const char *a, const char *b) {
    dlopen("/usr/lib/libAccessibility.dylib", RTLD_NOW);
    AutomationEnabled = dlsym(RTLD_DEFAULT, "_AXSAutomationEnabled");
    SetAutomationEnabled = dlsym(RTLD_DEFAULT, "_AXSSetAutomationEnabled");
    AppAxEnabled = dlsym(RTLD_DEFAULT, "_AXSApplicationAccessibilityEnabled");
    SetAppAxEnabled = dlsym(RTLD_DEFAULT, "_AXSApplicationAccessibilitySetEnabled");
    if (!AutomationEnabled || !SetAutomationEnabled) return unavailable(@"_AXSSetAutomationEnabled");
    if (!AppAxEnabled || !SetAppAxEnabled) return unavailable(@"_AXSApplicationAccessibilitySetEnabled");
    if (!a || !b) {
        printf("{\"automation\":%s,\"app_accessibility\":%s}\n", AutomationEnabled() ? "true" : "false",
               AppAxEnabled() ? "true" : "false");
        return 0;
    }
    BOOL wantAutomation = strcmp(a, "0") != 0, wantApp = strcmp(b, "0") != 0 || wantAutomation;
    double until = now_ms() + SET_HOLD_MS;
    for (;;) {
        if ((BOOL)AutomationEnabled() != wantAutomation) SetAutomationEnabled(wantAutomation);
        if ((BOOL)AppAxEnabled() != wantApp) SetAppAxEnabled(wantApp);
        if (now_ms() >= until) break;
        usleep(25000);
    }
    printf("{\"automation\":%s,\"app_accessibility\":%s}\n", AutomationEnabled() ? "true" : "false",
           AppAxEnabled() ? "true" : "false");
    return 0;
}

// The bundle of the app on screen with this pid, or nil. An announcement's answer is kept for a second:
// an app that announces in a burst (a timer, a list being read out) asks RunningBoard once, not once
// each. Only the observer's thread calls it.
static NSString *announcerBundle(pid_t pid) {
    static pid_t askedPid;
    static double askedAt;
    static NSString *found;
    if (pid == askedPid && now_ms() - askedAt < 1000) return found;
    found = nil;
    for (NSDictionary *app in visibleApps())
        if ([app[@"pid"] isEqual:@(pid)]) found = app[@"bundle"];
    askedPid = pid;
    askedAt = now_ms();
    return found;
}

// One notification, on the observer's thread.
static void onNote(AXObserverRef observer, AXUIElementRef el, int n, CFTypeRef info, void *context) {
    @autoreleasepool {
        pid_t pid = 0;
        if (el) PidOf(el, &pid);
        id payload = (__bridge id)info;
        NSDictionary *d = [payload isKindOfClass:NSDictionary.class] ? payload : nil;
        NSNumber *p = number(d[@"pid"]);
        if (p.intValue > 0) pid = p.intValue;
        NSString *event = text(d[@"event"]);
        if (n == NOTE_EVENT && ([event isEqual:EVENT_IDLE] || [event isEqual:EVENT_ANIMATIONS_DONE])) {
            pthread_mutex_lock(&gSettleLock);
            if (pid > 0 && pid == gSettlePid) {
                if ([event isEqual:EVENT_IDLE]) gIdleAnswers++;
                else gAnimationAnswers++;
                pthread_cond_broadcast(&gSettleCond);
            }
            pthread_mutex_unlock(&gSettleLock);
            return;
        }
        if (n == NOTE_APP_SWITCH) {
            // Only an app on screen, or one that was: background processes send several a second
            // for about a minute after boot.
            NSSet *now = visiblePids();
            BOOL onScreen = [now containsObject:@(pid)] || [gLastVisible containsObject:@(pid)] || ![now isEqual:gLastVisible];
            gLastVisible = now;
            if (!onScreen) return;
        }
        NSMutableDictionary *msg;
        if (n == NOTE_ANNOUNCEMENT) {
            msg = [@{@"t": @"event", @"type": @"announcement", @"ms": @(now_ms())} mutableCopy];
            NSString *said = text(d ? d[@"data"] : payload);
            if (said) msg[@"text"] = said;
            if (pid > 0) {
                msg[@"pid"] = @(pid);
                NSString *bundle = announcerBundle(pid);
                if (bundle) msg[@"bundle"] = bundle;
            }
        } else {
            msg = [@{@"t": @"trigger", @"n": @(n), @"ms": @(now_ms())} mutableCopy];
            if (pid > 0) msg[@"pid"] = @(pid);
            if (event) msg[@"event"] = event;
        }
        pthread_mutex_lock(&gWatchersLock);
        for (NSNumber *fd in gWatchers)
            // A client that stopped reading (its send timeout passed) is hung up on: its thread
            // sees the end and leaves.
            if (!answer(fd.intValue, msg)) shutdown(fd.intValue, SHUT_RDWR);
        pthread_mutex_unlock(&gWatchersLock);
    }
}

// Creates the pid-0 observer on its own thread's run loop, once; nil, or why it couldn't.
static NSString *startObserving(void) {
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        if (!ObserverCreate || !ObserverAdd || !ObserverSource || !SystemWide) {
            gObserverError = @"AXObserverCreate";
            return;
        }
        gWatchers = [NSMutableArray array];
        dispatch_semaphore_t ready = dispatch_semaphore_create(0);
        __block NSString *error = nil;
        NSThread *thread = [[NSThread alloc] initWithBlock:^{
            AXObserverRef observer = NULL;
            int rc = ObserverCreate(0, onNote, &observer);
            if (rc || !observer) {
                error = [NSString stringWithFormat:@"AXObserverCreate %d", rc];
                dispatch_semaphore_signal(ready);
                return;
            }
            AXUIElementRef systemWide = SystemWide();
            for (unsigned i = 0; i < sizeof NOTES / sizeof *NOTES; i++) ObserverAdd(observer, systemWide, NOTES[i], NULL);
            ObserverAdd(observer, systemWide, NOTE_ANNOUNCEMENT, NULL);
            CFRunLoopAddSource(CFRunLoopGetCurrent(), ObserverSource(observer), kCFRunLoopDefaultMode);
            gLastVisible = visiblePids();
            dispatch_semaphore_signal(ready);
            for (;;) CFRunLoopRunInMode(kCFRunLoopDefaultMode, 1e9, false);
        }];
        thread.qualityOfService = NSQualityOfServiceUserInitiated;
        [thread start];
        dispatch_semaphore_wait(ready, DISPATCH_TIME_FOREVER);
        gObserverError = error;
    });
    return gObserverError;
}

// A connection that asked to watch: the handshake, then triggers (written by the observer's
// thread) until the client hangs up.
static void watchOn(int fd) {
    BOOL enabledNow = ensureEnabled();
    NSString *missing = startObserving();
    if (missing) {
        answer(fd, @{@"t": @"error", @"code": @"unavailable", @"message": missing});
        return;
    }
    struct timeval within = {.tv_sec = 1};
    setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &within, sizeof within);
    pthread_mutex_lock(&gWatchersLock);
    BOOL ok = answer(fd, @{@"t": @"watching", @"automation": @(automationOn()), @"enabled_app_accessibility": @(enabledNow)});
    if (ok) [gWatchers addObject:@(fd)];
    pthread_mutex_unlock(&gWatchersLock);
    if (!ok) return;
    char buf[256];
    while (read(fd, buf, sizeof buf) > 0) {}
    pthread_mutex_lock(&gWatchersLock);
    [gWatchers removeObject:@(fd)];
    pthread_mutex_unlock(&gWatchersLock);
}

static NSDictionary *settle(NSDictionary *req) {
    double t0 = now_ms();
    reassert();
    if (!automationOn())
        return @{@"t": @"settle", @"automation": @NO, @"apps": @0, @"idle": @0, @"animations_done": @0, @"ms": @(now_ms() - t0)};
    if (!PerformAction) return @{@"t": @"error", @"code": @"unavailable", @"message": @"AXUIElementPerformAction"};
    ensureEnabled();
    NSString *missing = startObserving();
    if (missing) return @{@"t": @"error", @"code": @"unavailable", @"message": missing};
    NSNumber *wait = number(req[@"wait_ms"]);
    unsigned idle = 0, done = 0;
    // One settle at a time: gSettlePid names the app whose answers count.
    static pthread_mutex_t settling = PTHREAD_MUTEX_INITIALIZER;
    pthread_mutex_lock(&settling);
    // The deadline and the apps on screen start once this settle has the lock (#2180): one that
    // waited out another's wait would otherwise find its own deadline passed and wait for nothing.
    double deadline = now_ms() + (wait ? wait.doubleValue : 1000);
    NSMutableArray<NSNumber *> *pids = [NSMutableArray array];
    for (NSDictionary *app in visibleApps()) [pids addObject:app[@"pid"]];
    NSNumber *sb = number(req[@"springboard"]);
    if (!pids.count && sb.intValue > 0) [pids addObject:sb];
    for (NSNumber *pid in pids) {
        AXUIElementRef el = CreateAppElement(pid.intValue);
        if (!el) continue;
        pthread_mutex_lock(&gSettleLock);
        gSettlePid = pid.intValue;
        unsigned long idle0 = gIdleAnswers, done0 = gAnimationAnswers;
        pthread_mutex_unlock(&gSettleLock);
        // Waited for only the actions the app accepted: one it refused never answers.
        BOOL idleRan = PerformAction(el, ACTION_RUN_LOOP_IDLE) == 0;
        BOOL doneRan = PerformAction(el, ACTION_ANIMATIONS_DONE) == 0;
        CFRelease(el);
        pthread_mutex_lock(&gSettleLock);
        while ((idleRan && gIdleAnswers == idle0) || (doneRan && gAnimationAnswers == done0)) {
            double left = deadline - now_ms();
            if (left <= 0) break;
            struct timespec ts = {.tv_sec = (time_t)(left / 1000), .tv_nsec = (long)(fmod(left, 1000) * 1e6)};
            pthread_cond_timedwait_relative_np(&gSettleCond, &gSettleLock, &ts);
        }
        if (gIdleAnswers != idle0) idle++;
        if (gAnimationAnswers != done0) done++;
        gSettlePid = 0;
        pthread_mutex_unlock(&gSettleLock);
    }
    pthread_mutex_unlock(&settling);
    return @{@"t": @"settle", @"automation": @YES, @"apps": @(pids.count), @"idle": @(idle), @"animations_done": @(done),
             @"ms": @(now_ms() - t0)};
}

// ---- Preferences ----------------------------------------------------------------------------

static NSDictionary *stock(NSString *why) {
    return @{@"t": @"defaults", @"stock": @YES, @"why": why};
}

static NSDictionary *printedAs(NSString *out, NSString *err) {
    return @{@"t": @"defaults", @"out": out, @"err": err};
}

// The CFPreferences application id `defaults` means by `d`; nil for a form left to it (a path, a
// flag such as -currentHost).
static NSString *prefsDomain(NSString *d) {
    if ([d isEqual:@"-g"] || [d isEqual:@"-globalDomain"] || [d isEqual:@"NSGlobalDomain"]) {
        return (__bridge NSString *)kCFPreferencesAnyApplication;
    }
    if (!d.length || [d hasPrefix:@"-"] || [d hasPrefix:@"/"] || [d hasPrefix:@"~"]) return nil;
    return d;
}

static NSString *printed(id v) {
    return [v isKindOfClass:NSString.class] ? v : [v description];
}

// A whole-string number, or nil.
static NSNumber *parsedNumber(NSString *s, BOOL real) {
    NSScanner *scan = [NSScanner scannerWithString:s];
    scan.charactersToBeSkipped = nil;
    if (real) {
        double d;
        return [scan scanDouble:&d] && scan.isAtEnd && isfinite(d) ? @((float)d) : nil;
    }
    long long n;
    return [scan scanLongLong:&n] && scan.isAtEnd ? @(n) : nil;
}

// Whether stock `defaults write -array` stores `e` as the string it is. Stock parses each element
// as a plist value (`(a)` an array, `{x=1;}` a dictionary, `<integer>1</integer>` a number, `"en"`
// the string en, leading whitespace skipped) and keeps the text only when that fails: an element
// that opens like a plist or whose parse isn't itself is left to stock, and one starting with `-`
// reads as a flag. The host checks the opening characters too (`ios_ax::plain_array_element`).
static BOOL plainElement(NSString *e) {
    if (!e.length) return YES;
    unichar c = [e characterAtIndex:0];
    if (c == '-' || c == '(' || c == '{' || c == '<' || c == '"' ||
        [NSCharacterSet.whitespaceAndNewlineCharacterSet characterIsMember:c]) {
        return NO;
    }
    NSData *data = [e dataUsingEncoding:NSUTF8StringEncoding];
    id parsed = data ? [NSPropertyListSerialization propertyListWithData:data options:NSPropertyListImmutable
                                                                  format:NULL error:NULL] : nil;
    return !parsed || [parsed isEqual:e];
}

// The value `defaults write` stores for `type` and `values`; nil for one left to it.
static id typedValue(NSString *type, NSArray<NSString *> *values) {
    if ([type isEqual:@"-array"]) {
        for (NSString *v in values) {
            if (!plainElement(v)) return nil;
        }
        return values;
    }
    if (values.count != 1) return nil;
    NSString *v = values[0];
    if ([type isEqual:@"-string"]) return v;
    if ([type isEqual:@"-int"] || [type isEqual:@"-integer"]) return parsedNumber(v, NO);
    if ([type isEqual:@"-float"]) return parsedNumber(v, YES);
    if ([type isEqual:@"-bool"] || [type isEqual:@"-boolean"]) {
        // Stock takes these four in any case and refuses the rest (1 and 0 too) with its usage.
        NSString *l = v.lowercaseString;
        if ([l isEqual:@"yes"] || [l isEqual:@"true"]) return @YES;
        if ([l isEqual:@"no"] || [l isEqual:@"false"]) return @NO;
    }
    return nil;
}

// A missing key's stderr, in macOS's and iOS 26's words with the domain as given. iOS 27's stock
// says "Could not find key 'k' in domain 'd'" and macOS names kCFPreferencesAnyApplication for the
// global domain: this text is internal, read only by the host's `locale::key_absent` (which knows
// every runtime's words) and as "not 1" by accessibility. A caller that shows `defaults`' stderr to
// a user must run the stock tool instead.
static NSString *noKey(NSString *domain, NSString *key) {
    return [NSString stringWithFormat:@"\nThe domain/default pair of (%@, %@) does not exist\n", domain, key];
}

// Sets `key` to `value` (NULL deletes it) and synchronizes. When cfprefsd doesn't take it, `prior`
// goes back and the answer is an error, never "stock": the change could still be pending in this
// process's cache, and a later synchronize (the next read here) would push it over what the stock
// tool wrote.
static NSDictionary *changed(CFStringRef key, CFPropertyListRef value, id prior, CFStringRef d, NSString *given) {
    CFStringRef user = kCFPreferencesCurrentUser, host = kCFPreferencesAnyHost;
    CFPreferencesSetValue(key, value, d, user, host);
    if (CFPreferencesSynchronize(d, user, host)) return printedAs(@"", @"");
    CFPreferencesSetValue(key, (__bridge CFPropertyListRef)prior, d, user, host);
    CFPreferencesSynchronize(d, user, host);
    return printedAs(@"", [NSString stringWithFormat:@"Error: cfprefsd didn't take the change to (%@, %@); its prior value "
                                                      @"is back\n", given, (__bridge NSString *)key]);
}

static NSDictionary *preferences(NSDictionary *req) {
    NSArray *argv = req[@"argv"];
    if (![argv isKindOfClass:NSArray.class] || argv.count < 2) return stock(@"not a form the helper answers");
    for (id a in argv) {
        if (![a isKindOfClass:NSString.class]) return stock(@"an argument isn't a string");
    }
    NSString *verb = argv[0], *given = argv[1];
    NSString *domain = prefsDomain(given);
    if (!domain) return stock(@"a domain the helper doesn't name");
    CFStringRef d = (__bridge CFStringRef)domain, user = kCFPreferencesCurrentUser, host = kCFPreferencesAnyHost;
    if ([verb isEqual:@"read"] && argv.count <= 3) {
        CFPreferencesSynchronize(d, user, host);
        if (argv.count == 2) {
            NSDictionary *all = CFBridgingRelease(CFPreferencesCopyMultiple(NULL, d, user, host));
            if (!all.count) return stock(@"an empty domain");
            return printedAs([printed(all) stringByAppendingString:@"\n"], @"");
        }
        id v = CFBridgingRelease(CFPreferencesCopyValue((__bridge CFStringRef)argv[2], d, user, host));
        return v ? printedAs([printed(v) stringByAppendingString:@"\n"], @"") : printedAs(@"", noKey(given, argv[2]));
    }
    if ([verb isEqual:@"delete"] && argv.count == 3) {
        CFStringRef key = (__bridge CFStringRef)argv[2];
        CFPreferencesSynchronize(d, user, host);
        id v = CFBridgingRelease(CFPreferencesCopyValue(key, d, user, host));
        if (!v) return printedAs(@"", noKey(given, argv[2]));
        return changed(key, NULL, v, d, given);
    }
    if ([verb isEqual:@"write"] && argv.count >= 5) {
        id value = typedValue(argv[3], [argv subarrayWithRange:NSMakeRange(4, argv.count - 4)]);
        if (!value) return stock(@"a type or value the helper leaves to defaults");
        CFStringRef key = (__bridge CFStringRef)argv[2];
        CFPreferencesSynchronize(d, user, host);
        id prior = CFBridgingRelease(CFPreferencesCopyValue(key, d, user, host));
        return changed(key, (__bridge CFPropertyListRef)value, prior, d, given);
    }
    return stock(@"not a form the helper answers");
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

// Requests run one at a time, whichever connection they come on.
static pthread_mutex_t gRequestLock = PTHREAD_MUTEX_INITIALIZER;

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
            if ([op isEqual:@"watch"]) {
                watchOn(fd);
                return;
            }
            // Nor does the screen's size: the pointer is waiting for it.
            if ([op isEqual:@"screen"]) {
                if (!answer(fd, @{@"t": @"screen", @"screen": mainScreen() ?: NSNull.null})) return;
                continue;
            }
            // CFPreferences is thread safe: a preference doesn't wait behind an observation.
            if ([op isEqual:@"defaults"]) {
                if (!answer(fd, preferences(req))) return;
                continue;
            }
            NSDictionary *msg;
            pthread_mutex_lock(&gRequestLock);
            if ([op isEqual:@"ping"]) msg = @{@"t": @"pong"};
            else if ([op isEqual:@"observe"]) msg = observe(req);
            else if ([op isEqual:@"settle"]) msg = settle(req);
            else if ([op isEqual:@"automation"]) msg = automation(req);
            else if ([op isEqual:@"act"]) msg = act(req);
            else if ([op isEqual:@"point"]) msg = point(req);
            else if ([op isEqual:@"reader_focus"]) msg = readerFocus(req);
            else msg = @{@"t": @"error", @"code": @"bad_request", @"message": @"unknown op"};
            pthread_mutex_unlock(&gRequestLock);
            if (!answer(fd, msg)) return;
        }
    }
}

// Leaves the device as the helper found it: ApplicationAccessibility goes back off if it turned it
// on, and an assert's switches go back to what they were, or both off once something turned
// automation mode off during the assert (sim_core::a11y::ios_automation::restore_target). A
// restore that didn't take keeps the marker, with what it saw recorded.
// Only stopAndExit calls it, once.
static void restore(void) {
    if (gAssert) {
        gAssert = NO;
        if (!automationOn()) gTurnedOff = YES;
        BOOL a = gPriorAutomation && !gTurnedOff, app = !gTurnedOff && (gPriorApp || gPriorAutomation);
        SetAutomationEnabled(a);
        SetAppAxEnabled(app);
        gEnabledByUs = NO;
        pthread_mutex_lock(&gRequestLock);
        if (automationOn() == a && (BOOL)AppAxEnabled() == app) removeMarker();
        else if (gTurnedOff) recordTurnedOff();
        pthread_mutex_unlock(&gRequestLock);
    }
    if (gEnabledByUs) {
        gEnabledByUs = NO;
        SetAppAxEnabled(0);
    }
}

// Whether a stop has begun: the first of stdin's EOF, a stop signal and the accept loop's end to
// get here restores and exits; any later one waits for that exit, so it neither restores again
// (over the first's) nor exits before the restore is done. A test-and-set, no lock.
static atomic_flag gStopping = ATOMIC_FLAG_INIT;

static void stopAndExit(void) {
    if (atomic_flag_test_and_set(&gStopping)) {
        for (;;) pause();
    }
    restore();
    unlink(gSocketPath);
    _exit(0);
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    signal(SIGPIPE, SIG_IGN);
    @autoreleasepool {
        if (argc == 4 && !strcmp(argv[1], "--switches")) return setSwitches(argv[2], argv[3]);
        if (argc == 2 && !strcmp(argv[1], "--switches")) return setSwitches(NULL, NULL);
        if (argc != 2) return unavailable(@"usage: axserver <socket path> | --switches [<0|1> <0|1>]");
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
            stopAndExit();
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
                stopAndExit();
            });
            dispatch_resume(stops[i]);
        }
        printf("ready\n");
        // Accepting on its own thread: the main thread runs its run loop, where libAccessibility
        // hears that another process changed the switches (without it, _AXSAutomationEnabled
        // keeps answering the value this process last saw).
        dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
            for (;;) {
                int c = accept(s, NULL, NULL);
                if (c < 0) {
                    if (errno == EINTR) continue;
                    break;
                }
                // Each connection on its own thread: a watching one blocks until its client hangs up.
                dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
                    serve(c);
                    close(c);
                });
            }
            stopAndExit();
        });
        CFRunLoopRun();
    }
    return 0;
}
