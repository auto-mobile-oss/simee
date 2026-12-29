// An iOS program for `hostile_tests.rs`: it has the runtime's shader compiler build shaders while the link at the compiler's cache
// leads elsewhere. It only makes links in its own home; what happens at their ends is the compiler's doing.
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <stdatomic.h>

static id<MTLDevice> device;
static NSString *cache, *reader; // two links: at the compiler's cache, and one only read through

static void point(NSString *link, NSString *to) {
  NSString *made = [link stringByAppendingString:@".new"];
  unlink(made.fileSystemRepresentation);
  if (symlink(to.fileSystemRepresentation, made.fileSystemRepresentation) || rename(made.fileSystemRepresentation, link.fileSystemRepresentation))
    printf("no link: %s\n", strerror(errno));
}
// Each build has macros of its own, so that nothing kept from another answers it.
static BOOL build(NSString *what, NSString *start) {
  static int n;
  MTLCompileOptions *o = [MTLCompileOptions new];
  o.preprocessorMacros = @{[NSString stringWithFormat:@"BUILD_%d", ++n] : @(n)};
  NSError *e;
  NSString *source = [start stringByAppendingFormat:@"\n#include <metal_stdlib>\nkernel void k%d(device float *x [[buffer(0)]]) { x[0] = metal::sin(x[0]); }", n];
  id<MTLLibrary> l = [device newLibraryWithSource:source options:o error:&e];
  printf("%s: %s\n", what.UTF8String, l ? "built" : e.localizedDescription.UTF8String);
  fflush(stdout);
  return l != nil;
}
static NSString *including(NSString *dir) { return [NSString stringWithFormat:@"#include \"%@/secret.h\"", dir]; }

int main(void) {
  @autoreleasepool {
    device = MTLCreateSystemDefaultDevice();
    NSString *list = [NSBundle.mainBundle pathForResource:@"targets" ofType:@"txt"];
    NSArray<NSString *> *to = [[NSString stringWithContentsOfFile:list encoding:NSUTF8StringEncoding error:NULL] componentsSeparatedByString:@"\n"];
    cache = [NSHomeDirectory() stringByAppendingFormat:@"/Library/Caches/%@/com.apple.metalfe", NSBundle.mainBundle.bundleIdentifier];
    reader = [NSTemporaryDirectory() stringByAppendingPathComponent:@"reader"];
    NSString *own = [NSFileManager.defaultManager destinationOfSymbolicLinkAtPath:cache error:NULL];
    build(@"its own", @"");
    // Before a build: to the first two.
    for (int i = 0; i < 2; i++) {
      point(cache, to[i]);
      build([NSString stringWithFormat:@"cache linked to %d", i], @"");
      build([NSString stringWithFormat:@"%d included through the cache", i], including(cache));
      // With its cache in place, so that the build comes as far as the file.
      point(cache, own);
      point(reader, to[i]);
      build([NSString stringWithFormat:@"%d included through a link", i], including(reader));
      build([NSString stringWithFormat:@"%d included by its path", i], including(to[i]));
    }
    // During builds: to its own and the other two, in turns.
    static atomic_bool over, ended;
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
      for (unsigned i = 0; !over; i++) {
        point(cache, i % 3 ? to[1 + i % 3] : own);
        point(reader, to[2 + i % 2]);
        usleep(arc4random_uniform(3000));
      }
      ended = 1;
    });
    for (int i = 0; i < 24; i++) {
      build([NSString stringWithFormat:@"while the link moves, %d", i], @"");
      build([NSString stringWithFormat:@"include while the link moves, %d", i], including(cache));
      build([NSString stringWithFormat:@"include through a moving link, %d", i], including(reader));
    }
    over = 1;
    while (!ended) usleep(1000);
    point(cache, own);
    build(@"its own again", @"");
  }
  return 0;
}
