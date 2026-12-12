// Receiver (in the simulator): reads frames the v1 way (socket bytes into a pooled IOSurface-backed
// CVPixelBuffer, as shims/ios-camera/hooks.m does) or the v2 way (a surface's mach port, wrapped
// in a CVPixelBuffer). Prints per-frame CPU and latency (mach_absolute_time is the host's clock).
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#include <IOSurface/IOSurfaceRef.h>
#include <mach/mach.h>
#include <mach/mach_time.h>
#include <stdlib.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>
extern mach_port_t bootstrap_port;
kern_return_t bootstrap_check_in(mach_port_t, const char *, mach_port_t *);

static double cpu_us(void) {
    struct rusage r;
    getrusage(RUSAGE_SELF, &r);
    return r.ru_utime.tv_sec * 1e6 + r.ru_utime.tv_usec + r.ru_stime.tv_sec * 1e6 + r.ru_stime.tv_usec;
}
static int readfull(int fd, void *b, size_t n) {
    uint8_t *p = b;
    while (n) { ssize_t k = read(fd, p, n); if (k <= 0) return -1; p += k; n -= (size_t)k; }
    return 0;
}
static int cmp(const void *a, const void *b) { double x = *(double *)a, y = *(double *)b; return x < y ? -1 : x > y; }

int main(int argc, char **argv) {
    // argv: socket path, mode (sock|mach), frames
    const char *path = argv[1];
    int mach = strncmp(argv[2], "sock", 4) != 0;
    int big = strcmp(argv[2], "sockbuf") == 0;
    int frames = atoi(argv[3]);
    mach_timebase_info_data_t tb; mach_timebase_info(&tb);
    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    struct sockaddr_un a = {.sun_family = AF_UNIX};
    strncpy(a.sun_path, path, sizeof a.sun_path - 1);
    if (big) { int n = 4 << 20; setsockopt(fd, SOL_SOCKET, SO_RCVBUF, &n, sizeof n); }
    if (connect(fd, (void *)&a, sizeof a)) { perror("connect"); return 1; }
    char name[128] = {0};
    mach_port_t rx = MACH_PORT_NULL;
    if (mach) {
        snprintf(name, sizeof name, "dev.simee.camera.bench.%d", getpid());
        if (bootstrap_check_in(bootstrap_port, name, &rx)) { fprintf(stderr, "check_in failed\n"); return 1; }
    }
    write(fd, name, sizeof name); // the name (or zeros: socket mode)
    double *lat = calloc((size_t)frames, sizeof(double));
    CVPixelBufferPoolRef pool = NULL;
    double c0 = 0; int got = 0;
    for (int i = 0; i < frames; i++) {
        uint64_t t0; uint32_t w, h; CVPixelBufferRef px = NULL;
        if (!mach) {
            uint8_t head[16];
            if (readfull(fd, head, 16)) break;
            memcpy(&w, head, 4); memcpy(&h, head + 4, 4); memcpy(&t0, head + 8, 8);
            if (!pool) {
                NSDictionary *attrs = @{(id)kCVPixelBufferPixelFormatTypeKey : @(kCVPixelFormatType_32BGRA), (id)kCVPixelBufferWidthKey : @(w),
                                        (id)kCVPixelBufferHeightKey : @(h), (id)kCVPixelBufferIOSurfacePropertiesKey : @{}};
                CVPixelBufferPoolCreate(NULL, NULL, (__bridge CFDictionaryRef)attrs, &pool);
            }
            CVPixelBufferPoolCreatePixelBuffer(NULL, pool, &px);
            CVPixelBufferLockBaseAddress(px, 0);
            uint8_t *base = CVPixelBufferGetBaseAddress(px);
            size_t row = CVPixelBufferGetBytesPerRow(px);
            int bad = 0;
            if (row == (size_t)w * 4) bad = readfull(fd, base, (size_t)w * 4 * h);
            else for (uint32_t y = 0; y < h && !bad; y++) bad = readfull(fd, base + y * row, (size_t)w * 4);
            CVPixelBufferUnlockBaseAddress(px, 0);
            if (bad) break;
        } else {
            struct { mach_msg_header_t hd; mach_msg_body_t b; mach_msg_port_descriptor_t port; uint64_t t0; mach_msg_trailer_t tr; } m;
            if (mach_msg(&m.hd, MACH_RCV_MSG | MACH_RCV_TIMEOUT, 0, sizeof m, rx, 5000, MACH_PORT_NULL)) break;
            t0 = m.t0;
            IOSurfaceRef s = IOSurfaceLookupFromMachPort(m.port.name);
            mach_port_deallocate(mach_task_self(), m.port.name);
            if (!s) break;
            CVPixelBufferCreateWithIOSurface(NULL, s, NULL, &px);
            CFRelease(s);
        }
        uint64_t t1 = mach_absolute_time();
        if (i == 10) c0 = cpu_us(); // skip warm-up
        if (i >= 10) { lat[got++] = (double)(t1 - t0) * tb.numer / tb.denom / 1000.0; }
        CVPixelBufferRelease(px);
    }
    double c1 = cpu_us();
    qsort(lat, (size_t)got, sizeof(double), cmp);
    printf("rx mode=%s frames=%d cpu_us_per_frame=%.1f lat_us_p50=%.1f lat_us_p95=%.1f\n", argv[2], got, got ? (c1 - c0) / got : 0, got ? lat[got / 2] : 0,
           got ? lat[got * 95 / 100] : 0);
    return 0;
}
