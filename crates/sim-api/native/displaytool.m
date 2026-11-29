// simee's in-device display tool: asks SpringBoard's display tool service (SBSDisplayToolService,
// what the internal `suiatool display swap` and `suiatool hinge replay` drive) to move the iPhone
// Duo's synthetic hinge. SpringBoard moves the content to the other screen when the hinge crosses
// its swap boundary. The simulator has no hinge sensor, so this is how the device folds and unfolds.
//
// Usage: displaytool parse swap <suiatool display swap flags>    e.g. -position=0.5556 -continuous -wait
//        displaytool parse replay <suiatool hinge replay flags>  e.g. -mode=swap -direction=open -count=1
//        displaytool swap <settings hex>
//        displaytool replay <settings hex>
// `parse` runs SpringBoard's own parsers (SBFDisplayToolSwapSettingsFromArguments,
// SBFHingeReplaySettingsFromArguments), so the settings are exactly what suiatool would send: a
// swap with no -duration takes SpringBoard's per-direction median hand fold, and a replay plays a
// sweep of SpringBoard's hand recording (hinge-samples.csv) of the real device. It prints
// "settings <hex>". Loading
// SpringBoardFoundation for its parsers takes about 4 s (iOS 27.2), so simee keeps what `parse`
// printed and `swap`/`replay` send it with SpringBoardServices alone (0.3 s).
//
// `swap` and `replay` print "swap ok" or "replay ok" once SpringBoard has finished. Every command
// prints "unavailable: ..." when this runtime has no such service, parser or method (each is
// looked up and checked first), or what SpringBoard or its parser refused. SpringBoard serves only
// clients with the com.apple.springboard.sbdisplay.service entitlement; simee links it into
// __TEXT,__entitlements, where the simulator reads a program's entitlements.
#import <Foundation/Foundation.h>
#import <dlfcn.h>
#import <objc/message.h>
#import <objc/runtime.h>

// The settings structs' sizes, as the methods' type encodings give them on iOS 27.1 and 27.2:
// swap {?=qdqqBqdd}, replay {?=qddqqQqddqqdBdff}. Only SpringBoard's parsers fill them; simee
// checks the size (in `parse` before the parser runs, and again before sending) so a changed
// layout is "unavailable", not a crash.
#define SWAP_SETTINGS_SIZE 64
#define REPLAY_SETTINGS_SIZE 120

typedef struct { unsigned char bytes[SWAP_SETTINGS_SIZE]; } SwapSettings;
typedef struct { unsigned char bytes[REPLAY_SETTINGS_SIZE]; } ReplaySettings;

// The parsers fill a buffer far larger than either struct: `parse` checks the size the service's
// methods take first, and this room is only against a parser that writes more than they take.
#define PARSE_ROOM 4096

typedef BOOL (*SwapParser)(NSArray<NSString *> *, void *, NSError **);
typedef BOOL (*ReplayParser)(NSArray<NSString *> *, void *, NSString **, NSError **);

static const char *SWAP = "swapDisplayWithSettings:completionHandler:";
static const char *SWAP_OLDER = "swapDisplayWithSettings:completion:";
static const char *REPLAY = "replayHingeSamplesWithSettings:samplesPath:completionHandler:";

static int unavailable(NSString *what) {
    printf("unavailable: %s\n", what.UTF8String);
    return 69;
}

// The size of `method`'s first argument (after self and _cmd), 0 when unknown.
static NSUInteger firstArgumentSize(Method method) {
    char *type = method_copyArgumentType(method, 2);
    if (!type) return 0;
    NSUInteger size = 0;
    @try {
        NSGetSizeAndAlignment(type, &size, NULL);
    } @catch (NSException *e) {
        size = 0;
    }
    free(type);
    return size;
}

// The instance method `name` of `cls` whose first argument is `size` bytes, or NULL (and why).
static Method checkedMethod(Class cls, const char *name, NSUInteger size, NSString **why) {
    Method method = class_getInstanceMethod(cls, sel_registerName(name));
    if (!method) {
        *why = [NSString stringWithFormat:@"this runtime has no -[SBSDisplayToolService %s]", name];
        return NULL;
    }
    NSUInteger got = firstArgumentSize(method);
    if (got != size) {
        const char *types = method_getTypeEncoding(method);
        *why = [NSString stringWithFormat:@"SBSDisplayToolService's %s takes %s (%lu-byte settings; simee knows %lu)", name,
                                          types ? types : "?", (unsigned long)got, (unsigned long)size];
        return NULL;
    }
    return method;
}

// Waits for SpringBoard's reply and prints the outcome.
static int finish(id service, const char *verb, dispatch_semaphore_t done, NSError *__strong *error) {
    long timedOut = dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 30 * NSEC_PER_SEC));
    SEL invalidate = sel_registerName("invalidate");
    if ([service respondsToSelector:invalidate]) {
        ((void (*)(id, SEL))objc_msgSend)(service, invalidate);
    }
    if (timedOut) {
        printf("timeout: SpringBoard didn't answer within 30 s\n");
        return 75;
    }
    if (*error) {
        const char *said = (*error).localizedDescription.UTF8String;
        printf("refused: %s\n", said ? said : "SpringBoard refused");
        return 70;
    }
    printf("%s ok\n", verb);
    return 0;
}

static int parseFailed(NSError *error) {
    const char *said = error.localizedDescription.UTF8String;
    printf("invalid: %s\n", said ? said : "SpringBoard's parser refused the flags");
    return 64;
}

static void printHex(const unsigned char *bytes, size_t n) {
    for (size_t i = 0; i < n; i++) printf("%02x", bytes[i]);
}

// Reads `n` bytes of hex; NO unless `hex` is exactly that.
static BOOL readHex(const char *hex, unsigned char *bytes, size_t n) {
    if (strlen(hex) != n * 2) return NO;
    for (size_t i = 0; i < n; i++) {
        unsigned int byte;
        if (sscanf(hex + i * 2, "%2x", &byte) != 1) return NO;
        bytes[i] = (unsigned char)byte;
    }
    return YES;
}

// SpringBoardServices' display tool service class, or nil.
static Class serviceClass(void) {
    dlopen("/System/Library/PrivateFrameworks/SpringBoardServices.framework/SpringBoardServices", RTLD_NOW);
    return objc_getClass("SBSDisplayToolService");
}

// Whether the service's swap takes the settings struct simee knows (either variant), else why not.
static BOOL swapTakesKnownSize(Class cls, NSString **why) {
    NSString *older = nil;
    return checkedMethod(cls, SWAP, SWAP_SETTINGS_SIZE, why) || checkedMethod(cls, SWAP_OLDER, SWAP_SETTINGS_SIZE, &older);
}

static int parse(BOOL isSwap, NSArray<NSString *> *flags) {
    // The struct's size first: a runtime whose methods take another is "unavailable" before its
    // parser writes anything.
    Class cls = serviceClass();
    if (!cls) return unavailable(@"this runtime has no SBSDisplayToolService");
    NSString *why = nil;
    if (isSwap ? !swapTakesKnownSize(cls, &why) : !checkedMethod(cls, REPLAY, REPLAY_SETTINGS_SIZE, &why)) return unavailable(why);
    dlopen("/System/Library/PrivateFrameworks/SpringBoardFoundation.framework/SpringBoardFoundation", RTLD_NOW);
    NSError *error = nil;
    static unsigned char room[PARSE_ROOM];
    memset(room, 0, sizeof room);
    if (isSwap) {
        SwapParser parser = (SwapParser)dlsym(RTLD_DEFAULT, "SBFDisplayToolSwapSettingsFromArguments");
        if (!parser) return unavailable(@"this runtime has no SBFDisplayToolSwapSettingsFromArguments");
        if (!parser(flags, room, &error)) return parseFailed(error);
        printf("settings ");
        printHex(room, SWAP_SETTINGS_SIZE);
        printf("\n");
        return 0;
    }
    ReplayParser parser = (ReplayParser)dlsym(RTLD_DEFAULT, "SBFHingeReplaySettingsFromArguments");
    if (!parser) return unavailable(@"this runtime has no SBFHingeReplaySettingsFromArguments");
    NSString *file = nil;
    if (!parser(flags, room, &file, &error)) return parseFailed(error);
    // SpringBoard refuses a caller's recording outside internal builds, so simee names none: the
    // replay plays the one SpringBoard ships.
    if (file.length) {
        printf("invalid: SpringBoard plays its own recording; simee passes no -file\n");
        return 64;
    }
    printf("settings ");
    printHex(room, REPLAY_SETTINGS_SIZE);
    printf("\n");
    return 0;
}

static int swap(Class cls, const char *hex) {
    // The variant with a completion handler hears SpringBoard's error; the older one's block takes
    // no argument, so it gets a block of its own.
    NSString *why = nil, *older = nil;
    BOOL withError = checkedMethod(cls, SWAP, SWAP_SETTINGS_SIZE, &why) != NULL;
    if (!withError && !checkedMethod(cls, SWAP_OLDER, SWAP_SETTINGS_SIZE, &older)) return unavailable(why);
    SwapSettings settings;
    if (!readHex(hex, settings.bytes, sizeof settings.bytes)) {
        printf("invalid: swap settings are %d bytes of hex\n", SWAP_SETTINGS_SIZE);
        return 64;
    }
    id service = [[cls alloc] init];
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    __block NSError *error = nil;
    if (withError) {
        ((void (*)(id, SEL, SwapSettings, void (^)(NSError *)))objc_msgSend)(service, sel_registerName(SWAP), settings, ^(NSError *e) {
            error = e;
            dispatch_semaphore_signal(done);
        });
    } else {
        ((void (*)(id, SEL, SwapSettings, void (^)(void)))objc_msgSend)(service, sel_registerName(SWAP_OLDER), settings, ^{
            dispatch_semaphore_signal(done);
        });
    }
    return finish(service, "swap", done, &error);
}

static int replay(Class cls, const char *hex) {
    NSString *why = nil;
    if (!checkedMethod(cls, REPLAY, REPLAY_SETTINGS_SIZE, &why)) return unavailable(why);
    ReplaySettings settings;
    if (!readHex(hex, settings.bytes, sizeof settings.bytes)) {
        printf("invalid: replay settings are %d bytes of hex\n", REPLAY_SETTINGS_SIZE);
        return 64;
    }
    id service = [[cls alloc] init];
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    __block NSError *error = nil;
    ((void (*)(id, SEL, ReplaySettings, NSString *, void (^)(NSError *)))objc_msgSend)(service, sel_registerName(REPLAY), settings, nil, ^(NSError *e) {
        error = e;
        dispatch_semaphore_signal(done);
    });
    return finish(service, "replay", done, &error);
}

static int usage(void) {
    fprintf(stderr, "usage: displaytool parse swap|replay <suiatool flags> | swap|replay <hex>\n");
    return 64;
}

int main(int argc, char **argv) {
    @autoreleasepool {
        if (argc < 3) return usage();
        const char *verb = argv[1];
        if (strcmp(verb, "parse") == 0) {
            BOOL isSwap = strcmp(argv[2], "swap") == 0;
            if (!isSwap && strcmp(argv[2], "replay") != 0) return usage();
            NSMutableArray<NSString *> *flags = [NSMutableArray array];
            for (int i = 3; i < argc; i++) [flags addObject:@(argv[i])];
            return parse(isSwap, flags);
        }
        BOOL isSwap = strcmp(verb, "swap") == 0;
        if (!isSwap && strcmp(verb, "replay") != 0) return usage();
        Class cls = serviceClass();
        if (!cls) return unavailable(@"this runtime has no SBSDisplayToolService");
        return isSwap ? swap(cls, argv[2]) : replay(cls, argv[2]);
    }
}
