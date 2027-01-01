// simee's in-device notification authorization tool (#2470): answers an app's notification prompt
// before the app asks, denies it, or takes the answer back, as Settings changes one.
//
// SpringBoard's BulletinBoard server holds each app's settings (a BBSectionInfo) in memory and writes
// them to Library/BulletinBoard/VersionedSectionInfo.plist; that it reads the file only when it starts is
// inferred, not tested. So this tool asks the server, through BulletinBoard's BBSettingsGateway (what
// Settings uses): the change is in force at once, the server writes its own file, and no other app's section is touched.
//
// Usage: notifytool grant|deny|reset <bundle id>
//
//   grant  authorized, with everything the app asked for on (all of alert, badge and sound for one that
//          hasn't asked yet) and shown as banners, as a tap on Allow leaves it. One that is authorized
//          already keeps its settings.
//   deny   denied; the settings stay, without effect.
//   reset  not determined, with nothing asked for: the app's next request prompts. An app the server
//          knows nothing about is left that way.
//
// Prints "ok" once the server has taken the change, "unavailable: <why>" when this runtime lacks a
// class or method (each is looked up and checked first), and "failed: <why>" otherwise.
//
// The server serves the gateway only to a client with the com.apple.bulletinboard.settings
// entitlement; simee links it into __TEXT,__entitlements, where the simulator reads a program's
// entitlements.
#import <Foundation/Foundation.h>
#import <dlfcn.h>
#import <objc/message.h>
#import <objc/runtime.h>

static const char *BULLETIN_BOARD = "/System/Library/PrivateFrameworks/BulletinBoard.framework/BulletinBoard";

// BBSectionInfoSettings' authorizationStatus.
enum { NOT_DETERMINED = 0, DENIED = 1, AUTHORIZED = 2 };
// pushSettings: badge 1, sound 2 and alert 4 are what the app asked for, the same shifted by three what is on.
enum { ASKED = 7, ON_SHIFT = 3, EVERYTHING = 63 };
// alertType; lockScreenSetting and notificationCenterSetting.
enum { BANNER = 1, ENABLED = 2 };

static const int64_t ANSWER_TIMEOUT_NS = 10 * NSEC_PER_SEC;

static int unavailable(const char *what) {
    printf("unavailable: this runtime's BulletinBoard has no %s\n", what);
    return 1;
}

static long number(id settings, NSString *key) {
    return [[settings valueForKey:key] longValue];
}

int main(int argc, char **argv) {
    @autoreleasepool {
        NSString *action = argc == 3 ? @(argv[1]) : nil;
        if (![@[ @"grant", @"deny", @"reset" ] containsObject:action ?: @""]) {
            fprintf(stderr, "usage: notifytool grant|deny|reset <bundle id>\n");
            return 2;
        }
        NSString *bundle = @(argv[2]);
        if (!dlopen(BULLETIN_BOARD, RTLD_NOW)) {
            printf("unavailable: this runtime has no BulletinBoard framework\n");
            return 1;
        }
        Class gatewayClass = objc_getClass("BBSettingsGateway");
        Class sectionClass = objc_getClass("BBSectionInfo");
        Class settingsClass = objc_getClass("BBSectionInfoSettings");
        if (!gatewayClass || !sectionClass || !settingsClass) {
            return unavailable("BBSettingsGateway, BBSectionInfo or BBSectionInfoSettings");
        }
        SEL get = sel_registerName("sectionInfoForSectionID:");
        SEL set = sel_registerName("setSectionInfo:forSectionID:withCompletion:");
        SEL make = sel_registerName("defaultSectionInfoForType:");
        for (NSString *name in @[ NSStringFromSelector(get), NSStringFromSelector(set) ]) {
            if (![gatewayClass instancesRespondToSelector:NSSelectorFromString(name)]) {
                return unavailable([@"BBSettingsGateway " stringByAppendingString:name].UTF8String);
            }
        }
        if (![sectionClass respondsToSelector:make]) {
            return unavailable("BBSectionInfo defaultSectionInfoForType:");
        }
        for (NSString *name in @[ @"sectionInfoSettings", @"setSectionID:" ]) {
            if (![sectionClass instancesRespondToSelector:NSSelectorFromString(name)]) {
                return unavailable([@"BBSectionInfo " stringByAppendingString:name].UTF8String);
            }
        }
        for (NSString *name in @[
                 @"authorizationStatus", @"setAuthorizationStatus:", @"pushSettings", @"setPushSettings:", @"setAlertType:",
                 @"setLockScreenSetting:", @"setNotificationCenterSetting:"
             ]) {
            if (![settingsClass instancesRespondToSelector:NSSelectorFromString(name)]) {
                return unavailable([@"BBSectionInfoSettings " stringByAppendingString:name].UTF8String);
            }
        }

        id gateway = [gatewayClass new];
        id section = ((id(*)(id, SEL, id))objc_msgSend)(gateway, get, bundle);
        BOOL known = section != nil;
        if (!known) {
            if ([action isEqual:@"reset"]) {
                printf("ok\n");
                return 0;
            }
            // Type 0: an app's.
            section = ((id(*)(id, SEL, NSInteger))objc_msgSend)(sectionClass, make, 0);
            [section setValue:bundle forKey:@"sectionID"];
        }
        id settings = [section valueForKey:@"sectionInfoSettings"];
        if (!settings) {
            printf("failed: `%s` has no settings of its own to change\n", argv[2]);
            return 1;
        }
        if (!known) {
            [settings setValue:@(EVERYTHING) forKey:@"pushSettings"];
        }
        if ([action isEqual:@"deny"]) {
            [settings setValue:@(DENIED) forKey:@"authorizationStatus"];
        } else if ([action isEqual:@"grant"]) {
            if (known && number(settings, @"authorizationStatus") == AUTHORIZED) {
                printf("ok\n");
                return 0;
            }
            long asked = number(settings, @"pushSettings") & ASKED;
            [settings setValue:@(asked ? asked | asked << ON_SHIFT : EVERYTHING) forKey:@"pushSettings"];
            [settings setValue:@(AUTHORIZED) forKey:@"authorizationStatus"];
        } else {
            [settings setValue:@0 forKey:@"pushSettings"];
            [settings setValue:@(NOT_DETERMINED) forKey:@"authorizationStatus"];
        }
        if (![action isEqual:@"deny"] || !known) {
            [settings setValue:@(BANNER) forKey:@"alertType"];
            [settings setValue:@(ENABLED) forKey:@"lockScreenSetting"];
            [settings setValue:@(ENABLED) forKey:@"notificationCenterSetting"];
        }

        dispatch_semaphore_t taken = dispatch_semaphore_create(0);
        // Whatever the completion is given isn't read: its type is private.
        void (^done)(void) = ^{
            dispatch_semaphore_signal(taken);
        };
        ((void (*)(id, SEL, id, id, id))objc_msgSend)(gateway, set, section, bundle, done);
        if (dispatch_semaphore_wait(taken, dispatch_time(DISPATCH_TIME_NOW, ANSWER_TIMEOUT_NS)) != 0) {
            printf("failed: SpringBoard didn't take the change within 10 s\n");
            return 1;
        }
        printf("ok\n");
        return 0;
    }
}
