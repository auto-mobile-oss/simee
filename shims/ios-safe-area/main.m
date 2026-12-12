// A full-screen app that writes what iOS reports about its display each time its layout changes:
// the interface orientation, the root view's size and safeAreaInsets, and UIScreen's
// _exclusionArea (the sensor housing the system keeps out), as one JSON line appended to
// Documents/safe-area.jsonl in its data container. Read by scripts/ios-safe-areas.sh (#1511).
#import <UIKit/UIKit.h>

static NSString *OrientationName(UIInterfaceOrientation o) {
    switch (o) {
    case UIInterfaceOrientationPortrait: return @"portrait";
    case UIInterfaceOrientationPortraitUpsideDown: return @"portrait-upside-down";
    // UIKit names an interface orientation by where the home button would be; simee and the
    // device name it by how the device is turned: the device's landscape-left is the
    // interface's landscape-right.
    case UIInterfaceOrientationLandscapeLeft: return @"landscape-right";
    case UIInterfaceOrientationLandscapeRight: return @"landscape-left";
    default: return @"unknown";
    }
}

@interface ProbeViewController : UIViewController
@property(nonatomic, copy) NSString *last;
@end

@implementation ProbeViewController
- (void)viewDidLoad {
    [super viewDidLoad];
    self.view.backgroundColor = UIColor.systemTealColor;
    [NSTimer scheduledTimerWithTimeInterval:0.5 repeats:YES block:^(NSTimer *t) { [self report]; }];
}

- (void)viewSafeAreaInsetsDidChange {
    [super viewSafeAreaInsetsDidChange];
    [self report];
}

- (void)report {
    UIWindowScene *scene = self.view.window.windowScene;
    if (!scene) return;
    UIEdgeInsets i = self.view.safeAreaInsets;
    CGSize size = self.view.bounds.size;
    NSString *cutout = @"null";
    @try {
        id area = [scene.screen valueForKey:@"_exclusionArea"];
        if (area) {
            CGRect r = [[area valueForKey:@"rect"] CGRectValue];
            cutout = [NSString stringWithFormat:@"[%.3f,%.3f,%.3f,%.3f]", r.origin.x, r.origin.y, r.size.width, r.size.height];
        }
    } @catch (NSException *e) {
        cutout = @"\"unavailable\"";
    }
    NSString *line = [NSString stringWithFormat:
        @"{\"orientation\":\"%@\",\"interface\":%ld,\"size\":[%.3f,%.3f],\"scale\":%.1f,\"insets\":{\"top\":%.3f,\"left\":%.3f,\"bottom\":%.3f,\"right\":%.3f},\"cutout\":%@,\"os\":\"%@\",\"model\":\"%@\"}\n",
        OrientationName(scene.interfaceOrientation), (long)scene.interfaceOrientation, size.width, size.height, scene.screen.scale, i.top, i.left,
        i.bottom, i.right, cutout, UIDevice.currentDevice.systemVersion,
        NSProcessInfo.processInfo.environment[@"SIMULATOR_MODEL_IDENTIFIER"] ?: @""];
    if ([line isEqualToString:self.last]) return;
    self.last = line;
    NSURL *docs = [NSFileManager.defaultManager URLsForDirectory:NSDocumentDirectory inDomains:NSUserDomainMask].firstObject;
    NSString *path = [docs URLByAppendingPathComponent:@"safe-area.jsonl"].path;
    if (![NSFileManager.defaultManager fileExistsAtPath:path]) {
        [NSFileManager.defaultManager createFileAtPath:path contents:nil attributes:nil];
    }
    NSFileHandle *h = [NSFileHandle fileHandleForWritingAtPath:path];
    [h seekToEndOfFile];
    [h writeData:[line dataUsingEncoding:NSUTF8StringEncoding]];
    [h closeFile];
}

- (UIInterfaceOrientationMask)supportedInterfaceOrientations {
    return UIInterfaceOrientationMaskAll;
}

- (BOOL)prefersStatusBarHidden {
    return NO;
}
@end

@interface ProbeSceneDelegate : UIResponder <UIWindowSceneDelegate>
@property(strong, nonatomic) UIWindow *window;
@end

@implementation ProbeSceneDelegate
- (void)scene:(UIScene *)scene willConnectToSession:(UISceneSession *)session options:(UISceneConnectionOptions *)options {
    self.window = [[UIWindow alloc] initWithWindowScene:(UIWindowScene *)scene];
    self.window.rootViewController = [ProbeViewController new];
    [self.window makeKeyAndVisible];
}
@end

@interface ProbeAppDelegate : UIResponder <UIApplicationDelegate>
@end

@implementation ProbeAppDelegate
@end

int main(int argc, char *argv[]) {
    @autoreleasepool {
        return UIApplicationMain(argc, argv, nil, NSStringFromClass([ProbeAppDelegate class]));
    }
}
