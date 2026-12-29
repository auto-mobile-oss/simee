// Says which names in uses.txt this runtime has, with each method's class and types: uses < uses.txt
#import <UIKit/UIKit.h>
#import <dlfcn.h>
#import <objc/runtime.h>
int main(void) {
  for (NSString *p in @[@"FrontBoardServices", @"BackBoardServices", @"AssistantServices", @"UIKitServices", @"BaseBoard"])
    dlopen([NSString stringWithFormat:@"/System/Library/PrivateFrameworks/%@.framework/%@", p, p].UTF8String, RTLD_NOW);
  dlopen("/System/Library/Frameworks/IOKit.framework/IOKit", RTLD_NOW) ?: dlopen("/System/Library/Frameworks/IOKit.framework/Versions/A/IOKit", RTLD_NOW);
  char line[1024], part[64], cls[128], name[768];
  while (fgets(line, sizeof line, stdin)) {
    if (*line == '#' || sscanf(line, "%63[^|]|%127[^|]|%767s", part, cls, name) != 3) continue;
    if (!strcmp(cls, "function")) { printf("%s|%s|%s\n", part, name, dlsym(RTLD_DEFAULT, name) ? "yes" : "MISSING"); continue; }
    Class c = objc_getClass(cls); SEL s = sel_registerName(name + 1);
    Method m = !c ? NULL : *name == '+' ? class_getClassMethod(c, s) : class_getInstanceMethod(c, s);
    // Some scene settings are answered by the object, not by a method of its class.
    const char *types = m ? method_getTypeEncoding(m) : c && strstr(cls, "SceneSettings") && [[c new] methodSignatureForSelector:s] ? "answered by the object" : NULL;
    printf("%s|%c[%s %s]|%s\n", part, *name, cls, name + 1, !c ? "NO CLASS" : types ?: "MISSING");
  }
}
