// The steps of a run that stays (host_app with `keep`): one JSON object a line, over this process's standard input, until simee
// closes its end, as it does by ending too. Then the process ends.
#import "app.h"
#import <Foundation/Foundation.h>
#import <fcntl.h>
#import <pthread.h>

// On the main thread only: the steps not done yet, and what waits for one.
static NSMutableArray<NSDictionary *> *gGiven;
static void (^gWaiting)(NSDictionary *);

static void give(void) {
  if (!gWaiting || !gGiven.count) return;
  void (^then)(NSDictionary *) = gWaiting;
  NSDictionary *step = gGiven.firstObject;
  gWaiting = nil;
  [gGiven removeObjectAtIndex:0];
  then(step);
}

static void *readSteps(void *from) {
  char *line = NULL;
  size_t room = 0;
  ssize_t n;
  while ((n = getline(&line, &room, from)) > 0) {
    @autoreleasepool {
      NSData *bytes = [NSData dataWithBytes:line length:n];
      NSDictionary *step = [NSJSONSerialization JSONObjectWithData:bytes options:0 error:nil];
      if ([step isKindOfClass:NSDictionary.class])
        dispatch_async(dispatch_get_main_queue(), ^{
          [gGiven addObject:step];
          give();
        });
    }
  }
  _exit(0);
}

BOOL stays(void) { return getenv("SIMEE_KEPT") != NULL; }

void nextStep(void (^then)(NSDictionary *step)) {
  static dispatch_once_t once;
  dispatch_once(&once, ^{
    gGiven = [NSMutableArray new];
    // The app finds nothing where the steps come from.
    int from = dup(STDIN_FILENO), nothing = open("/dev/null", O_RDONLY);
    if (nothing >= 0) dup2(nothing, STDIN_FILENO), close(nothing);
    FILE *in = from < 0 ? NULL : fdopen(from, "r");
    pthread_t reader;
    if (!in || pthread_create(&reader, NULL, readSteps, in)) _exit(1);
    pthread_detach(reader);
  });
  gWaiting = then;
  give();
}
