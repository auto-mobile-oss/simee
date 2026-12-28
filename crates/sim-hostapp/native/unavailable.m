// What an app asks another process for and can't get here. Each one ends with a plain "Not available here", on the
// screen or as the error the app already handles, and an entry in the answer; none may crash or hang.
#import <LocalAuthentication/LocalAuthentication.h>
#import <UIKit/UIKit.h>
#import <UserNotifications/UserNotifications.h>
#import <WebKit/WebKit.h>
#import <objc/message.h>
#import <objc/runtime.h>
#import "app.h"
// WebKit, LocalAuthentication and UserNotifications are not linked: only an app that uses them pays for them.

static NSString *say(NSString *what, NSString *needs) {
  notHere(what.UTF8String, needs.UTF8String);
  return [NSString stringWithFormat:@"%@: not available here. It needs %@. Use a simulator or a device.", what, needs];
}
static NSError *error(NSString *domain, NSInteger code, NSString *what, NSString *needs) {
  return [NSError errorWithDomain:domain code:code userInfo:@{NSLocalizedDescriptionKey : say(what, needs)}];
}
static void later(void (^b)(void)) { dispatch_async(dispatch_get_main_queue(), b); }
static IMP replace(const char *cls, const char *sel, id block) {
  Class c = objc_getClass(cls);
  Method m = c ? class_getInstanceMethod(c, sel_registerName(sel)) : NULL;
  if (!m) return NULL;
  IMP was = method_getImplementation(m), now = imp_implementationWithBlock(block);
  if (!class_addMethod(c, sel_registerName(sel), now, method_getTypeEncoding(m))) method_setImplementation(m, now);
  return was;
}

// Screens another process draws: class, what to call it.
static NSString *remoteScreen(UIViewController *v) {
  static NSDictionary *names;
  if (!names)
    names = @{
      @"UIActivityViewController" : @"The share sheet",
      @"UIDocumentPickerViewController" : @"The document picker",
      @"UIDocumentBrowserViewController" : @"The document browser",
      @"PHPickerViewController" : @"The photo picker",
      @"UIImagePickerController" : @"The image picker",
      @"SFSafariViewController" : @"The Safari view",
      @"CNContactPickerViewController" : @"The contact picker",
      @"MFMailComposeViewController" : @"The mail composer",
      @"MFMessageComposeViewController" : @"The message composer",
      @"SKStoreProductViewController" : @"The App Store page",
      @"UIPrintInteractionController" : @"Printing"
    };
  for (NSString *n in names) {
    Class c = NSClassFromString(n);
    if (c && [v isKindOfClass:c]) return names[n];
  }
  return nil;
}
static void screens(void) {
  SEL s = @selector(presentViewController:animated:completion:);
  __block void (*was)(id, SEL, id, BOOL, id);
  was =
      (void *)replace("UIViewController", sel_getName(s), ^(UIViewController *me, UIViewController *v, BOOL animated, void (^done)(void)) {
        NSString *what = remoteScreen(v);
        if (what) {
          UIAlertController *a = [UIAlertController alertControllerWithTitle:@"Not available here"
                                                                     message:say(what, @"another process to draw it")
                                                              preferredStyle:UIAlertControllerStyleAlert];
          [a addAction:[UIAlertAction actionWithTitle:@"OK"
                                                style:UIAlertActionStyleCancel
                                              handler:^(UIAlertAction *x) {
                                                if ([v isKindOfClass:UIDocumentPickerViewController.class]) {
                                                  UIDocumentPickerViewController *p = (id)v;
                                                  if ([p.delegate respondsToSelector:@selector(documentPickerWasCancelled:)])
                                                    [p.delegate documentPickerWasCancelled:p];
                                                }
                                                if ([v isKindOfClass:UIActivityViewController.class]) {
                                                  UIActivityViewController *p = (id)v;
                                                  if (p.completionWithItemsHandler) p.completionWithItemsHandler(nil, NO, nil, nil);
                                                }
                                              }]];
          v = a;
        }
        was(me, s, v, animated, done);
      });
  // The share sheet asks for its other half as soon as it is made, shown or not.
  replace("UIActivityViewController", "_createMainPresenterIfNeeded",
          ^(id me){
          });
}

// WebKit draws and loads in its own processes. A load fails at once, the way a load without a network does.
static id failLoad(WKWebView *w) {
  NSError *e = error(@"WebKitErrorDomain", 102, @"Web content", @"WebKit's processes");
  if (![w viewWithTag:0x57eb]) {
    UILabel *l = [[UILabel alloc] initWithFrame:w.bounds];
    l.tag = 0x57eb;
    l.numberOfLines = 0;
    l.textAlignment = NSTextAlignmentCenter;
    l.autoresizingMask = UIViewAutoresizingFlexibleWidth | UIViewAutoresizingFlexibleHeight;
    l.text = @"Web content: not available here";
    [w addSubview:l];
  }
  __weak WKWebView *weak = w;
  later(^{
    WKWebView *v = weak;
    id<WKNavigationDelegate> d = v.navigationDelegate;
    if ([d respondsToSelector:@selector(webView:didFailProvisionalNavigation:withError:)])
      [d webView:v didFailProvisionalNavigation:nil withError:e];
  });
  return nil;
}
static void web(void) {
  replace("WKWebView", "loadRequest:", ^id(WKWebView *w, id a) {
    return failLoad(w);
  });
  replace("WKWebView", "loadHTMLString:baseURL:", ^id(WKWebView *w, id a, id b) {
    return failLoad(w);
  });
  replace("WKWebView", "loadFileURL:allowingReadAccessToURL:", ^id(WKWebView *w, id a, id b) {
    return failLoad(w);
  });
  replace("WKWebView", "loadData:MIMEType:characterEncodingName:baseURL:", ^id(WKWebView *w, id a, id b, id c, id d) {
    return failLoad(w);
  });
  replace("WKWebView", "evaluateJavaScript:completionHandler:", ^(WKWebView *w, id js, void (^done)(id, NSError *)) {
    NSError *e = error(@"WKErrorDomain", WKErrorWebContentProcessTerminated, @"JavaScript in a web view", @"WebKit's processes");
    if (done)
      later(^{
        done(nil, e);
      });
  });
}

static void notifications(void) {
  NSError * (^no)(void) = ^{
    return error(@"UNErrorDomain", 1, @"Notifications", @"usernotificationsd");
  }; // 1: notifications not allowed
  replace("UNUserNotificationCenter",
          "requestAuthorizationWithOptions:completionHandler:", ^(id c, NSUInteger o, void (^done)(BOOL, NSError *)) {
            NSError *e = no();
            if (done)
              later(^{
                done(NO, e);
              });
          });
  replace("UNUserNotificationCenter", "addNotificationRequest:withCompletionHandler:", ^(id c, id r, void (^done)(NSError *)) {
    NSError *e = no();
    if (done)
      later(^{
        done(e);
      });
  });
}

static void biometrics(void) {
  NSError * (^no)(void) = ^{
    return error(@"com.apple.LocalAuthentication", LAErrorBiometryNotAvailable, @"Biometrics", @"coreauthd");
  };
  replace("LAContext", "canEvaluatePolicy:error:", ^BOOL(id c, NSInteger p, NSError *__autoreleasing *e) {
    NSError *x = no();
    if (e) *e = x;
    return NO;
  });
  replace("LAContext", "evaluatePolicy:localizedReason:reply:", ^(id c, NSInteger p, id why, void (^done)(BOOL, NSError *)) {
    NSError *e = no();
    if (done)
      later(^{
        done(NO, e);
      });
  });
}

// The keyboard is another process's screen too. A field still takes focus and insertText:.
static void keyboard(void) {
  // iOS 26 takes the focus away again when it hears that the keyboard's service is gone.
  replace("_UIRemoteKeyboards", "queue_failedConnection:",
          ^(id me, id connection){
          });
  for (NSString *n in @[ UITextFieldTextDidBeginEditingNotification, UITextViewTextDidBeginEditingNotification ])
    [NSNotificationCenter.defaultCenter addObserverForName:n
                                                    object:nil
                                                     queue:nil
                                                usingBlock:^(NSNotification *x) {
                                                  say(@"The on-screen keyboard", @"the keyboard's process; type with insertText:");
                                                }];
}

void answerUnavailable(void) {
  screens();
  web();
  notifications();
  biometrics();
  keyboard();
}
