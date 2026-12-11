// simee's in-device Siri tool (#2486): starts a Siri request with typed text, the way XCTest's
// XCUISiriService.activate(voiceRecognitionText:) does. XCTest asks testmanagerd, whose
// XCTDSiriInterface sends AssistantServices' -[AFSettingsConnection startUIRequestWithText:] to
// assistantd; this tool sends the same message itself. Siri opens over the screen and answers the
// text as if it had been spoken.
//
// Usage: siritool ask <text>
//
// Prints "ok" once assistantd has the request (the connection's barrier), not when Siri's answer
// is on screen. Prints "off: ..." when Siri is turned off on the device (assistantd ignores a
// request then, and testmanagerd refuses one), and "unavailable: ..." when this runtime has no such
// class or method (each is looked up and checked first). assistantd serves the settings connection
// only to clients with the com.apple.assistant.settings (or com.apple.assistant.client)
// entitlement; simee links it into __TEXT,__entitlements, where the simulator reads a program's
// entitlements. Without it assistantd drops the connection and nothing opens.
#import <Foundation/Foundation.h>
#import <dlfcn.h>
#import <objc/message.h>
#import <objc/runtime.h>

static const char *ASSISTANT_SERVICES = "/System/Library/PrivateFrameworks/AssistantServices.framework/AssistantServices";

int main(int argc, char **argv) {
    @autoreleasepool {
        if (argc != 3 || strcmp(argv[1], "ask") != 0) {
            fprintf(stderr, "usage: siritool ask <text>\n");
            return 2;
        }
        if (!dlopen(ASSISTANT_SERVICES, RTLD_NOW)) {
            printf("unavailable: this runtime has no AssistantServices framework\n");
            return 0;
        }
        Class prefsClass = NSClassFromString(@"AFPreferences");
        SEL shared = sel_registerName("sharedPreferences");
        SEL enabled = sel_registerName("assistantIsEnabled");
        if (!prefsClass || ![prefsClass respondsToSelector:shared]) {
            printf("unavailable: this runtime has no AFPreferences.sharedPreferences\n");
            return 0;
        }
        id prefs = ((id(*)(id, SEL))objc_msgSend)(prefsClass, shared);
        if (![prefs respondsToSelector:enabled]) {
            printf("unavailable: this runtime's AFPreferences has no assistantIsEnabled\n");
            return 0;
        }
        if (!((BOOL(*)(id, SEL))objc_msgSend)(prefs, enabled)) {
            printf("off: Siri is turned off on this device; turn it on in Settings > Apple Intelligence & Siri (or Siri)\n");
            return 0;
        }
        Class connectionClass = NSClassFromString(@"AFSettingsConnection");
        SEL start = sel_registerName("startUIRequestWithText:");
        SEL barrier = sel_registerName("barrier");
        if (!connectionClass || ![connectionClass instancesRespondToSelector:start]) {
            printf("unavailable: this runtime has no -[AFSettingsConnection startUIRequestWithText:]\n");
            return 0;
        }
        id connection = [[connectionClass alloc] init];
        NSString *text = [NSString stringWithUTF8String:argv[2]];
        if (!connection || !text) {
            printf("unavailable: AFSettingsConnection didn't start\n");
            return 0;
        }
        ((void (*)(id, SEL, id))objc_msgSend)(connection, start, text);
        // The request is sent asynchronously: wait until assistantd has it before exiting, which
        // would otherwise drop it with the connection.
        if ([connection respondsToSelector:barrier]) {
            ((void (*)(id, SEL))objc_msgSend)(connection, barrier);
        }
        printf("ok\n");
    }
    return 0;
}
