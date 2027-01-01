// The app's frames in memory it shares with simee (#6477; the lines and the slots: crates/sim-encode/src/run_frames.rs). Core
// Animation's own renderer draws every window into one texture, only what changed, and the GPU copies that into a slot. No
// processor copies a pixel, and the main thread waits for none of it. Nothing is drawn while nobody watches or nothing changes.
#import "app.h"
#import <Metal/Metal.h>
#import <QuartzCore/QuartzCore.h>
#import <UIKit/UIKit.h>
#import <fcntl.h>
#import <os/lock.h>
#import <pthread.h>
#import <sys/mman.h>
#import <sys/socket.h>

@interface CALayerHost : CALayer
@property unsigned contextId;
@property BOOL preservesFlip;
@end
@interface NSObject (Frames)
- (unsigned)_contextId;
@end

#define SLOTS 8
static const CGFloat kScale = 3;
static int toSimee = -1;
static size_t slots, slotBytes;
static uint8_t *memory;
static os_unfair_lock lock = OS_UNFAIR_LOCK_INIT; // over `out`
static uint64_t out[SLOTS]; // the frame simee has in each slot, or 0
static _Atomic unsigned rate; // frames a second somebody has use for, or 0
// The main thread's: the frames told, those not drawn for want of a slot, and whether one is owed though nothing changes.
static uint64_t told, dropped;
static BOOL owed;
static dispatch_source_t ticks;
static id<MTLDevice> device;
static id<MTLCommandQueue> queue;
static id<MTLBuffer> buffers[SLOTS];
static id<MTLTexture> texture;
static CARenderer *renderer;
static uint64_t laidOut;
static dispatch_queue_t telling;

static void tell(const char *line) {
  for (size_t n = strlen(line); n;) {
    ssize_t did = write(toSimee, line, n);
    if (did < 0 && errno == EINTR) continue;
    if (did <= 0) return; // simee is gone, and the launcher ends this process
    line += did, n -= did;
  }
}

static BOOL setUp(void) {
  if (device) return YES;
  device = MTLCreateSystemDefaultDevice();
  queue = [device newCommandQueue];
  for (size_t i = 0; i < slots; i++) {
    buffers[i] = [device newBufferWithBytesNoCopy:memory + i * slotBytes length:slotBytes options:MTLResourceStorageModeShared deallocator:nil];
    if (!buffers[i]) return NO;
  }
  return queue != nil;
}

// What decides how the windows are laid: which they are, where and how large.
static uint64_t layout(NSArray<UIWindow *> *all, CGSize size) {
  uint64_t h = 14695981039346656037u;
#define MIX(v) h = (h ^ (uint64_t)(v)) * 1099511628211u
  MIX(size.width), MIX(size.height);
  for (UIWindow *w in all) {
    MIX([w _contextId]), MIX(w.frame.origin.x * kScale), MIX(w.frame.origin.y * kScale);
    MIX(w.bounds.size.width * kScale), MIX(w.bounds.size.height * kScale);
  }
  return h;
}

// Lays the windows in a tree of this file's own: each is hosted by its context, so the app's own layers stay as they are.
static void lay(NSArray<UIWindow *> *all, CGSize size) {
  if (!texture || texture.width != size.width || texture.height != size.height) {
    MTLTextureDescriptor *td = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm
                                                                                  width:size.width
                                                                                 height:size.height
                                                                              mipmapped:NO];
    td.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
    td.storageMode = MTLStorageModePrivate;
    texture = [device newTextureWithDescriptor:td];
    renderer = [CARenderer rendererWithMTLTexture:texture options:@{@"kCARendererMetalCommandQueue" : queue}];
  }
  [CATransaction begin];
  [CATransaction setDisableActions:YES];
  CALayer *root = [CALayer layer];
  root.frame = CGRectMake(0, 0, size.width, size.height);
  root.backgroundColor = UIColor.blackColor.CGColor;
  // The renderer draws bottom up. Turned here and kept by each host, all comes out with its top row first.
  root.geometryFlipped = YES;
  root.sublayerTransform = CATransform3DMakeScale(1, -1, 1);
  for (UIWindow *w in all) {
    CALayerHost *h = [CALayerHost layer];
    h.anchorPoint = CGPointZero;
    h.position = CGPointMake(w.frame.origin.x * kScale, w.frame.origin.y * kScale);
    h.bounds = w.bounds;
    h.transform = CATransform3DMakeScale(kScale, kScale, 1);
    h.contextId = [w _contextId];
    h.preservesFlip = YES;
    [root addSublayer:h];
  }
  renderer.layer = root;
  renderer.bounds = root.bounds;
  [CATransaction commit];
  [CATransaction flush];
}

static int freeSlot(void) {
  int found = -1;
  os_unfair_lock_lock(&lock);
  for (size_t i = 0; i < slots && found < 0; i++)
    if (!out[i]) found = (int)i, out[i] = told + 1;
  os_unfair_lock_unlock(&lock);
  return found;
}

// Draws what changed since the last frame, if anything did, and hands it over.
static void tick(void) {
  if (!rate || !setUp()) return;
  NSArray<UIWindow *> *all = windows();
  if (!all.count) return;
  double began = CACurrentMediaTime();
  CGSize size = all.lastObject.screen.bounds.size;
  size.width *= kScale, size.height *= kScale;
  size_t stride = ((size_t)size.width * 4 + 63) / 64 * 64;
  if (stride * (size_t)size.height > slotBytes) return;
  uint64_t now = layout(all, size);
  if (now != laidOut) lay(all, size), laidOut = now, owed = YES;
  [renderer beginFrameAtTime:began timeStamp:NULL];
  CGRect changed = renderer.updateBounds;
  if (CGRectIsEmpty(changed) && !owed) {
    [renderer endFrame];
    return;
  }
  int slot = freeSlot();
  if (slot < 0) {
    if (!CGRectIsEmpty(changed)) dropped++;
    owed = YES; // or the last picture before a pause would never come
    [renderer endFrame];
    return;
  }
  if (owed) [renderer addUpdateRect:renderer.bounds];
  [renderer render];
  [renderer endFrame];
  owed = NO;
  uint64_t seq = ++told, missed = dropped;
  id<MTLCommandBuffer> c = [queue commandBuffer];
  id<MTLBlitCommandEncoder> copy = [c blitCommandEncoder];
  [copy copyFromTexture:texture
                   sourceSlice:0
                   sourceLevel:0
                  sourceOrigin:MTLOriginMake(0, 0, 0)
                    sourceSize:MTLSizeMake(size.width, size.height, 1)
                      toBuffer:buffers[slot]
             destinationOffset:0
        destinationBytesPerRow:stride
      destinationBytesPerImage:stride * (size_t)size.height];
  [copy endEncoding];
  [c addCompletedHandler:^(id<MTLCommandBuffer> done) {
    double age = CACurrentMediaTime() - began;
    dispatch_async(telling, ^{
      char line[200];
      snprintf(line, sizeof line, "frame %llu %d %d %d %llu %llu 0\n", seq, slot, (int)size.width, (int)size.height,
               (unsigned long long)(age * 1e6), missed);
      tell(line);
    });
  }];
  [c commit];
}

static void watch(unsigned fps) {
  rate = fps;
  dispatch_async(dispatch_get_main_queue(), ^{
    unsigned most = rate;
    if (!most) {
      if (ticks) dispatch_source_cancel(ticks), ticks = nil;
      return;
    }
    owed = YES;
    BOOL first = !ticks;
    if (first) ticks = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, DISPATCH_TIMER_STRICT, dispatch_get_main_queue());
    dispatch_source_set_timer(ticks, DISPATCH_TIME_NOW, NSEC_PER_SEC / most, 0);
    if (!first) return;
    dispatch_source_set_event_handler(ticks, ^{
      tick();
    });
    dispatch_activate(ticks);
  });
}

static void *listen_(void *first) {
  char text[4096];
  size_t have = strlen(first);
  memcpy(text, first, have);
  free(first);
  for (;;) {
    char *at = text, *end;
    while ((end = memchr(at, '\n', text + have - at))) {
      *end = 0;
      unsigned long long seq;
      unsigned side, fps;
      // The GPU draws the whole screen as fast as a part of it, so the size is no matter here.
      if (sscanf(at, "watch %u %u", &side, &fps) == 2) watch(fps);
      else if (sscanf(at, "release %llu", &seq) == 1) {
        os_unfair_lock_lock(&lock);
        for (size_t i = 0; i < slots; i++)
          if (out[i] == seq) out[i] = 0;
        os_unfair_lock_unlock(&lock);
      }
      at = end + 1;
    }
    have -= at - text;
    memmove(text, at, have);
    ssize_t n = read(toSimee, text + have, sizeof text - have);
    if (n < 0 && errno == EINTR) continue;
    if (n <= 0) break;
    have += n;
  }
  watch(0);
  return NULL;
}

// Before the app's own code: takes the socket this process was given as its standard input, and the memory that comes with
// its first line.
__attribute__((constructor)) static void open_(void) {
  if (!getenv("SIMEE_FRAMES")) return;
  unsetenv("SIMEE_FRAMES");
  toSimee = fcntl(0, F_DUPFD_CLOEXEC, 3);
  int nothing = open("/dev/null", O_RDONLY);
  if (nothing > 0) dup2(nothing, 0), close(nothing);
  else close(0);
  if (toSimee < 0) return;
  char text[512];
  union {
    struct cmsghdr head;
    char room[CMSG_SPACE(sizeof(int))];
  } with = {0};
  struct iovec into = {text, sizeof text - 1};
  struct msghdr m = {.msg_iov = &into, .msg_iovlen = 1, .msg_control = &with, .msg_controllen = sizeof with};
  ssize_t n = recvmsg(toSimee, &m, 0);
  struct cmsghdr *c = n > 0 ? CMSG_FIRSTHDR(&m) : NULL;
  if (!c || c->cmsg_type != SCM_RIGHTS) return;
  text[n] = 0;
  int fd;
  memcpy(&fd, CMSG_DATA(c), sizeof fd);
  char *rest = strchr(text, '\n');
  if (rest && sscanf(text, "ring %zu %zu\n", &slots, &slotBytes) == 2 && slots && slots <= SLOTS) {
    memory = mmap(NULL, slots * slotBytes, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
  }
  close(fd);
  if (!memory || memory == MAP_FAILED || ![CALayerHost instancesRespondToSelector:@selector(setPreservesFlip:)]) {
    close(toSimee); // simee hears that no frames come, and the run goes on without
    return;
  }
  telling = dispatch_queue_create("frames", NULL);
  pthread_t t;
  pthread_create(&t, NULL, listen_, strdup(rest + 1));
  pthread_detach(t);
}
