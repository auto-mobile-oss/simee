// Shared by fakes.m (the services) and probe.m (the test driver).
#import <UIKit/UIKit.h>
UIWindow *window(void);
/// A finger event through UIKit's own input queue. `mask`: 3 range and touch (down, up), 4 position (move).
void sendFinger(CGPoint p, BOOL down, unsigned mask);
/// Plain "not available here" answers for what needs another process (unavailable.m).
void answerUnavailable(void);
void runScript(const char *script);
