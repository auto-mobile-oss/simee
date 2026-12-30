// simee's in-device Apple Pencil (#4124): a stylus with pressure, tilt and hover on an iPad simulator.
//
// The simulator's own input channel (Indigo) makes finger events only: a touch it marks as a stylus
// reaches apps as a pencil with no force, tilt or hover. backboardd, though, takes any HID service
// with the digitizer page's stylus usage (0x0d/0x20) as the pencil's digitizer, as it does the real
// one, and gives its events' pressure, altitude, azimuth and height to apps
// (docs/research/ipad-pencil.md). This program is that service: it creates a virtual one and, for
// each line on stdin (sim_core::pencil writes them), dispatches one digitizer event.
//
// A line is "<mask> <range> <touch> <x> <y> <z> <pressure> <tilt> <azimuth>": the event mask
// (1 range, 2 touch, 4 position), whether the tip is in range and touching, its place and height
// (0 to 1), grams of force, and radians from upright and around.
//
// Prints "ready" once the service exists, "unavailable: <what>" when a symbol is missing (each is
// looked up with dlsym first) or the service can't be made, then one answer per line: "ok" once its
// event is dispatched, or "error: <why>". Exits at EOF; backboardd then cancels a touch still down.
//
// The simulator reads a program's entitlements from __TEXT,__entitlements: simee links
// pencil.entitlements there (an admin HID client that may create a virtual service).
#import <Foundation/Foundation.h>
#import <dlfcn.h>
#import <mach/mach_time.h>

typedef void *Ref;
// IOHIDVirtualServiceClientCallbacks as IOKit reads them (iOS 27.2): no version field.
typedef struct {
    void *notify, *setProperty, *copyProperty, *copyEvent, *setOutputEvent;
} Callbacks;

static Ref (*ClientCreateWithType)(CFAllocatorRef, uint32_t, CFDictionaryRef);
static void (*ClientSetDispatchQueue)(Ref, dispatch_queue_t);
static void (*ClientActivate)(Ref);
static CFArrayRef (*ClientCopyServices)(Ref);
static CFTypeRef (*ServiceCopyProperty)(const void *, CFStringRef);
static Ref (*VirtualCreate)(Ref, CFDictionaryRef, Callbacks *, void *, void *);
static boolean_t (*VirtualDispatch)(Ref, Ref);
// allocator, time, transducer, index, identity, event mask, button mask, x, y, z, tip pressure, barrel pressure, range, touch, options
static Ref (*CreateDigitizer)(CFAllocatorRef, uint64_t, uint32_t, uint32_t, uint32_t, uint32_t, uint32_t, double, double, double,
                              double, double, boolean_t, boolean_t, uint32_t);
// allocator, time, index, identity, event mask, button mask, x, y, z, tip pressure, barrel pressure, twist, altitude, azimuth, range, touch, options.
// iOS 27.2's leaves the touch flag 0 whatever it is given, so it is set on the event.
static Ref (*CreateStylus)(CFAllocatorRef, uint64_t, uint32_t, uint32_t, uint32_t, uint32_t, double, double, double, double, double,
                           double, double, double, boolean_t, boolean_t, uint32_t);
static void (*AppendEvent)(Ref, Ref, uint32_t);
static void (*SetIntegerValue)(Ref, uint32_t, CFIndex);

// sim_core::pencil's constants (a test keeps them equal).
enum : uint32_t { USAGE_PAGE = 0x0d, USAGE = 0x20 };
// kIOHIDDigitizerTransducerTypeHand, the event that carries each transducer's, and
// kIOHIDEventFieldDigitizerTouch and ...IsDisplayIntegrated.
enum : uint32_t { TRANSDUCER_HAND = 3, TOUCH = 0xb0009, IS_DISPLAY_INTEGRATED = 0xb0019 };
// An event dispatched before the event system has opened the new service is dropped, as
// hingerelay.m's are; the settle is a margin.
static const int64_t OPEN_WITHIN_MS = 2000, MATCH_SETTLE_MS = 30;
static NSDictionary *gProperties;

static int unavailable(const char *what) {
    printf("unavailable: %s\n", what);
    return 69;
}

static CFTypeRef copyProperty(void *target, void *refcon, Ref service, CFStringRef key) {
    id value = gProperties[(__bridge NSString *)key];
    return value ? CFBridgingRetain(value) : NULL;
}
static void notify(void *target, void *refcon, Ref service, uint32_t type, CFDictionaryRef property) {}
static dispatch_semaphore_t gOpened;
static boolean_t setProperty(void *target, void *refcon, Ref service, CFStringRef key, CFTypeRef value) {
    if ([(__bridge NSString *)key isEqualToString:@"DeviceOpenedByEventSystem"]) dispatch_semaphore_signal(gOpened);
    return 0;
}

// The display the touch screen (0x0d/0x04) is on, by its service's displayUUID.
static NSString *touchScreenDisplay(void) {
    Ref monitor = ClientCreateWithType(kCFAllocatorDefault, 0, NULL);
    if (!monitor) return nil;
    NSArray *services = CFBridgingRelease(ClientCopyServices(monitor));
    NSString *found = nil;
    for (id service in services) {
        const void *s = (__bridge const void *)service;
        NSNumber *page = CFBridgingRelease(ServiceCopyProperty(s, CFSTR("PrimaryUsagePage")));
        NSNumber *usage = CFBridgingRelease(ServiceCopyProperty(s, CFSTR("PrimaryUsage")));
        NSNumber *builtIn = CFBridgingRelease(ServiceCopyProperty(s, CFSTR("Built-In")));
        if (page.intValue == USAGE_PAGE && usage.intValue == 0x04 && builtIn.boolValue)
            found = CFBridgingRelease(ServiceCopyProperty(s, CFSTR("displayUUID")));
    }
    CFRelease(monitor);
    return found;
}

int main(void) {
    @autoreleasepool {
        setvbuf(stdout, NULL, _IOLBF, 0);
        if (!dlopen("/System/Library/Frameworks/IOKit.framework/IOKit", RTLD_NOW)) return unavailable("IOKit");
#define LOOKUP(var, name) \
    if (!(*(void **)&var = dlsym(RTLD_DEFAULT, name))) return unavailable(name)
        LOOKUP(ClientCreateWithType, "IOHIDEventSystemClientCreateWithType");
        LOOKUP(ClientSetDispatchQueue, "IOHIDEventSystemClientSetDispatchQueue");
        LOOKUP(ClientActivate, "IOHIDEventSystemClientActivate");
        LOOKUP(ClientCopyServices, "IOHIDEventSystemClientCopyServices");
        LOOKUP(ServiceCopyProperty, "IOHIDServiceClientCopyProperty");
        LOOKUP(VirtualCreate, "IOHIDVirtualServiceClientCreateWithCallbacks");
        LOOKUP(VirtualDispatch, "IOHIDVirtualServiceClientDispatchEvent");
        LOOKUP(CreateDigitizer, "IOHIDEventCreateDigitizerEvent");
        LOOKUP(CreateStylus, "IOHIDEventCreateDigitizerStylusEventWithPolarOrientation");
        LOOKUP(AppendEvent, "IOHIDEventAppendEvent");
        LOOKUP(SetIntegerValue, "IOHIDEventSetIntegerValue");

        NSString *display = touchScreenDisplay();
        if (!display) return unavailable("the touch screen's HID service");
        gProperties = @{
            @"PrimaryUsagePage" : @(USAGE_PAGE),
            @"PrimaryUsage" : @(USAGE),
            @"DeviceUsagePairs" : @[ @{@"DeviceUsagePage" : @(USAGE_PAGE), @"DeviceUsage" : @(USAGE)} ],
            @"Built-In" : @YES,
            @"DisplayIntegrated" : @YES,
            @"displayUUID" : display,
            // What a height of 1 is; without it apps see no hover.
            @"MaxHoverHeight" : @1.0,
            @"Transport" : @"Virtual",
            @"Product" : @"simee pencil",
        };
        // A simple client, as locationd's own virtual services use; it must be scheduled first.
        Ref client = ClientCreateWithType(kCFAllocatorDefault, 4, NULL);
        if (!client) return unavailable("an event system client (is the HID entitlement linked?)");
        ClientSetDispatchQueue(client, dispatch_queue_create("simee.pencil", DISPATCH_QUEUE_SERIAL));
        ClientActivate(client);
        static Callbacks callbacks = {(void *)notify, (void *)setProperty, (void *)copyProperty, NULL, NULL};
        gOpened = dispatch_semaphore_create(0);
        Ref service = VirtualCreate(client, (__bridge CFDictionaryRef)gProperties, &callbacks, NULL, NULL);
        if (!service) return unavailable("a virtual HID service");
        if (dispatch_semaphore_wait(gOpened, dispatch_time(DISPATCH_TIME_NOW, OPEN_WITHIN_MS * NSEC_PER_MSEC)))
            return unavailable("the event system didn't open the virtual HID service");
        usleep((useconds_t)(MATCH_SETTLE_MS * 1000));
        printf("ready\n");

        char *line = NULL;
        size_t cap = 0;
        while (getline(&line, &cap, stdin) > 0) {
            unsigned mask, range, touch;
            double x, y, z, pressure, tilt, azimuth;
            if (sscanf(line, "%u %u %u %lf %lf %lf %lf %lf %lf", &mask, &range, &touch, &x, &y, &z, &pressure, &tilt, &azimuth) != 9) {
                printf("error: a line is mask, range, touch, x, y, z, pressure, tilt and azimuth\n");
                continue;
            }
            uint64_t now = mach_absolute_time();
            Ref hand = CreateDigitizer(kCFAllocatorDefault, now, TRANSDUCER_HAND, 0, 1, mask, 0, x, y, z, 0, 0, range, touch, 0);
            Ref pen = CreateStylus(kCFAllocatorDefault, now, 1, 2, mask, 0, x, y, z, pressure, 0, 0, tilt, azimuth, range, touch, 0);
            if (hand && pen) {
                SetIntegerValue(hand, IS_DISPLAY_INTEGRATED, 1);
                SetIntegerValue(pen, IS_DISPLAY_INTEGRATED, 1);
                SetIntegerValue(pen, TOUCH, touch);
                AppendEvent(hand, pen, 0);
                printf(VirtualDispatch(service, hand) ? "ok\n" : "error: not dispatched\n");
            } else {
                printf("error: no event\n");
            }
            if (pen) CFRelease(pen);
            if (hand) CFRelease(hand);
        }
        free(line);
    }
    return 0;
}
