// Put into the app: answers in the app's own process for the services a booted device runs. Each entry exists because UIKit
// stopped without it; the note beside it says what it stands for. names.h lists every private name used here.
#import <CoreFoundation/CoreFoundation.h>
#import <objc/message.h>
#import <Foundation/Foundation.h>
#import <UIKit/UIKit.h>
#import <dlfcn.h>
#import <mach/mach_time.h>
#import <objc/runtime.h>
#import "app.h"

// backboardd, com.apple.backboard.display.services: "is the display server up".
extern BOOL BKSDisplayServicesStart(void) __attribute__((weak_import));
static BOOL fake_BKSDisplayServicesStart(void) { return YES; }
INTERPOSE(fake_BKSDisplayServicesStart, BKSDisplayServicesStart)

// Private interfaces the fakes call. They are only looked up at run time.
@interface NSObject (Private)
+ (id)settings;
+ (id)specification;
+ (id)identityForIdentifier:(id)i;
+ (id)parametersForSpecification:(id)s;
- (id)_initWithWidth:(NSUInteger)w height:(NSUInteger)h scale:(NSUInteger)s refreshRate:(double)r gamut:(NSUInteger)g hdr:(NSUInteger)d;
- (id)_initWithType:(NSInteger)t
       UIKitMainLike:(BOOL)m
           displayID:(unsigned)d
      connectionType:(NSInteger)c
      connectionSeed:(unsigned)s
                 pid:(int)p
            external:(BOOL)e
    uniqueIdentifier:(id)u
              secure:(BOOL)x
     alwaysConnected:(BOOL)a
                root:(id)r;
- (id)_initWithType:(NSInteger)t
       UIKitMainLike:(BOOL)m
           displayID:(unsigned)d
      connectionType:(NSInteger)c
      connectionSeed:(unsigned)s
                 pid:(int)p
            external:(BOOL)e
    uniqueIdentifier:(id)u
              secure:(BOOL)x
                root:(id)r; // iOS 26
- (id)_initWithIdentity:(id)i
          hardwareIdentifier:(id)h
                        name:(id)n
                  deviceName:(id)dn
                        seed:(unsigned)sd
                  comparable:(BOOL)c
                        tags:(NSUInteger)t
                 currentMode:(id)m
               preferredMode:(id)p
                  otherModes:(id)o
            cloningSupported:(BOOL)cl
                 overscanned:(BOOL)ov
        overscanCompensation:(NSInteger)oc
           safeOverscanRatio:(CGSize)sr
                   pixelSize:(CGSize)ps
                nativeBounds:(CGRect)nb
                      bounds:(CGRect)b
                pixelDensity:(id)pd
                     latency:(double)l
    originatingConfiguration:(id)oc2
               validityCheck:(NSUInteger)v;
- (id)_initWithIdentity:(id)i
          hardwareIdentifier:(id)h
                        name:(id)n
                  deviceName:(id)dn
                        seed:(unsigned)sd
                  comparable:(BOOL)c
                        tags:(NSUInteger)t
                 currentMode:(id)m
               preferredMode:(id)p
                  otherModes:(id)o
            cloningSupported:(BOOL)cl
                 overscanned:(BOOL)ov
        overscanCompensation:(NSInteger)oc
           safeOverscanRatio:(CGSize)sr
                   pixelSize:(CGSize)ps
                nativeBounds:(CGRect)nb
                      bounds:(CGRect)b
                     latency:(double)l
    originatingConfiguration:(id)oc2
               validityCheck:(NSUInteger)v; // iOS 26
- (id)initWithDisplayConfiguration:(id)c;
- (void)setSettings:(id)s;
- (void)setFrame:(CGRect)f;
- (void)setForeground:(BOOL)f;
- (void)setDisplayConfiguration:(id)d;
- (void)setInterfaceOrientation:(NSInteger)o;
- (void)setDeviceOrientation:(NSInteger)o;
- (void)setSafeAreaInsetsPortrait:(UIEdgeInsets)i;
- (void)setStatusBarHeight:(double)h;
- (void)setHomeAffordanceOverlayAllowance:(double)a;
- (void)setPeripheryInsets:(UIEdgeInsets)i;
- (void)setCornerRadiusConfiguration:(id)c;
- (void)setUserInterfaceStyle:(NSInteger)s;
- (void)setDeactivationReasons:(NSUInteger)r;
- (void)setLevel:(double)l;
+ (id)_workspaceCallOutQueue;
+ (id)pseudoTokenWithIdentifier:(id)i;
+ (id)processHandle;
- (id)_workspace;
+ (id)localContextWithOptions:(id)o;
- (id)_initWithUpdater:(id)u identityToken:(id)t identity:(id)i parameters:(id)p hostHandle:(id)h;
- (void)workspace:(id)w didCreateScene:(id)s withTransitionContext:(id)c completion:(void (^)(id))b;
@end

static id display(void) {
  static id cfg;
  static dispatch_once_t once;
  dispatch_once(&once, ^{
    id mode = [[NSClassFromString(@"FBSDisplayMode") alloc] _initWithWidth:1206 height:2622 scale:3 refreshRate:60 gamut:0 hdr:0];
    // iOS 27 added one argument to each of the two initializers below.
    BOOL ios27 = [NSClassFromString(@"FBSDisplayIdentity")
        instancesRespondToSelector:@selector
        (_initWithType:UIKitMainLike:displayID:connectionType:connectionSeed:pid:external:uniqueIdentifier:secure:alwaysConnected:root:)];
    id ident = [NSClassFromString(@"FBSDisplayIdentity") alloc];
    ident = ios27 ? [ident _initWithType:0
                           UIKitMainLike:YES
                               displayID:1
                          connectionType:0
                          connectionSeed:0
                                     pid:0
                                external:NO
                        uniqueIdentifier:nil
                                  secure:NO
                         alwaysConnected:YES
                                    root:nil]
                  : [ident _initWithType:0
                           UIKitMainLike:YES
                               displayID:1
                          connectionType:0
                          connectionSeed:0
                                     pid:0
                                external:NO
                        uniqueIdentifier:nil
                                  secure:NO
                                    root:nil];
    CGRect px = CGRectMake(0, 0, 1206, 2622);
    id c = [NSClassFromString(@"FBSDisplayConfiguration") alloc];
    cfg = ios27 ? [c _initWithIdentity:ident
                            hardwareIdentifier:nil
                                          name:@"LCD"
                                    deviceName:@"primary"
                                          seed:1
                                    comparable:YES
                                          tags:0
                                   currentMode:mode
                                 preferredMode:mode
                                    otherModes:nil
                              cloningSupported:YES
                                   overscanned:NO
                          overscanCompensation:0
                             safeOverscanRatio:CGSizeMake(1, 1)
                                     pixelSize:px.size
                                  nativeBounds:px
                                        bounds:CGRectMake(0, 0, 402, 874)
                                  pixelDensity:nil
                                       latency:0
                      originatingConfiguration:nil
                                 validityCheck:0]
                : [c _initWithIdentity:ident
                            hardwareIdentifier:nil
                                          name:@"LCD"
                                    deviceName:@"primary"
                                          seed:1
                                    comparable:YES
                                          tags:0
                                   currentMode:mode
                                 preferredMode:mode
                                    otherModes:nil
                              cloningSupported:YES
                                   overscanned:NO
                          overscanCompensation:0
                             safeOverscanRatio:CGSizeMake(1, 1)
                                     pixelSize:px.size
                                  nativeBounds:px
                                        bounds:CGRectMake(0, 0, 402, 874)
                                       latency:0
                      originatingConfiguration:nil
                                 validityCheck:0];
  });
  return cfg;
}

// backboardd's render server, com.apple.CARenderServer: the display UIScreen describes.
static id fake_initialDisplayContext(id self, SEL _cmd) {
  static id c;
  if (!c) {
    // With the runtime's own edges for this device model. A tab bar reads from here, not from the scene, how far it may
    // sink into the home bar's space; without them it sits 13 points too high.
    id edges = ((id (*)(id, SEL, BOOL))objc_msgSend)(NSClassFromString(@"UISApplicationSupportDisplayEdgeInfo"),
                                                     sel_registerName("defaultDisplayEdgeInfoForceInsets:"), YES);
    c = ((id (*)(id, SEL, id, id))objc_msgSend)([NSClassFromString(@"UISDisplayContext") alloc],
                                                sel_registerName("initWithDisplayConfiguration:displayEdgeInfo:"), display(), edges);
  }
  return c;
}

// SpringBoard's half of the app's scene, com.apple.frontboard.workspace: the object the app's scene
// reports to (FrontBoardServices' FBSSceneUpdater protocol). It logs and agrees.
@interface HostUpdater : NSObject
@end
@implementation HostUpdater
- (id)callOutQueue {
  return [NSClassFromString(@"UIApplication") _workspaceCallOutQueue];
}
- (id)hostProcess {
  return [NSClassFromString(@"BSProcessHandle") processHandle];
}
- (BOOL)canHaveAgent {
  return YES;
}
- (void)scene:(id)s sendMessage:(id)m withResponse:(void (^)(id))r {
}
- (void)scene:(id)s didReceiveActions:(id)a forExtension:(Class)e {
}
- (void)scene:(id)s didUpdateClientSettings:(id)c withDiff:(id)d transitionContext:(id)t {
}
- (void)scene:(id)s invalidateWithTransitionContext:(id)t {
}
- (void)scene:(id)s sendInvocation:(id)i {
}
- (void)sendBatchedMessages {
}
@end
static id gScene;
static void (*finishLaunching)(id, SEL);
static void fake_launch(UIApplication *app, SEL _cmd) {
  finishLaunching(app, _cmd); // UIKit's own: didFinishLaunching, and the event queue's run loop source
  id spec = [NSClassFromString(@"UIApplicationSceneSpecification") specification];
  id set = [NSClassFromString(@"UIMutableApplicationSceneSettings") settings];
  [set setDisplayConfiguration:display()];
  [set setFrame:CGRectMake(0, 0, 402, 874)];
  [set setForeground:YES];
  [set setInterfaceOrientation:1];
  [set setDeviceOrientation:1];
  [set setStatusBarHeight:54];
  [set setUserInterfaceStyle:1];
  [set setSafeAreaInsetsPortrait:UIEdgeInsetsMake(62, 0, 34, 0)];
  [set setHomeAffordanceOverlayAllowance:21]; // how far the tab bar may sink into the home bar's space
  [set setPeripheryInsets:UIEdgeInsetsMake(152.0 / 3, 0, 0, 0)];
  [set setCornerRadiusConfiguration:((id (*)(id, SEL, double, double, double, double))objc_msgSend)(
                                        [objc_getClass("BSCornerRadiusConfiguration") alloc],
                                        sel_registerName("initWithTopLeft:bottomLeft:bottomRight:topRight:"), 62, 62, 62, 62)];
  [set setLevel:1];
  [set setDeactivationReasons:0];
  id par = [NSClassFromString(@"FBSMutableSceneParameters") parametersForSpecification:spec];
  [par setSettings:set];
  gScene = [[NSClassFromString(@"FBSScene") alloc]
      _initWithUpdater:[HostUpdater new]
         identityToken:[NSClassFromString(@"FBSSceneIdentityToken") pseudoTokenWithIdentifier:@"host-scene"]
              identity:[NSClassFromString(@"FBSSceneIdentity") identityForIdentifier:@"host-scene"]
            parameters:par
            hostHandle:[NSClassFromString(@"BSProcessHandle") processHandle]];
  [(id)app workspace:[(id)app _workspace]
             didCreateScene:gScene
      withTransitionContext:[NSClassFromString(@"UIApplicationSceneTransitionContext") new]
                 completion:^(id r){
                 }];
  startSteps();
}

// backboardd again, com.apple.CARenderServer: the context a window draws into. A local one keeps the
// layer tree in this process and shows it nowhere.
static id fake_remoteContext(id cls, SEL _cmd, NSDictionary *o) {
  id c = [NSClassFromString(@"CAContext") localContextWithOptions:o];
  return c;
}

// backboardd's event routing (BackBoardServices' singletons, com.apple.backboard.hid.services and
// others): a stand-in per class that takes any call the real class has. An object answer is another
// stand-in (an assertion the caller invalidates later), anything else is zero.
@interface HostStub : NSObject {
@public
  Class real;
}
@end
@implementation HostStub
- (BOOL)respondsToSelector:(SEL)s {
  return YES;
}
- (BOOL)conformsToProtocol:(Protocol *)p {
  return YES;
}
- (NSMethodSignature *)methodSignatureForSelector:(SEL)s {
  return [super methodSignatureForSelector:s] ?: [real instanceMethodSignatureForSelector:s] ?: [NSMethodSignature signatureWithObjCTypes:"v@:"];
}
- (void)forwardInvocation:(NSInvocation *)i {
  static NSMutableSet *seen;
  if (!seen) seen = [NSMutableSet new];
  NSString *k = [NSString stringWithFormat:@"-[%s %s]", real ? class_getName(real) : "answer", sel_getName(i.selector)];
  @synchronized(seen) {
    if (![seen containsObject:k]) {
      [seen addObject:k];
    }
  }
  if (i.methodSignature.methodReturnLength) {
    char zero[256] = {0};
    if (i.methodSignature.methodReturnType[0] == '@') {
      static NSMutableArray *kept;
      if (!kept) kept = [NSMutableArray new];
      HostStub *a = [HostStub new];
      @synchronized(kept) {
        [kept addObject:a];
      }
      [i setReturnValue:&a];
    } else if (i.methodSignature.methodReturnLength <= sizeof zero) [i setReturnValue:zero];
  }
}
@end
// The display itself. UIKit's update scheduler times its frames from it: without one, every frame is due at once and
// it spins.
@interface HostDisplay : HostStub
@end
@implementation HostDisplay
- (BOOL)isKindOfClass:(Class)c {
  return c == real || [super isKindOfClass:c];
}
- (void)addObserver:(NSObject *)o forKeyPath:(NSString *)k options:(NSKeyValueObservingOptions)n context:(void *)c {
} // UIScreen watches it; it never changes
- (void)removeObserver:(NSObject *)o forKeyPath:(NSString *)k context:(void *)c {
}
- (void)removeObserver:(NSObject *)o forKeyPath:(NSString *)k {
}
- (unsigned)displayId {
  return 1;
}
- (double)heartbeatRate {
  return 1.0 / 60;
}
- (double)refreshRate {
  return 1.0 / 60;
}
- (double)hardwareRefreshRate {
  return 1.0 / 60;
}
- (long)minimumFrameDuration {
  return 1;
}
- (NSString *)name {
  return @"LCD";
}
- (NSString *)deviceName {
  return @"primary";
}
- (NSString *)uniqueId {
  return @"host";
}
@end
static id hostDisplay(void) {
  static HostDisplay *d;
  if (!d) {
    d = [HostDisplay new];
    d->real = objc_getClass("CADisplay");
  }
  return d;
}

// The render server's display ticks: one 60 Hz timer in this process instead. As in Core Animation, UIKit's update
// cycle hears of a frame first (its will-fire handler gets the frame's start and deadline) and may keep the ticks
// for later, when it asks for them with dispatchDeferredDisplayLinks.
@interface HostLink : HostStub {
@public
  id target;
  SEL sel;
  BOOL paused, live, own;
  double last;
  NSTimer *timer;
}
@end
static NSMutableArray<HostLink *> *links;
static BOOL (^willFire)(const void *info);
static double frameTime;
static void tickAll(void) {
  for (HostLink *l in [links copy])
    if (l->live && !l->own && !l->paused && l->target && l->last != frameTime) {
      l->last = frameTime;
      id t = l->target;
      ((void (*)(id, SEL, id))[t methodForSelector:l->sel])(t, l->sel, l);
    }
}
static void frame(void) {
  BOOL any = NO;
  for (HostLink *l in links) any |= l->live && !l->own && !l->paused;
  if (!any) return;
  mach_timebase_info_data_t tb;
  mach_timebase_info(&tb);
  frameTime = CACurrentMediaTime();
  struct {
    uint64_t start, deadline;
    uint32_t display;
  } info = {mach_absolute_time(), 0, 1};
  info.deadline = info.start + (uint64_t)(1e9 / 60) * tb.denom / tb.numer;
  if (!willFire || willFire(&info)) tickAll(); // NO: UIKit asks for the ticks inside its own update
}
@implementation HostLink
- (BOOL)isKindOfClass:(Class)c {
  return c == CADisplayLink.class || [super isKindOfClass:c];
}
- (void)addToRunLoop:(NSRunLoop *)r forMode:(NSRunLoopMode)m {
  live = YES;
  if (r.getCFRunLoop != CFRunLoopGetMain()) { // UIKit's in-process animations tick on their own thread
    own = YES;
    __unsafe_unretained HostLink *me = self;
    if (!timer)
      timer = [NSTimer timerWithTimeInterval:1.0 / 60
                                     repeats:YES
                                       block:^(NSTimer *x) {
                                         HostLink *l = me;
                                         id t = l->target;
                                         if (!t || l->paused) return;
                                         l->last = CACurrentMediaTime();
                                         ((void (*)(id, SEL, id))[t methodForSelector:l->sel])(t, l->sel, l);
                                       }];
    [r addTimer:timer forMode:m];
    return;
  }
  static NSTimer *t;
  if (t) return;
  t = [NSTimer timerWithTimeInterval:1.0 / 60
                             repeats:YES
                               block:^(NSTimer *x) {
                                 frame();
                               }];
  [NSRunLoop.mainRunLoop addTimer:t forMode:NSRunLoopCommonModes];
}
- (void)removeFromRunLoop:(NSRunLoop *)r forMode:(NSRunLoopMode)m {
  live = NO;
  [timer invalidate];
  timer = nil;
}
- (void)invalidate {
  live = NO;
  [timer invalidate];
  timer = nil;
  target = nil;
  [links removeObject:self];
}
- (void)setPaused:(BOOL)p {
  paused = p;
}
- (BOOL)isPaused {
  return paused;
}
- (double)timestamp {
  return last;
}
- (double)duration {
  return 1.0 / 60;
}
- (double)targetTimestamp {
  return last + 1.0 / 60;
}
- (double)maximumRefreshRate {
  return 60;
}
- (id)display {
  return hostDisplay();
} // SwiftUI makes its next link from it
@end
static void fake_setWillFire(id c, SEL _cmd, id block) { willFire = [block copy]; }
static void fake_deferred(id c, SEL _cmd) { tickAll(); }
static void fake_deferred1(id c, SEL _cmd, uint64_t which) { tickAll(); }
static id newLink(id target, SEL sel) {
  HostLink *l = [HostLink new];
  l->real = CADisplayLink.class;
  l->target = target;
  l->sel = sel;
  if (!links) links = [NSMutableArray new];
  [links addObject:l];
  return l;
}
static id fake_link(id c, SEL _cmd, id target, SEL sel) { return newLink(target, sel); }
static id fake_displayLink(id c, SEL _cmd, id display, id target, SEL sel) { return newLink(target, sel); }
static void swapClass(const char *c, const char *s, IMP f) {
  Method m = class_getClassMethod(objc_getClass(c), sel_registerName(s));
  if (m) method_setImplementation(m, f);
}
static void stubSharedOf(Class c) {
  unsigned k;
  Method *m = class_copyMethodList(object_getClass(c), &k);
  for (unsigned q = 0; q < k; q++) {
    const char *s = sel_getName(method_getName(m[q]));
    if (strncmp(s, "shared", 6) || strchr(s, ':') || method_getTypeEncoding(m[q])[0] != '@') continue;
    HostStub *one = [HostStub new];
    one->real = c;
    method_setImplementation(m[q], imp_implementationWithBlock(^id(id self) {
                               return one;
                             }));
  }
  free(m);
}
// Every shared object of the library `c` is in, for classes named `prefix`…. By their names there: a list of all classes would
// have the runtime set each of them up, which costs the app 9 MB, and asking every library for its names takes 3 s.
static void stubSingletons(const char *prefix, Class c) {
  unsigned n = 0;
  const char *image = class_getImageName(c), **names = image ? objc_copyClassNamesForImage(image, &n) : NULL;
  for (unsigned j = 0; j < n; j++)
    if (!strncmp(names[j], prefix, strlen(prefix)) && (c = objc_getClass(names[j]))) stubSharedOf(c);
  free(names);
}

static void swap(const char *c, const char *s, IMP f) {
  Method m = class_getInstanceMethod(objc_getClass(c), sel_registerName(s));
  if (m) method_setImplementation(m, f);
}
__attribute__((constructor)) static void install(void) {
  if (!namesPresent()) return;
  answerUnavailable();
  stubSingletons("BKS", objc_getClass("BKSHIDEventDeliveryManager"));
  Class workspace = objc_getClass("BKSWorkspace"); // the one in another library
  if (workspace) stubSharedOf(workspace);
  swap("_UIScreenInitialDisplayConfigurationLoader", "initialDisplayContext", (IMP)fake_initialDisplayContext);
  Method m = class_getClassMethod(objc_getClass("CAContext"), sel_registerName("remoteContextWithOptions:"));
  method_setImplementation(m, (IMP)fake_remoteContext);
  // Core Animation waits 5 s for the render server to name its displays. iOS 26 stops an app with accessibility on if there is none.
  method_setImplementation(class_getClassMethod(objc_getClass("CADisplay"), sel_registerName("displays")),
                           imp_implementationWithBlock(^id(id c) {
                             return @[ hostDisplay() ];
                           }));
  method_setImplementation(class_getClassMethod(objc_getClass("CADisplay"), sel_registerName("mainDisplay")),
                           imp_implementationWithBlock(^id(id c) {
                             return hostDisplay();
                           }));
  // Whoever builds a configuration from that display gets the one above. An initializer returns a reference the caller owns.
  BOOL ios27 = [NSClassFromString(@"FBSDisplayConfiguration")
      instancesRespondToSelector:sel_registerName("_initWithImmutableDisplay:originalDisplay:isMainDisplay:assertIfInvalid:")];
  swap("FBSDisplayConfiguration",
       ios27 ? "_initWithImmutableDisplay:originalDisplay:isMainDisplay:assertIfInvalid:"
             : "_initWithImmutableDisplay:originalDisplay:assertIfInvalid:",
       imp_implementationWithBlock(^void *(void *me) {
         return (void *)CFBridgingRetain(display());
       }));
  { // asks the display hardware for a frame rate: every method answers nothing
    unsigned n = 0;
    Class c = objc_getClass("CADynamicFrameRateSource");
    Method *m = class_copyMethodList(c, &n);
    for (unsigned i = 0; i < n; i++)
      if (strcmp(sel_getName(method_getName(m[i])), "dealloc") && method_getName(m[i]) != @selector(initWithDisplay:))
        method_setImplementation(m[i], imp_implementationWithBlock(^uint64_t(id me) {
                                   return 0;
                                 }));
    free(m);
  }
  swap("FBSDisplayConfiguration", "CADisplay", imp_implementationWithBlock(^id(id c) {
         return hostDisplay();
       }));
  swapClass("CADisplayLink", "displayLinkWithTarget:selector:", (IMP)fake_link);
  swapClass("CADisplayLink", "setWillFireHandler:", (IMP)fake_setWillFire);
  swapClass("CADisplayLink", "dispatchDeferredDisplayLinks", (IMP)fake_deferred);
  swapClass("CADisplayLink", "dispatchDeferredDisplayLink:", (IMP)fake_deferred1);
  swapClass("CADisplayLink", "dispatchDeferredDisplayLinksWithDisplayId:", (IMP)fake_deferred1);
  swapClass("CADisplayLink", "displayLinkWithDisplay:target:selector:", (IMP)fake_displayLink);
  // assistantd is absent, and UIKit asks again each time it is told so: say it once less than forever.
  void *as = dlopen("/System/Library/PrivateFrameworks/AssistantServices.framework/AssistantServices", RTLD_NOW);
  if (as)
    swap("AFDictationConnection", "_tellSpeechDelegateAvailabilityChanged",
         imp_implementationWithBlock(^(id c){
         }));
  finishLaunching = (void (*)(id, SEL))method_getImplementation(
      class_getInstanceMethod(UIApplication.class, sel_registerName("_compellApplicationLaunchToCompleteUnconditionally")));
  swap("UIApplication", "_compellApplicationLaunchToCompleteUnconditionally", (IMP)fake_launch);
}
