// Does a run's steps in the app and writes what each did. The run's folder is $HOME: `steps.jsonl` holds the steps (one JSON
// object a line, sim_core::host_app's), `results.jsonl` gets one object a line: `started`, a `step` for each, `done`; or
// `unavailable` (a private name this iOS hasn't got) or `threw`. An element tree goes out as the simulator's accessibility
// helper writes it (crates/sim-coresim/native/axserver.m), so the same reader takes both.
#import "app.h"
#import <Metal/Metal.h>
#import <QuartzCore/QuartzCore.h>
#import <UIKit/UIKit.h>
#import <dlfcn.h>
#import <mach/mach_time.h>
#import <objc/runtime.h>
#import <pthread.h>
#import <sys/sysctl.h>
#import <sys/time.h>

typedef struct __IOHIDEvent *HID;

@interface CALayerHost : CALayer
@property unsigned contextId;
@end
@interface NSObject (Steps)
- (unsigned)_contextId;
- (id)firstResponder;
- (void)_enqueueHIDEvent:(HID)e;
- (void)_updateApplicationAccessibility;
@end

static const CGFloat kScale = 3;
static const double kSettleEvery = 0.05, kSettleMost = 3;

// ---- Writing ---------------------------------------------------------------------------------

static NSString *inRun(NSString *name) { return [@(getenv("HOME")) stringByAppendingPathComponent:name]; }

// What JSON can say of `v`: a number that is none is left out, and half a character of UTF-16 becomes a question mark.
static id sayable(id v) {
  if ([v isKindOfClass:NSString.class])
    return [[NSString alloc] initWithData:[v dataUsingEncoding:NSUTF8StringEncoding allowLossyConversion:YES] encoding:NSUTF8StringEncoding] ?: @"";
  if ([v isKindOfClass:NSNumber.class]) return isfinite([v doubleValue]) ? v : nil;
  if ([v isKindOfClass:NSArray.class]) {
    NSMutableArray *a = [NSMutableArray new];
    for (id one in v) [a addObject:sayable(one) ?: NSNull.null];
    return a;
  }
  if (![v isKindOfClass:NSDictionary.class]) return v;
  NSMutableDictionary *d = [NSMutableDictionary new];
  for (id key in v) d[sayable(key)] = sayable(v[key]);
  return d;
}
static NSData *json(id event) {
  return [NSJSONSerialization isValidJSONObject:event] ? [NSJSONSerialization dataWithJSONObject:event options:0 error:nil] : nil;
}
static void writeEvent(NSDictionary *event) {
  static FILE *out;
  NSData *line = json(event) ?: json(sayable(event));
  @synchronized(NSFileManager.class) {
    if (!out) out = fopen(inRun(@"results.jsonl").fileSystemRepresentation, "a");
    if (!out || !line) return;
    fwrite(line.bytes, 1, line.length, out);
    fputc('\n', out);
    fflush(out);
  }
}

// The app can ask from any thread, before Foundation is ready: plain C until a step collects them.
static pthread_mutex_t gLock = PTHREAD_MUTEX_INITIALIZER;
static char *gAsked[64];
static unsigned gAskedCount, gToldCount;
void notHere(const char *what, const char *needs) {
  char text[256];
  snprintf(text, sizeof text, "%s: not available here, it needs %s", what, needs);
  size_t n = strlen(what);
  pthread_mutex_lock(&gLock);
  bool known = false;
  for (unsigned i = 0; i < gAskedCount; i++) known |= !strncmp(gAsked[i], what, n) && gAsked[i][n] == ':';
  if (!known && gAskedCount < sizeof gAsked / sizeof *gAsked) gAsked[gAskedCount++] = strdup(text);
  pthread_mutex_unlock(&gLock);
}
static NSArray *newlyAsked(void) {
  NSMutableArray *all = [NSMutableArray new];
  pthread_mutex_lock(&gLock);
  for (; gToldCount < gAskedCount; gToldCount++) [all addObject:@{@"kind" : @"outside", @"name" : @(gAsked[gToldCount])}];
  pthread_mutex_unlock(&gLock);
  return all;
}

static BOOL present(Class c, const char *method) {
  if (!method) return NO;
  SEL s = sel_registerName(method + 1);
  if (*method == '+') return class_getClassMethod(c, s) != NULL;
  // Some scene settings are answered by the object, not by a method of its class.
  return class_getInstanceMethod(c, s) || (strstr(class_getName(c), "SceneSettings") && [[c new] methodSignatureForSelector:s]);
}
bool namesPresent(void) {
  static const char *const names[][3] = {
#define NAME(c, m, older) {c, m, older},
#define FUNCTION(f) {0, f, 0},
#include "names.h"
  };
  dlopen("/System/Library/PrivateFrameworks/AssistantServices.framework/AssistantServices", RTLD_NOW);
  if (!dlopen("/System/Library/Frameworks/IOKit.framework/IOKit", RTLD_NOW))
    dlopen("/System/Library/Frameworks/IOKit.framework/Versions/A/IOKit", RTLD_NOW);
  for (unsigned i = 0; i < sizeof names / sizeof *names; i++) {
    const char *class = names[i][0], *name = names[i][1];
    Class c = class ? objc_getClass(class) : Nil;
    if (class ? c && (present(c, name) || present(c, names[i][2])) : dlsym(RTLD_DEFAULT, name) != NULL) continue;
    writeEvent(@{@"event" : @"unavailable", @"name" : class ? [NSString stringWithFormat:@"%c[%s %s]", *name, class, name + 1] : @(name)});
    _exit(0);
  }
  return true;
}

// ---- The screen ------------------------------------------------------------------------------

// Every visible window of the app, back to front.
static NSArray<UIWindow *> *windows(void) {
  NSMutableArray *a = [NSMutableArray new];
  for (UIWindowScene *s in UIApplication.sharedApplication.connectedScenes) {
    if (![s isKindOfClass:UIWindowScene.class]) continue;
    for (UIWindow *w in s.windows)
      if (!w.hidden) [a addObject:w];
  }
  [a sortWithOptions:NSSortStable
      usingComparator:^(UIWindow *x, UIWindow *y) {
        return x.windowLevel < y.windowLevel ? NSOrderedAscending : x.windowLevel > y.windowLevel ? NSOrderedDescending : NSOrderedSame;
      }];
  return a;
}
static UIWindow *keyWindow(void) {
  for (UIWindowScene *s in UIApplication.sharedApplication.connectedScenes)
    if ([s isKindOfClass:UIWindowScene.class] && s.windows.count) return s.keyWindow ?: s.windows.firstObject;
  return nil;
}
static CGRect screen(void) { return keyWindow().screen.bounds; }

// Where every layer shows now, as one number: two equal ones mean that nothing moved in between.
static uint64_t mix(uint64_t h, const void *bytes, size_t n) {
  for (size_t i = 0; i < n; i++) h = (h ^ ((const uint8_t *)bytes)[i]) * 0x100000001b3;
  return h;
}
static uint64_t looks(CALayer *l, uint64_t h) {
  CALayer *p = l.presentationLayer ?: l;
  if (p.hidden) return h;
  CGPoint at = p.position;
  CGRect b = p.bounds;
  float o = p.opacity;
  CATransform3D t = p.transform;
  h = mix(mix(mix(mix(h, &at, sizeof at), &b, sizeof b), &o, sizeof o), &t, sizeof t);
  for (CALayer *k in [l.sublayers copy]) h = looks(k, h);
  return h;
}
static void after(double s, void (^b)(void)) {
  dispatch_after(dispatch_time(0, (int64_t)(s * NSEC_PER_SEC)), dispatch_get_main_queue(), b);
}
static uint64_t looksNow(void) {
  uint64_t now = 0xcbf29ce484222325;
  for (UIWindow *w in windows()) now = looks(w.layer, now);
  return now;
}
// Calls `then` once the screen stood still for three looks, or after 3 s with NO: something keeps moving, such as a spinner.
static void settle(double since, uint64_t last, int same, void (^then)(BOOL)) {
  after(kSettleEvery, ^{
    uint64_t now = looksNow();
    int still = now == last ? same + 1 : 0;
    if (still >= 3) then(YES);
    else if (CACurrentMediaTime() - since > kSettleMost) then(NO);
    else settle(since, now, still, then);
  });
}

// While a picture is taken the windows are turned over. No layer may lay itself out then: TextKit redraws its text in that
// pass, the wrong way up. The pass runs again when the windows are turned back.
static BOOL turned;
static void holdLayout(void) {
  static dispatch_once_t once;
  dispatch_once(&once, ^{
    SEL s = @selector(layoutSublayers);
    Method m = class_getInstanceMethod(CALayer.class, s);
    void (*was)(id, SEL) = (void *)method_getImplementation(m);
    method_setImplementation(m, imp_implementationWithBlock(^(CALayer *l) {
                               if (!turned) was(l, s);
                             }));
  });
}
// The app's own layer trees through Core Animation's own renderer: one CALayerHost per window context, scaled to pixels, drawn
// into a texture. The answer is what went wrong.
static NSString *picture(NSString *path) {
  static id<MTLDevice> d;
  static id<MTLCommandQueue> q;
  static dispatch_once_t once;
  dispatch_once(&once, ^{
    d = MTLCreateSystemDefaultDevice();
    q = [d newCommandQueue];
  });
  if (!q) return @"there is no GPU to draw with";
  NSUInteger W = screen().size.width * kScale, H = screen().size.height * kScale;
  if (!W || !H) return @"the app shows no window";
  MTLTextureDescriptor *td = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm
                                                                                width:W
                                                                               height:H
                                                                            mipmapped:NO];
  td.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
  td.storageMode = MTLStorageModePrivate;
  id<MTLTexture> tex = [d newTextureWithDescriptor:td];
  CARenderer *r = [CARenderer rendererWithMTLTexture:tex options:@{@"kCARendererMetalCommandQueue" : q}];
  holdLayout();
  [CATransaction flush];
  turned = YES;
  [CATransaction begin];
  [CATransaction setDisableActions:YES];
  CALayer *root = [CALayer layer];
  root.frame = CGRectMake(0, 0, W, H);
  root.backgroundColor = UIColor.blackColor.CGColor;
  // The renderer draws bottom up: every window is laid out upside down for this one drawing, and the picture turned over below.
  // The flag has to sit on the window's own layer; it isn't inherited through a CALayerHost.
  NSArray<UIWindow *> *all = windows();
  for (UIWindow *w in all) {
    CALayerHost *h = [CALayerHost layer];
    h.anchorPoint = CGPointZero;
    h.position = CGPointMake(w.frame.origin.x * kScale, H - CGRectGetMaxY(w.frame) * kScale);
    h.bounds = w.bounds;
    h.transform = CATransform3DMakeScale(kScale, kScale, 1);
    h.contextId = [w _contextId];
    [root addSublayer:h];
    w.layer.geometryFlipped = YES;
  }
  r.layer = root;
  r.bounds = root.bounds;
  [CATransaction commit];
  [CATransaction flush];
  [r beginFrameAtTime:CACurrentMediaTime() timeStamp:NULL];
  [r addUpdateRect:r.bounds];
  [r render];
  [r endFrame];
  [CATransaction begin];
  [CATransaction setDisableActions:YES];
  for (UIWindow *w in all) w.layer.geometryFlipped = NO;
  turned = NO;
  [CATransaction commit];
  [CATransaction flush];
  id<MTLBuffer> buf = [d newBufferWithLength:W * H * 4 options:MTLResourceStorageModeShared];
  id<MTLCommandBuffer> c = [q commandBuffer];
  id<MTLBlitCommandEncoder> b = [c blitCommandEncoder];
  [b copyFromTexture:tex
                   sourceSlice:0
                   sourceLevel:0
                  sourceOrigin:MTLOriginMake(0, 0, 0)
                    sourceSize:MTLSizeMake(W, H, 1)
                      toBuffer:buf
             destinationOffset:0
        destinationBytesPerRow:W * 4
      destinationBytesPerImage:W * H * 4];
  [b endEncoding];
  [c commit];
  [c waitUntilCompleted];
  if (c.status != MTLCommandBufferStatusCompleted)
    return [NSString stringWithFormat:@"the GPU didn't draw it: %@", c.error.localizedDescription ?: @"no reason given"];
  uint8_t *px = buf.contents, *line = malloc(W * 4);
  for (NSUInteger y = 0; y < H / 2; y++) {
    uint8_t *top = px + y * W * 4, *bottom = px + (H - 1 - y) * W * 4;
    memcpy(line, top, W * 4);
    memcpy(top, bottom, W * 4);
    memcpy(bottom, line, W * 4);
  }
  free(line);
  CGColorSpaceRef cs = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
  CGContextRef g = CGBitmapContextCreate(px, W, H, 8, W * 4, cs, kCGBitmapByteOrder32Little | (uint32_t)kCGImageAlphaPremultipliedFirst);
  CGImageRef i = CGBitmapContextCreateImage(g);
  BOOL kept = [UIImagePNGRepresentation([UIImage imageWithCGImage:i]) writeToFile:path atomically:YES];
  CGImageRelease(i);
  CGContextRelease(g);
  CGColorSpaceRelease(cs);
  return kept ? nil : @"the picture couldn't be written";
}

// ---- Elements --------------------------------------------------------------------------------

static NSString *said(id o, SEL s) {
  if (![o respondsToSelector:s]) return nil;
  id v = ((id (*)(id, SEL))[o methodForSelector:s])(o, s);
  if ([v isKindOfClass:NSAttributedString.class]) v = [v string];
  return [v isKindOfClass:NSString.class] ? v : nil;
}
// One element and what is in it, as the app itself answers: elements where a container names them, else subviews.
static NSMutableDictionary *element(id o, int depth, int *count, NSMutableArray *leaves) {
  if (!o || depth > 80 || ++*count > 20000) return nil;
  if ([o isKindOfClass:UIView.class] && ([(UIView *)o isHidden] || [(UIView *)o alpha] < 0.01)) return nil;
  if ([o accessibilityElementsHidden]) return nil;
  NSMutableDictionary *n = [NSMutableDictionary new];
  n[@"class"] = @(object_getClassName(o));
  n[@"identifier"] = said(o, @selector(accessibilityIdentifier));
  CGRect f = [o accessibilityFrame];
  if (isfinite(f.origin.x) && isfinite(f.origin.y) && isfinite(f.size.width) && isfinite(f.size.height) && !CGRectIsInfinite(f))
    n[@"frame"] = @[ @(f.origin.x), @(f.origin.y), @(f.size.width), @(f.size.height) ];
  SEL type = sel_registerName("_accessibilityAutomationType");
  if ([o respondsToSelector:type]) n[@"type"] = @(((NSInteger (*)(id, SEL))[o methodForSelector:type])(o, type));
  if ([o isAccessibilityElement]) {
    n[@"label"] = said(o, @selector(accessibilityLabel));
    n[@"value"] = said(o, @selector(accessibilityValue));
    n[@"placeholder"] = said(o, sel_registerName("accessibilityPlaceholderValue"));
    n[@"traits"] = @([o accessibilityTraits]);
    [leaves addObject:n];
    return n;
  }
  NSArray *kids = [o accessibilityElements];
  if (!kids.count) {
    NSInteger c = [o accessibilityElementCount];
    NSMutableArray *a = [NSMutableArray new];
    for (NSInteger i = 0; c != NSNotFound && i < c && i < 5000; i++) {
      id k = [o accessibilityElementAtIndex:i];
      if (k) [a addObject:k];
    }
    kids = a;
  }
  if (!kids.count && [o isKindOfClass:UIView.class]) kids = [(UIView *)o subviews];
  NSMutableArray *a = [NSMutableArray new];
  for (id k in kids) {
    NSDictionary *c = element(k, depth + 1, count, leaves);
    if (c) [a addObject:c];
  }
  n[@"children"] = a;
  return n;
}
static NSDictionary *tree(NSMutableArray *leaves) {
  int count = 0;
  NSMutableArray *roots = [NSMutableArray new];
  for (UIWindow *w in windows()) {
    NSMutableDictionary *n = element(w, 0, &count, leaves);
    if (!n) continue;
    n[@"type"] = @2; // a window, as the helper counts
    [roots addObject:n];
  }
  return @{@"class" : @"UIApplication", @"type" : @1, @"children" : roots};
}
static BOOL isSecret(NSDictionary *n) {
  return ([n[@"traits"] unsignedLongLongValue] >> 24 & 1) || [n[@"type"] intValue] == 50 || [n[@"class"] containsString:@"SecureTextField"];
}
static NSArray<NSString *> *texts(NSArray *leaves) {
  NSMutableArray *a = [NSMutableArray new];
  for (NSDictionary *n in leaves) {
    if ([n[@"label"] length]) [a addObject:n[@"label"]];
    if ([n[@"value"] length] && !isSecret(n)) [a addObject:n[@"value"]];
  }
  return a;
}

// ---- Touches ---------------------------------------------------------------------------------

// A finger event as the digitizer sends it, through UIKit's own input queue. `mask`: 3 range and touch (down, up), 4 position
// (move).
static void finger(CGPoint p, BOOL down, unsigned mask) {
  static HID (*hand)(CFAllocatorRef, uint64_t, uint32_t, uint32_t, uint32_t, uint32_t, uint32_t, double, double, double, double, double,
                     bool, bool, uint32_t);
  static HID (*tip)(CFAllocatorRef, uint64_t, uint32_t, uint32_t, uint32_t, double, double, double, double, double, double, double, double,
                    double, double, bool, bool, uint32_t);
  static void (*append)(HID, HID, uint32_t), (*set)(HID, uint32_t, CFIndex);
  static void (*info)(HID, uint32_t, bool, bool, CFStringRef, double, float);
  static dispatch_once_t once;
  dispatch_once(&once, ^{ // names.h has them all: they are there
    hand = dlsym(RTLD_DEFAULT, "IOHIDEventCreateDigitizerEvent");
    tip = dlsym(RTLD_DEFAULT, "IOHIDEventCreateDigitizerFingerEventWithQuality");
    append = dlsym(RTLD_DEFAULT, "IOHIDEventAppendEvent");
    set = dlsym(RTLD_DEFAULT, "IOHIDEventSetIntegerValue");
    info = dlsym(RTLD_DEFAULT, "BKSHIDEventSetDigitizerInfo");
  });
  const uint32_t integrated = 0xB0019; // the display's own digitizer
  uint64_t now = mach_absolute_time();
  HID h = hand(NULL, now, 3 /* hand */, 0, 0, mask, 0, p.x, p.y, 0, 0, 0, down, down, 0);
  set(h, integrated, 1);
  HID f = tip(NULL, now, 1, 2, mask, p.x, p.y, 0, 0, 0, 5, 5, 1, 1, 1, down, down, 0);
  set(f, integrated, 1);
  append(h, f, 0);
  CFRelease(f);
  info(h, [keyWindow() _contextId], false, false, NULL, 0, 0);
  [(id)UIApplication.sharedApplication _enqueueHIDEvent:h];
  CFRelease(h);
}
static void press(CGPoint p, double seconds, void (^then)(void)) {
  finger(p, YES, 3);
  after(seconds, ^{
    finger(p, NO, 3);
    then();
  });
}
static void drag(CGPoint a, CGPoint b, double began, double seconds, void (^then)(void)) {
  double k = MIN(1, (CACurrentMediaTime() - began) / seconds);
  finger(CGPointMake(a.x + (b.x - a.x) * k, a.y + (b.y - a.y) * k), YES, 4);
  after(1.0 / 60, ^{
    if (k < 1) return drag(a, b, began, seconds, then);
    finger(b, NO, 3);
    then();
  });
}

// ---- Steps -----------------------------------------------------------------------------------

// Whether an element says `text`: its label, value or placeholder, upper and lower case alike. `head` takes a label that starts
// with it too: iOS joins the texts of a row into one label, "Title, subtitle".
static BOOL says(NSDictionary *n, NSString *text, BOOL head) {
  if (head)
    return [n[@"label"] rangeOfString:[text stringByAppendingString:@", "] options:NSCaseInsensitiveSearch | NSAnchoredSearch].length > 0;
  for (NSString *key in @[ @"label", @"value", @"placeholder" ])
    if (n[key] && [n[key] caseInsensitiveCompare:text] == NSOrderedSame) return YES;
  return NO;
}
// Where a touch goes: the point given in pixels, or the middle of the first element with the text; *missing when nothing says it.
static NSString *target(NSDictionary *step, CGPoint *p, BOOL *missing) {
  NSString *text = step[@"text"];
  if (!text) {
    *p = CGPointMake([step[@"x"] doubleValue] / kScale, [step[@"y"] doubleValue] / kScale);
    return CGRectContainsPoint(screen(), *p) ? nil : @"the point is outside the screen";
  }
  NSMutableArray *leaves = [NSMutableArray new];
  tree(leaves);
  BOOL outside = NO;
  for (int head = 0; head < 2; head++) {
    for (NSDictionary *n in leaves) {
      NSArray *f = n[@"frame"];
      if (!f || !says(n, text, head)) continue;
      *p = CGPointMake([f[0] doubleValue] + [f[2] doubleValue] / 2, [f[1] doubleValue] + [f[3] doubleValue] / 2);
      if (CGRectContainsPoint(screen(), *p)) return nil;
      outside = YES;
    }
  }
  if (outside) return [NSString stringWithFormat:@"“%@” is outside the screen: swipe to it first", text];
  *missing = YES;
  return [NSString stringWithFormat:@"nothing on the screen says “%@”; it says: %@", text, [texts(leaves) componentsJoinedByString:@" | "]];
}
// An app names some elements only a moment after accessibility was switched on or a screen came up: a text gets this long to appear.
static const double kNamed = 1;
static void act(NSDictionary *step, NSMutableDictionary *did, double since, void (^then)(NSString *)) {
  NSString *what = step[@"do"], *wrong;
  CGPoint p;
  if ([@[ @"tap", @"hold", @"swipe" ] containsObject:what]) {
    BOOL missing = NO;
    wrong = target(step, &p, &missing);
    if (missing && CACurrentMediaTime() - since < kNamed)
      return after(kSettleEvery, ^{
        act(step, did, since, then);
      });
    if (wrong) return then(wrong);
  }
  if ([what isEqual:@"tap"] || [what isEqual:@"hold"]) {
    did[@"x"] = @(lround(p.x * kScale));
    did[@"y"] = @(lround(p.y * kScale));
    return press(p, [what isEqual:@"tap"] ? 0.08 : 0.8, ^{
      then(nil);
    });
  }
  if ([what isEqual:@"swipe"]) {
    CGPoint to = CGPointMake([step[@"to_x"] doubleValue] / kScale, [step[@"to_y"] doubleValue] / kScale);
    if (!CGRectContainsPoint(screen(), to)) return then(@"the swipe ends outside the screen");
    finger(p, YES, 3);
    return drag(p, to, CACurrentMediaTime(), [step[@"ms"] doubleValue] / 1000, ^{
      then(nil);
    });
  }
  if ([what isEqual:@"text"]) {
    for (UIWindow *w in windows().reverseObjectEnumerator) {
      id field = [(id)w firstResponder];
      if (![field conformsToProtocol:@protocol(UIKeyInput)]) continue;
      [field insertText:step[@"text"]];
      return then(nil);
    }
    return then(@"no field has the focus: tap one first");
  }
  // `observe` and `screenshot` look at the settled screen, in run().
  then([@[ @"observe", @"screenshot" ] containsObject:what] ? nil : @"there is no such step here");
}
static BOOL accessible;
static void run(NSArray<NSDictionary *> *steps, NSUInteger i, BOOL still) {
  if (i >= steps.count) {
    if (stays()) return nextStep(^(NSDictionary *step) { run(@[ step ], 0, NO); });
    writeEvent(@{@"event" : @"done"});
    _exit(0);
  }
  NSDictionary *step = steps[i];
  double began = CACurrentMediaTime();
  NSMutableDictionary *did = [@{@"event" : @"step", @"ok" : @YES} mutableCopy];
  void (^wait)(void (^)(BOOL)) = ^(void (^then)(BOOL)) {
    // Nothing was touched yet, and the screen was still a moment ago.
    if (still && !i && [@[ @"observe", @"screenshot" ] containsObject:step[@"do"]]) return then(YES);
    // A moment for the touch to arrive, then until what it set off is over.
    after(0.05, ^{
      settle(CACurrentMediaTime(), 0, 0, then);
    });
  };
  act(step, did, began, ^(NSString *wrong) {
    wait(^(BOOL still) {
      NSString *bad = wrong;
      if (!bad && [step[@"do"] isEqual:@"screenshot"]) bad = picture(step[@"path"]);
      NSMutableArray *leaves = [NSMutableArray new];
      NSDictionary *all = tree(leaves);
      if ([step[@"do"] isEqual:@"observe"]) did[@"tree"] = all;
      if (bad) {
        did[@"ok"] = @NO;
        did[@"error"] = bad;
      }
      did[@"texts"] = texts(leaves);
      did[@"settled"] = @(still);
      did[@"stood_in"] = newlyAsked();
      did[@"ms"] = @(lround((CACurrentMediaTime() - began) * 1000));
      writeEvent(did);
      // Nothing after a step that failed: the rest was written for the screen it should have led to.
      run(steps, bad ? steps.count : i + 1, still);
    });
  });
}
static NSUncaughtExceptionHandler *previous;
static void threw(NSException *e) {
  writeEvent(@{
    @"event" : @"threw",
    @"error" : [NSString stringWithFormat:@"%@: %@", e.name, e.reason ?: @"no reason given"],
    @"stack" : [e.callStackSymbols componentsJoinedByString:@"\n"] ?: @""
  });
  if (previous) previous(e);
}
// Milliseconds since this process was started, before any of its code ran.
static long sinceStart(void) {
  int name[] = {CTL_KERN, KERN_PROC, KERN_PROC_PID, getpid()};
  struct kinfo_proc me;
  size_t n = sizeof me;
  struct timeval now;
  if (sysctl(name, 4, &me, &n, NULL, 0) || gettimeofday(&now, NULL)) return 0;
  struct timeval then = me.kp_proc.p_starttime;
  return (now.tv_sec - then.tv_sec) * 1000 + (now.tv_usec - then.tv_usec) / 1000;
}
void startSteps(void) {
  static BOOL once;
  if (once) return;
  once = YES;
  previous = NSGetUncaughtExceptionHandler();
  NSSetUncaughtExceptionHandler(threw);
  NSMutableArray *steps = [NSMutableArray new];
  NSString *all = [NSString stringWithContentsOfFile:inRun(@"steps.jsonl") encoding:NSUTF8StringEncoding error:nil];
  for (NSString *line in [all componentsSeparatedByString:@"\n"]) {
    if (!line.length) continue;
    id step = [NSJSONSerialization JSONObjectWithData:[line dataUsingEncoding:NSUTF8StringEncoding] options:0 error:nil];
    if (step) [steps addObject:step];
  }
  after(0.05, ^{
    settle(CACurrentMediaTime(), 0, 0, ^(BOOL shown) {
      // The app has shown its first screen. iOS loads some 480 libraries for this, which takes longer than all before it.
      uint64_t before = looksNow();
      accessible = YES;
      [(id)UIApplication.sharedApplication _updateApplicationAccessibility];
      // What the app wanted to do meanwhile happens now: two more looks.
      settle(CACurrentMediaTime(), before, 1, ^(BOOL still) {
        writeEvent(@{
          @"event" : @"started",
          @"pid" : @(getpid()),
          @"bundle_id" : NSBundle.mainBundle.bundleIdentifier ?: @"",
          @"ms" : @(sinceStart()),
          @"settled" : @(still),
          @"stood_in" : newlyAsked()
        });
        run(steps, 0, still);
      });
    });
  });
}

// Accessibility is off until something asks for it. An automation client asks through a daemon; here the switches that
// libAccessibility reads are answered directly: no until the first screen shows, then yes.
#define SWITCH(name)                                                                                                                       \
  extern int name(void) __attribute__((weak_import));                                                                                      \
  static int on##name(void) { return accessible; }                                                                                         \
  INTERPOSE(on##name, name)
SWITCH(_AXSAutomationEnabled)
SWITCH(_AXSApplicationAccessibilityEnabled)
SWITCH(_AXSAccessibilityEnabled)
