// What the files of the app's library share.
#include <stdbool.h>
#define INTERPOSE(n, o)                                                                                                                    \
  __attribute__((used, section("__DATA,__interpose"))) static struct {                                                                     \
    const void *a, *b;                                                                                                                     \
  } i_##o = {(void *)n, (void *)o};

/// Notes that the app asked for `what`, which needs `needs`: the step it happened in says so, once a run.
void notHere(const char *what, const char *needs);
/// Whether this runtime has every name in names.h. If not, the run ends with the first that is missing.
bool namesPresent(void);
/// Plain "not available here" answers for what needs another process (unavailable.m).
void answerUnavailable(void);
/// Does the run's steps, once its window shows, and ends the process, or does those that come then (kept.m).
void startSteps(void);
#ifdef __OBJC__
#import <Foundation/Foundation.h>
/// Whether the run stays after its steps.
BOOL stays(void);
/// Gives `then` the next step that comes, on the main thread. The process ends when none can come any more.
void nextStep(void (^then)(NSDictionary *step));
#endif
