// Sender (on the host): serves one receiver at a fixed rate. sock: header + BGRA bytes over the
// socket (feed v1). mach: copy the frame's bytes into a pooled IOSurface not in use, send its port
// (feed v2 from a byte frame). machzero: send a surface that already holds the frame (feed v2 from
// an IOSurface-backed source, AVFoundation's buffer). Prints per-frame CPU.
#import <Foundation/Foundation.h>
#import <IOSurface/IOSurface.h>
#include <dlfcn.h>
#include <mach/mach.h>
#include <mach/mach_time.h>
#include <objc/message.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

static double cpu_us(void) {
    struct rusage r;
    getrusage(RUSAGE_SELF, &r);
    return r.ru_utime.tv_sec * 1e6 + r.ru_utime.tv_usec + r.ru_stime.tv_sec * 1e6 + r.ru_stime.tv_usec;
}
static int writefull(int fd, const void *b, size_t n) {
    const uint8_t *p = b;
    while (n) { ssize_t k = write(fd, p, n); if (k <= 0) return -1; p += k; n -= (size_t)k; }
    return 0;
}
// The Xcode the simulator service runs from: $DEVELOPER_DIR, else xcode-select's.
static NSString *developerDir(void) {
    const char *dir = getenv("DEVELOPER_DIR");
    if (dir && *dir) return @(dir);
    FILE *p = popen("xcode-select -p", "r");
    char line[1024] = {0};
    if (p) { fgets(line, sizeof line, p); pclose(p); }
    line[strcspn(line, "\n")] = 0;
    return @(line);
}
static IOSurfaceRef surface(int w, int h) {
    NSDictionary *props = @{(id)kIOSurfaceWidth : @(w), (id)kIOSurfaceHeight : @(h), (id)kIOSurfaceBytesPerElement : @4,
                            (id)kIOSurfacePixelFormat : @((uint32_t)'BGRA')};
    return IOSurfaceCreate((__bridge CFDictionaryRef)props);
}

int main(int argc, char **argv) {
    @autoreleasepool {
        // argv: udid, socket path, mode, width, height, fps, frames
        const char *udid = argv[1], *path = argv[2], *mode = argv[3];
        int w = atoi(argv[4]), h = atoi(argv[5]), fps = atoi(argv[6]), frames = atoi(argv[7]);
        int big = strcmp(mode, "sockbuf") == 0;
        int mach = strncmp(mode, "sock", 4) != 0, zero = strcmp(mode, "machzero") == 0;
        unlink(path);
        int ls = socket(AF_UNIX, SOCK_STREAM, 0);
        struct sockaddr_un a = {.sun_family = AF_UNIX};
        strncpy(a.sun_path, path, sizeof a.sun_path - 1);
        if (bind(ls, (void *)&a, sizeof a) || listen(ls, 1)) { perror("bind"); return 1; }
        printf("ready\n"); fflush(stdout);
        int fd = accept(ls, NULL, NULL);
        if (big) { int n = 4 << 20; setsockopt(fd, SOL_SOCKET, SO_SNDBUF, &n, sizeof n); }
        char name[128];
        if (read(fd, name, sizeof name) != sizeof name) return 1;
        mach_port_t port = MACH_PORT_NULL;
        if (mach) {
            dlopen("/Library/Developer/PrivateFrameworks/CoreSimulator.framework/CoreSimulator", RTLD_NOW);
            id ctx = ((id(*)(id, SEL, id, id))objc_msgSend)(NSClassFromString(@"SimServiceContext"), @selector(sharedServiceContextForDeveloperDir:error:),
                                                           developerDir(), nil);
            id set = ((id(*)(id, SEL, id))objc_msgSend)(ctx, @selector(defaultDeviceSetWithError:), nil);
            id dev = [set valueForKey:@"devicesByUDID"][[[NSUUID alloc] initWithUUIDString:@(udid)]];
            NSError *err = nil;
            port = ((mach_port_t(*)(id, SEL, id, NSError **))objc_msgSend)(dev, @selector(lookup:error:), @(name), &err);
            if (!port) { fprintf(stderr, "lookup failed %s\n", err.description.UTF8String); return 1; }
        }
        size_t len = (size_t)w * h * 4;
        uint8_t *src = malloc(len); // the frame as bytes (CameraFrame::bgra)
        for (size_t i = 0; i < len; i++) src[i] = (uint8_t)i;
        enum { RING = 6 };
        IOSurfaceRef ring[RING];
        for (int i = 0; i < RING; i++) ring[i] = surface(w, h);
        mach_timebase_info_data_t tb; mach_timebase_info(&tb);
        uint64_t period = (uint64_t)(1e9 / fps) * tb.denom / tb.numer, next = mach_absolute_time();
        double c0 = 0; int busy = 0;
        for (int i = 0; i < frames; i++) {
            mach_wait_until(next);
            next += period;
            if (i == 10) c0 = cpu_us();
            src[0] = (uint8_t)i; // a new frame
            uint64_t t0 = mach_absolute_time();
            if (!mach) {
                uint8_t head[16];
                memcpy(head, &w, 4); memcpy(head + 4, &h, 4); memcpy(head + 8, &t0, 8);
                if (writefull(fd, head, 16) || writefull(fd, src, len)) break;
                continue;
            }
            IOSurfaceRef s = NULL;
            for (int k = 0; k < RING; k++) {
                IOSurfaceRef c = ring[(i + k) % RING];
                if (!IOSurfaceIsInUse(c)) { s = c; break; }
            }
            if (!s) { busy++; continue; }
            if (!zero) {
                IOSurfaceLock(s, 0, NULL);
                uint8_t *dst = IOSurfaceGetBaseAddress(s);
                size_t row = IOSurfaceGetBytesPerRow(s);
                if (row == (size_t)w * 4) memcpy(dst, src, len);
                else for (int y = 0; y < h; y++) memcpy(dst + (size_t)y * row, src + (size_t)y * w * 4, (size_t)w * 4);
                IOSurfaceUnlock(s, 0, NULL);
            }
            struct { mach_msg_header_t hd; mach_msg_body_t b; mach_msg_port_descriptor_t p; uint64_t t0; } m = {0};
            m.hd.msgh_bits = MACH_MSGH_BITS(MACH_MSG_TYPE_COPY_SEND, 0) | MACH_MSGH_BITS_COMPLEX;
            m.hd.msgh_size = sizeof m;
            m.hd.msgh_remote_port = port;
            m.b.msgh_descriptor_count = 1;
            m.p.name = IOSurfaceCreateMachPort(s);
            m.p.disposition = MACH_MSG_TYPE_MOVE_SEND;
            m.p.type = MACH_MSG_PORT_DESCRIPTOR;
            m.t0 = t0;
            if (mach_msg(&m.hd, MACH_SEND_MSG | MACH_SEND_TIMEOUT, sizeof m, 0, 0, 2000, 0)) break;
        }
        double c1 = cpu_us();
        printf("tx mode=%s %dx%d cpu_us_per_frame=%.1f ring_busy=%d\n", mode, w, h, (c1 - c0) / (frames - 10), busy);
        close(fd);
        unlink(path);
    }
    return 0;
}
