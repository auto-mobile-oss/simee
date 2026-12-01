// simee's in-device hinge relay (#887): moves an iPhone Duo's hinge to any angle, continuously.
//
// The Duo runtime's locationd runs a device-state relay (CMDeviceStateRelayManager, the one Xcode
// 27.2's hinge slider feeds). It watches for vendor-defined HID events on usage page 0xff61, usage
// 0x5b, whose data is an IOCFSerialize'd {source: hinge-slider-control, type: range, value:
// <degrees>}, and moves its own virtual hinge there over 0.3 s, posting hinge-angle events that
// CoreMotion and SpringBoard's device pose follow. This program is that event's source: it creates
// a virtual HID service with that usage and, for each line of hex on stdin (a payload that
// sim_core::hinge_relay wrote), dispatches one vendor-defined event carrying it.
//
// Prints "ready" once the service exists, "unavailable: <what>" when a symbol is missing (each is
// looked up with dlsym first) or the service can't be made, and exits at EOF.
//
// The simulator reads a program's entitlements from __TEXT,__entitlements: simee links
// hingerelay.entitlements there (an admin HID client that may create a virtual service).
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
static Ref (*VirtualCreate)(Ref, CFDictionaryRef, Callbacks *, void *, void *);
static boolean_t (*VirtualDispatch)(Ref, Ref);
static Ref (*CreateVendor)(CFAllocatorRef, uint64_t, uint32_t, uint32_t, uint32_t, const uint8_t *, CFIndex, uint32_t);

// sim_core::hinge_relay's constants (a test keeps them equal).
enum : uint32_t { USAGE_PAGE = 0xff61, USAGE = 0x5b, MAX_PAYLOAD = 256 };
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
static boolean_t setProperty(void *target, void *refcon, Ref service, CFStringRef key, CFTypeRef value) { return 0; }

static int hexValue(int c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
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
        LOOKUP(VirtualCreate, "IOHIDVirtualServiceClientCreateWithCallbacks");
        LOOKUP(VirtualDispatch, "IOHIDVirtualServiceClientDispatchEvent");
        LOOKUP(CreateVendor, "IOHIDEventCreateVendorDefinedEvent");

        gProperties = @{
            @"PrimaryUsagePage" : @(USAGE_PAGE),
            @"PrimaryUsage" : @(USAGE),
            @"DeviceUsagePairs" : @[ @{@"DeviceUsagePage" : @(USAGE_PAGE), @"DeviceUsage" : @(USAGE)} ],
            @"Transport" : @"Virtual",
            @"Product" : @"simee hinge relay",
        };
        // A simple client, as locationd's own virtual services use; it must be scheduled first.
        Ref client = ClientCreateWithType(kCFAllocatorDefault, 4, NULL);
        if (!client) return unavailable("an event system client (is the HID entitlement linked?)");
        ClientSetDispatchQueue(client, dispatch_queue_create("simee.hingerelay", DISPATCH_QUEUE_SERIAL));
        ClientActivate(client);
        static Callbacks callbacks = {(void *)notify, (void *)setProperty, (void *)copyProperty, NULL, NULL};
        Ref service = VirtualCreate(client, (__bridge CFDictionaryRef)gProperties, &callbacks, NULL, NULL);
        if (!service) return unavailable("a virtual HID service");
        printf("ready\n");

        char *line = NULL;
        size_t cap = 0;
        ssize_t n;
        uint8_t payload[MAX_PAYLOAD];
        while ((n = getline(&line, &cap, stdin)) > 0) {
            while (n > 0 && (line[n - 1] == '\n' || line[n - 1] == '\r')) n--;
            if (n == 0 || n % 2 || n / 2 > MAX_PAYLOAD) {
                printf("error: a line is a payload of 1 to %u bytes in hex\n", MAX_PAYLOAD);
                continue;
            }
            CFIndex len = n / 2;
            BOOL ok = YES;
            for (CFIndex i = 0; i < len; i++) {
                int hi = hexValue(line[2 * i]), lo = hexValue(line[2 * i + 1]);
                if (hi < 0 || lo < 0) { ok = NO; break; }
                payload[i] = (uint8_t)(hi << 4 | lo);
            }
            if (!ok) {
                printf("error: not hex\n");
                continue;
            }
            Ref event = CreateVendor(kCFAllocatorDefault, mach_absolute_time(), USAGE_PAGE, USAGE, 0, payload, len, 0);
            if (!event) {
                printf("error: no event\n");
                continue;
            }
            if (!VirtualDispatch(service, event)) printf("error: not dispatched\n");
            CFRelease(event);
        }
        free(line);
    }
    return 0;
}
