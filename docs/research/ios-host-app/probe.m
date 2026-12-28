// The test driver for the two follow-up trials, compiled into fakes.dylib. It runs CHILD_SCRIPT, steps
// separated by ';', the same way outside a simulator and (with DRIVE_ONLY) inside one:
//   wait S | pic NAME | tree NAME | tap X,Y | tapid TEXT | swipe X1,Y1,X2,Y2 | open TEXT | type TEXT | mem | quit
//   layers CLASS | above CLASS | scene   print layers, a view's ancestors, the scene's settings
// `pic` writes NAME-layer.png (CALayer.render) and NAME-ca.png (CARenderer into a Metal texture). Inside a
// simulator it prints "SNAP NAME" instead and waits for the caller's own screenshot.
#import <Metal/Metal.h>
#import <QuartzCore/QuartzCore.h>
#import <UIKit/UIKit.h>
#import <dlfcn.h>
#import <mach/mach.h>
#import <objc/runtime.h>
#import "probe.h"
#define LOG(...) fprintf(stderr, "probe " __VA_ARGS__)

@interface CALayerHost : CALayer
@property unsigned contextId;
@end
@interface NSObject (Probe)
- (unsigned)_contextId;
- (NSArray *)_accessibilityUserTestingChildren;
- (void)_accessibilityInit;
@end

static NSString *outFile(NSString *name) { return [NSString stringWithFormat:@"%s/%@", getenv("OUT") ?: "/tmp", name]; }

// Every visible window of the app, back to front.
static NSArray<UIWindow *> *windows(void) {
  NSMutableArray *a = [NSMutableArray new];
  for (UIWindowScene *s in UIApplication.sharedApplication.connectedScenes)
    if ([s isKindOfClass:UIWindowScene.class]) for (UIWindow *w in s.windows) if (!w.hidden) [a addObject:w];
  [a sortWithOptions:NSSortStable usingComparator:^(UIWindow *x, UIWindow *y) { return x.windowLevel < y.windowLevel ? NSOrderedAscending : x.windowLevel > y.windowLevel ? NSOrderedDescending : NSOrderedSame; }];
  return a;
}

// Layers under a view of the named class, with what decides which way up their contents are drawn.
static void layerLines(CALayer *l, int depth, BOOL inside, NSString *cls) {
  id d = l.delegate; inside |= [d isKindOfClass:NSClassFromString(cls)];
  id c = l.contents; CGAffineTransform t = [l respondsToSelector:sel_registerName("contentsTransform")] ? [[l valueForKey:@"contentsTransform"] CGAffineTransformValue] : CGAffineTransformIdentity;
  if (inside) LOG("layer %*s%s of %s flipped %d contentsFlipped %d needsDisplay %d contents %s transform %g,%g,%g,%g gravity %s format %s async %d\n", depth, "", object_getClassName(l), d ? object_getClassName(d) : "-",
                  l.geometryFlipped, l.contentsAreFlipped, l.needsDisplay, c ? [[[c description] stringByReplacingOccurrencesOfString:@"\n" withString:@" "] UTF8String] : "-", t.a, t.b, t.c, t.d, l.contentsGravity.UTF8String, l.contentsFormat.UTF8String, l.drawsAsynchronously);
  for (CALayer *k in l.sublayers) layerLines(k, depth + 1, inside, cls);
}

// While a picture is taken the windows are turned over. No layer may lay itself out then: TextKit redraws its text
// in that pass, the wrong way up. The pass runs again when the windows are turned back.
static BOOL turned;
static void holdLayout(void) {
  static dispatch_once_t once; dispatch_once(&once, ^{
    SEL s = @selector(layoutSublayers); Method m = class_getInstanceMethod(CALayer.class, s); void (*was)(id, SEL) = (void *)method_getImplementation(m);
    method_setImplementation(m, imp_implementationWithBlock(^(CALayer *l) { if (!turned) was(l, s); }));
  });
}

static void layerPicture(NSString *name) {
  double t = CACurrentMediaTime();
  UIGraphicsImageRendererFormat *f = [UIGraphicsImageRendererFormat new]; f.scale = 3;
  CGSize size = window().bounds.size;
  UIImage *i = [[[UIGraphicsImageRenderer alloc] initWithSize:size format:f] imageWithActions:^(UIGraphicsImageRendererContext *c) {
    for (UIWindow *w in windows()) [w.layer renderInContext:c.CGContext]; }];
  [UIImagePNGRepresentation(i) writeToFile:outFile([name stringByAppendingString:@"-layer.png"]) atomically:YES];
  LOG("picture %s-layer.png, %.0f ms\n", name.UTF8String, (CACurrentMediaTime() - t) * 1000);
}

// The app's own layer trees through Core Animation's own renderer: one CALayerHost per window context,
// scaled to pixels, drawn into a texture.
static void rendererPicture(NSString *name) {
  double t = CACurrentMediaTime();
  static id<MTLDevice> d; static id<MTLCommandQueue> q; static dispatch_once_t once;
  dispatch_once(&once, ^{ d = MTLCreateSystemDefaultDevice(); q = [d newCommandQueue]; LOG("metal device %s\n", d.name.UTF8String ?: "none"); });
  if (!d) return;
  CGFloat s = 3; CGSize size = window().bounds.size; NSUInteger W = size.width * s, H = size.height * s;
  MTLTextureDescriptor *td = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm width:W height:H mipmapped:NO];
  td.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead; td.storageMode = MTLStorageModePrivate;
  id<MTLTexture> tex = [d newTextureWithDescriptor:td];
  CARenderer *r = [CARenderer rendererWithMTLTexture:tex options:@{@"kCARendererMetalCommandQueue": q}];
  holdLayout(); [CATransaction flush]; turned = YES;
  [CATransaction begin]; [CATransaction setDisableActions:YES];
  CALayer *root = [CALayer layer]; root.frame = CGRectMake(0, 0, W, H); root.backgroundColor = UIColor.blackColor.CGColor;
  // The renderer draws bottom up: every window is laid out upside down for this one drawing, and the picture turned
  // over below. The flag has to sit on the window's own layer; it isn't inherited through a CALayerHost.
  for (UIWindow *w in windows()) {
    CALayerHost *h = [CALayerHost layer]; h.anchorPoint = CGPointZero; h.position = CGPointMake(w.frame.origin.x * s, H - CGRectGetMaxY(w.frame) * s);
    h.bounds = w.bounds; h.transform = CATransform3DMakeScale(s, s, 1); h.contextId = [w _contextId]; [root addSublayer:h]; w.layer.geometryFlipped = YES;
    LOG("  window %s level %g context %u\n", object_getClassName(w), w.windowLevel, [w _contextId]);
  }
  r.layer = root; r.bounds = root.bounds;
  [CATransaction commit]; [CATransaction flush];
  [r beginFrameAtTime:CACurrentMediaTime() timeStamp:NULL]; [r addUpdateRect:r.bounds]; [r render]; [r endFrame];
  [CATransaction begin]; [CATransaction setDisableActions:YES]; for (UIWindow *w in windows()) w.layer.geometryFlipped = NO; turned = NO; [CATransaction commit]; [CATransaction flush];
  id<MTLBuffer> buf = [d newBufferWithLength:W * H * 4 options:MTLResourceStorageModeShared];
  id<MTLCommandBuffer> c = [q commandBuffer]; id<MTLBlitCommandEncoder> b = [c blitCommandEncoder];
  [b copyFromTexture:tex sourceSlice:0 sourceLevel:0 sourceOrigin:MTLOriginMake(0, 0, 0) sourceSize:MTLSizeMake(W, H, 1)
             toBuffer:buf destinationOffset:0 destinationBytesPerRow:W * 4 destinationBytesPerImage:W * H * 4];
  [b endEncoding]; [c commit]; [c waitUntilCompleted];
  CGColorSpaceRef cs = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
  CGContextRef g = CGBitmapContextCreate(buf.contents, W, H, 8, W * 4, cs, kCGBitmapByteOrder32Little | kCGImageAlphaPremultipliedFirst);
  uint8_t *px = buf.contents, *line = malloc(W * 4);
  for (NSUInteger y = 0; y < H / 2; y++) { uint8_t *a = px + y * W * 4, *z = px + (H - 1 - y) * W * 4; memcpy(line, a, W * 4); memcpy(a, z, W * 4); memcpy(z, line, W * 4); }
  free(line);
  CGImageRef i = CGBitmapContextCreateImage(g);
  [UIImagePNGRepresentation([UIImage imageWithCGImage:i]) writeToFile:outFile([name stringByAppendingString:@"-ca.png"]) atomically:YES];
  CGImageRelease(i); CGContextRelease(g); CGColorSpaceRelease(cs);
  LOG("picture %s-ca.png, %.0f ms, status %ld\n", name.UTF8String, (CACurrentMediaTime() - t) * 1000, (long)c.status);
}

// The accessibility tree as the app itself answers it: elements where a container names them, else subviews.
static NSString *str(id o, SEL s) {
  if (![o respondsToSelector:s]) return nil;
  id v = ((id (*)(id, SEL))[o methodForSelector:s])(o, s);
  if ([v isKindOfClass:NSAttributedString.class]) v = [v string];
  return [v isKindOfClass:NSString.class] && [v length] ? v : nil;
}
static NSDictionary *node(id o, int depth, int *count) {
  if (!o || depth > 80 || ++*count > 20000) return nil;
  if ([o isKindOfClass:UIView.class] && ([(UIView *)o isHidden] || [(UIView *)o alpha] < 0.01)) return nil;
  if ([o accessibilityElementsHidden]) return nil;
  NSMutableDictionary *n = [NSMutableDictionary new]; BOOL leaf = [o isAccessibilityElement];
  n[@"class"] = @(object_getClassName(o)); n[@"element"] = @(leaf);
  n[@"label"] = str(o, @selector(accessibilityLabel)); n[@"value"] = str(o, @selector(accessibilityValue)); n[@"id"] = str(o, @selector(accessibilityIdentifier));
  if (leaf) n[@"traits"] = @([o accessibilityTraits]);
  CGRect f = [o accessibilityFrame]; if (!CGRectIsNull(f) && !CGRectIsInfinite(f)) n[@"frame"] = @[@(round(f.origin.x)), @(round(f.origin.y)), @(round(f.size.width)), @(round(f.size.height))];
  if (leaf) return n;
  NSArray *kids = [o accessibilityElements];
  if (!kids.count) { NSInteger c = [o accessibilityElementCount]; if (c != NSNotFound && c > 0) { NSMutableArray *a = [NSMutableArray new];
      for (NSInteger i = 0; i < c && i < 5000; i++) { id k = [o accessibilityElementAtIndex:i]; if (k) [a addObject:k]; } kids = a; } }
  if (!kids.count && [o isKindOfClass:UIView.class]) kids = [(UIView *)o subviews];
  NSMutableArray *a = [NSMutableArray new];
  for (id k in kids) { NSDictionary *c = node(k, depth + 1, count); if (c) [a addObject:c]; }
  if (a.count) n[@"children"] = a;
  return n;
}
static void leaves(NSDictionary *n, NSMutableArray *a) { if ([n[@"element"] boolValue]) [a addObject:n]; for (NSDictionary *c in n[@"children"]) leaves(c, a); }
static NSArray *tree(NSString *name) {
  double t = CACurrentMediaTime(); int count = 0; NSMutableArray *roots = [NSMutableArray new], *l = [NSMutableArray new];
  for (UIWindow *w in windows()) { NSDictionary *n = node(w, 0, &count); if (n) { [roots addObject:n]; leaves(n, l); } }
  if (name) {
    [[NSJSONSerialization dataWithJSONObject:roots options:NSJSONWritingPrettyPrinted error:nil] writeToFile:outFile([name stringByAppendingString:@".json"]) atomically:YES];
    LOG("tree %s: %d nodes, %lu elements, %.0f ms\n", name.UTF8String, count, (unsigned long)l.count, (CACurrentMediaTime() - t) * 1000);
  }
  return l;
}

static void at(double s, void (^b)(void)) { dispatch_after(dispatch_time(0, s * NSEC_PER_SEC), dispatch_get_main_queue(), b); }
static void swipe(CGPoint a, CGPoint b, int step, void (^then)(void)) { // 20 moves, then held still so nothing keeps gliding
  if (step > 45) { sendFinger(b, NO, 3); then(); return; }
  double k = MIN(step, 20) / 20.0; sendFinger(CGPointMake(a.x + (b.x - a.x) * k + (step > 20 ? step % 2 * 0.3 : 0), a.y + (b.y - a.y) * k), YES, step ? 4 : 3);
  at(0.016, ^{ swipe(a, b, step + 1, then); });
}
static void run(NSArray<NSString *> *steps, NSUInteger i) {
  if (i >= steps.count) { LOG("script done\n"); return; }
  NSString *s = [steps[i] stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceCharacterSet];
  NSRange sp = [s rangeOfString:@" "]; NSString *verb = sp.length ? [s substringToIndex:sp.location] : s, *arg = sp.length ? [s substringFromIndex:sp.location + 1] : @"";
  void (^next)(double) = ^(double d) { at(d, ^{ run(steps, i + 1); }); };
  double x, y, u, v;
  if ([verb isEqual:@"wait"]) next(arg.doubleValue);
  else if ([verb isEqual:@"pic"]) {
    if (getenv("DRIVE_ONLY")) { LOG("SNAP %s\n", arg.UTF8String); next(4); }
    else { layerPicture(arg); rendererPicture(arg); next(0.1); }
  } else if ([verb isEqual:@"tree"]) { tree(arg); next(0.1); }
  else if ([verb isEqual:@"tap"] && sscanf(arg.UTF8String, "%lf,%lf", &x, &y) == 2) { LOG("tap %g,%g\n", x, y); sendFinger(CGPointMake(x, y), YES, 3); at(0.08, ^{ sendFinger(CGPointMake(x, y), NO, 3); next(1); }); }
  else if ([verb isEqual:@"tapid"]) {
    for (NSDictionary *n in tree(nil)) if ([n[@"id"] isEqual:arg] || [n[@"label"] isEqual:arg]) {
      NSArray *f = n[@"frame"]; CGPoint p = CGPointMake([f[0] doubleValue] + [f[2] doubleValue] / 2, [f[1] doubleValue] + [f[3] doubleValue] / 2);
      LOG("tapid %s at %g,%g\n", arg.UTF8String, p.x, p.y); sendFinger(p, YES, 3); at(0.08, ^{ sendFinger(p, NO, 3); next(1.5); }); return; }
    LOG("tapid %s: not in the tree\n", arg.UTF8String); next(0);
  } else if ([verb isEqual:@"open"]) { // scrolls to the row whose label or id starts with TEXT, then taps it
    static int tries;
    for (NSDictionary *n in tree(nil)) if ([n[@"id"] isEqual:arg] || [n[@"label"] hasPrefix:arg]) {
      NSArray *f = n[@"frame"]; CGPoint p = CGPointMake([f[0] doubleValue] + [f[2] doubleValue] / 2, [f[1] doubleValue] + [f[3] doubleValue] / 2);
      if (p.y < 130 || p.y > 760) continue;
      LOG("open '%s' at %g,%g after %d swipes\n", arg.UTF8String, p.x, p.y, tries); tries = 0;
      sendFinger(p, YES, 3); at(0.08, ^{ sendFinger(p, NO, 3); next(2); }); return; }
    if (++tries > 9) { LOG("open '%s': not found\n", arg.UTF8String); tries = 0; next(0); return; }
    swipe(CGPointMake(200, 650), CGPointMake(200, 330), 0, ^{ at(1.2, ^{ run(steps, i); }); });
  } else if ([verb isEqual:@"swipe"] && sscanf(arg.UTF8String, "%lf,%lf,%lf,%lf", &x, &y, &u, &v) == 4) { LOG("swipe\n"); swipe(CGPointMake(x, y), CGPointMake(u, v), 0, ^{ next(1.5); }); }
  else if ([verb isEqual:@"type"]) { id r = [window() performSelector:@selector(firstResponder)]; LOG("type into %s\n", r ? object_getClassName(r) : "nothing"); if ([r respondsToSelector:@selector(insertText:)]) [r insertText:arg]; next(1); }
  else if ([verb isEqual:@"layers"]) { for (UIWindow *w in windows()) layerLines(w.layer, 0, NO, arg);
    for (UIWindow *w in windows()) w.layer.geometryFlipped = YES; LOG("-- windows flipped\n");
    for (UIWindow *w in windows()) layerLines(w.layer, 0, NO, arg); for (UIWindow *w in windows()) w.layer.geometryFlipped = NO; next(0); }
  else if ([verb isEqual:@"above"]) { // the views from the first one of a class up to its window, with their insets
    __block UIView *v; void (^__block find)(UIView *) = ^(UIView *x) { if ([x isKindOfClass:NSClassFromString(arg)]) v = v ?: x; for (UIView *k in x.subviews) if (!v) find(k); };
    find(window());
    for (; v; v = v.superview) { CGRect f = [v convertRect:v.bounds toView:nil]; UIEdgeInsets e = v.safeAreaInsets, m = v.layoutMargins;
      LOG("above %s %g,%g %gx%g safe %g,%g,%g,%g margins %g,%g,%g,%g\n", object_getClassName(v), f.origin.x, f.origin.y, f.size.width, f.size.height, e.top, e.left, e.bottom, e.right, m.top, m.left, m.bottom, m.right); }
    LOG("traits %s\n", [[[window().traitCollection description] stringByReplacingOccurrencesOfString:@"; " withString:@"\nT "] UTF8String]); next(0); }
  else if ([verb isEqual:@"quit"]) { LOG("script done\n"); _exit(0); }
  else if ([verb isEqual:@"mem"]) { task_vm_info_data_t m; mach_msg_type_number_t c = TASK_VM_INFO_COUNT; task_info(mach_task_self(), TASK_VM_INFO, (task_info_t)&m, &c); LOG("footprint %.0f MB\n", m.phys_footprint / 1048576.0); next(0); }
  else if ([verb isEqual:@"scene"]) { // the settings UIKit was given, to set against a simulator's
    id sc = UIApplication.sharedApplication.connectedScenes.anyObject;
    LOG("scene %s\n", [[[sc performSelector:sel_registerName("_effectiveSettings")] description] UTF8String]);
    LOG("corner %f\n", [[UIScreen.mainScreen valueForKey:@"_displayCornerRadius"] doubleValue]); next(0); }
  else { LOG("unknown step '%s'\n", s.UTF8String); next(0); }
}
void runScript(const char *script) { NSArray *steps = [@(script) componentsSeparatedByString:@";"]; at(1, ^{ run(steps, 0); }); }

// Accessibility is off until something asks for it. An automation client asks through a daemon; here the
// switches libAccessibility reads are answered directly (A11Y=1).
#define SWITCH(name) extern int name(void) __attribute__((weak_import)); static int on##name(void) { return getenv("A11Y") ? 1 : name(); } \
  __attribute__((used, section("__DATA,__interpose"))) static struct { const void *a, *b; } i##name = {(void *)on##name, (void *)name};
SWITCH(_AXSAutomationEnabled)
SWITCH(_AXSApplicationAccessibilityEnabled)
SWITCH(_AXSAccessibilityEnabled)
