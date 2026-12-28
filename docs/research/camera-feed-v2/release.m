// How soon after a simulator process lets go of a surface the host sees it free (#3279). One file,
// two programs: built for macOS it sends surfaces at a fixed rate and polls IOSurfaceIsInUse every
// 0.5 ms; built for the simulator it keeps the newest HOLD buffers, releasing the oldest as each
// new one arrives, and reports when (mach_absolute_time is one clock for both).
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#include <TargetConditionals.h>
#if TARGET_OS_SIMULATOR
#include <IOSurface/IOSurfaceRef.h>
#else
#import <IOSurface/IOSurface.h>
#include <dlfcn.h>
#include <objc/message.h>
#endif
#include <mach/mach.h>
#include <mach/mach_time.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

enum { MAX_FRAMES = 4096, MAX_RING = 32 };

static struct sockaddr_un address(const char *path) {
    struct sockaddr_un a = {.sun_family = AF_UNIX};
    strncpy(a.sun_path, path, sizeof a.sun_path - 1);
    return a;
}

#if TARGET_OS_SIMULATOR
extern mach_port_t bootstrap_port;
kern_return_t bootstrap_check_in(mach_port_t, const char *, mach_port_t *);

// argv: socket path, frames, buffers kept
int main(int argc, char **argv) {
    if (argc != 4) return 2;
    int frames = atoi(argv[2]), hold = atoi(argv[3]);
    if (frames > MAX_FRAMES || hold < 1 || hold > MAX_RING) return 2;
    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    struct sockaddr_un a = address(argv[1]);
    if (connect(fd, (void *)&a, sizeof a)) { perror("connect"); return 1; }
    char name[128] = {0};
    mach_port_t rx = MACH_PORT_NULL;
    snprintf(name, sizeof name, "dev.simee.camera.release.%d", getpid());
    if (bootstrap_check_in(bootstrap_port, name, &rx)) { fprintf(stderr, "check_in failed\n"); return 1; }
    write(fd, name, sizeof name);
    static uint64_t released[MAX_FRAMES];
    CVPixelBufferRef kept[MAX_RING] = {0};
    uint64_t index[MAX_RING] = {0};
    for (int i = 0; i < frames; i++) {
        struct { mach_msg_header_t hd; mach_msg_body_t b; mach_msg_port_descriptor_t port; uint64_t n; mach_msg_trailer_t tr; } m;
        if (mach_msg(&m.hd, MACH_RCV_MSG | MACH_RCV_TIMEOUT, 0, sizeof m, rx, 3000, MACH_PORT_NULL)) break;
        IOSurfaceRef s = IOSurfaceLookupFromMachPort(m.port.name);
        mach_port_deallocate(mach_task_self(), m.port.name);
        CVPixelBufferRef px = NULL;
        CVPixelBufferCreateWithIOSurface(NULL, s, NULL, &px);
        CFRelease(s);
        int k = i % hold;
        if (kept[k]) {
            released[index[k]] = mach_absolute_time();
            CVPixelBufferRelease(kept[k]);
        }
        kept[k] = px;
        index[k] = m.n < MAX_FRAMES ? m.n : 0;
    }
    write(fd, released, sizeof released); // 0: never released by hand
    return 0;
}
#else
static NSString *developerDir(void) {
    const char *dir = getenv("DEVELOPER_DIR");
    if (dir && *dir) return @(dir);
    FILE *p = popen("xcode-select -p", "r");
    char line[1024] = {0};
    if (p) { fgets(line, sizeof line, p); pclose(p); }
    line[strcspn(line, "\n")] = 0;
    return @(line);
}
static int cmp(const void *a, const void *b) { double x = *(double *)a, y = *(double *)b; return x < y ? -1 : x > y; }

// argv: udid, device set directory (or - for the default), socket path, frames, fps, ring size
int main(int argc, char **argv) {
    if (argc != 7) return 2;
    @autoreleasepool {
        const char *path = argv[3];
        int frames = atoi(argv[4]), fps = atoi(argv[5]), size = atoi(argv[6]);
        if (frames > MAX_FRAMES || size < 1 || size > MAX_RING) return 2;
        unlink(path);
        int ls = socket(AF_UNIX, SOCK_STREAM, 0);
        struct sockaddr_un a = address(path);
        if (bind(ls, (void *)&a, sizeof a) || listen(ls, 1)) { perror("bind"); return 1; }
        printf("ready\n"); fflush(stdout);
        int fd = accept(ls, NULL, NULL);
        char name[128];
        if (read(fd, name, sizeof name) != sizeof name) return 1;
        dlopen("/Library/Developer/PrivateFrameworks/CoreSimulator.framework/CoreSimulator", RTLD_NOW);
        id ctx = ((id(*)(id, SEL, id, id))objc_msgSend)(NSClassFromString(@"SimServiceContext"), @selector(sharedServiceContextForDeveloperDir:error:),
                                                       developerDir(), nil);
        id set = strcmp(argv[2], "-") == 0
                     ? ((id(*)(id, SEL, id))objc_msgSend)(ctx, @selector(defaultDeviceSetWithError:), nil)
                     : ((id(*)(id, SEL, id, id))objc_msgSend)(ctx, @selector(deviceSetWithPath:error:), @(argv[2]), nil);
        id dev = [set valueForKey:@"devicesByUDID"][[[NSUUID alloc] initWithUUIDString:@(argv[1])]];
        NSError *err = nil;
        mach_port_t port = ((mach_port_t(*)(id, SEL, id, NSError **))objc_msgSend)(dev, @selector(lookup:error:), @(name), &err);
        if (!port) { fprintf(stderr, "lookup failed: %s\n", err.description.UTF8String); return 1; }
        IOSurfaceRef ring[MAX_RING];
        int holds[MAX_RING]; // the frame each surface carries, -1 when free
        for (int i = 0; i < size; i++) {
            NSDictionary *props = @{(id)kIOSurfaceWidth : @1280, (id)kIOSurfaceHeight : @720, (id)kIOSurfaceBytesPerElement : @4,
                                    (id)kIOSurfacePixelFormat : @((uint32_t)'BGRA')};
            ring[i] = IOSurfaceCreate((__bridge CFDictionaryRef)props);
            holds[i] = -1;
        }
        static uint64_t freed[MAX_FRAMES], released[MAX_FRAMES];
        mach_timebase_info_data_t tb; mach_timebase_info(&tb);
        double ms = (double)tb.numer / tb.denom / 1e6;
        uint64_t period = (uint64_t)(1000.0 / fps / ms), step = (uint64_t)(0.5 / ms), next = mach_absolute_time();
        int busy = 0, most = 0;
        for (int i = 0; i < frames; i++) {
            while (mach_absolute_time() < next) { // poll until the next frame is due
                for (int k = 0; k < size; k++)
                    if (holds[k] >= 0 && !IOSurfaceIsInUse(ring[k])) { freed[holds[k]] = mach_absolute_time(); holds[k] = -1; }
                mach_wait_until(mach_absolute_time() + step);
            }
            next += period;
            int k = 0, held = 0;
            for (int j = 0; j < size; j++) held += holds[j] >= 0;
            if (held > most) most = held;
            while (k < size && holds[k] >= 0) k++;
            if (k == size) { busy++; continue; }
            struct { mach_msg_header_t hd; mach_msg_body_t b; mach_msg_port_descriptor_t p; uint64_t n; } m = {0};
            m.hd.msgh_bits = MACH_MSGH_BITS(MACH_MSG_TYPE_COPY_SEND, 0) | MACH_MSGH_BITS_COMPLEX;
            m.hd.msgh_size = sizeof m;
            m.hd.msgh_remote_port = port;
            m.b.msgh_descriptor_count = 1;
            m.p.name = IOSurfaceCreateMachPort(ring[k]);
            m.p.disposition = MACH_MSG_TYPE_MOVE_SEND;
            m.p.type = MACH_MSG_PORT_DESCRIPTOR;
            m.n = (uint64_t)i;
            holds[k] = i;
            if (mach_msg(&m.hd, MACH_SEND_MSG | MACH_SEND_TIMEOUT, sizeof m, 0, 0, 2000, 0)) break;
        }
        uint8_t *p = (uint8_t *)released;
        size_t left = sizeof released;
        while (left) { ssize_t k = read(fd, p, left); if (k <= 0) break; p += k; left -= (size_t)k; }
        static double late[MAX_FRAMES];
        int n = 0;
        for (int i = 10; i < frames; i++)
            if (released[i] && freed[i]) late[n++] = ((double)freed[i] - (double)released[i]) * ms;
        qsort(late, (size_t)n, sizeof(double), cmp);
        if (n) printf("release_ms n=%d p50=%.2f p95=%.2f p99=%.2f max=%.2f most_held=%d dropped=%d\n", n, late[n / 2], late[n * 95 / 100], late[n * 99 / 100], late[n - 1], most, busy);
        unlink(path);
    }
    return 0;
}
#endif
