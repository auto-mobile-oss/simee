// Prints the methods of runtime classes: classes CLASS[:SUBSTRING]...   ("?TEXT" lists class names.)
#import <UIKit/UIKit.h>
#import <objc/runtime.h>
#import <dlfcn.h>
static void show(Class c, const char *sub, char k) {
  unsigned n; Method *m = class_copyMethodList(c, &n);
  for (unsigned i = 0; i < n; i++) { const char *s = sel_getName(method_getName(m[i]));
    if (!sub || strcasestr(s, sub)) printf("  %c%s  %s\n", k, s, method_getTypeEncoding(m[i])); }
}
int main(int c, char **v) {
  dlopen("/System/Library/PrivateFrameworks/FrontBoard.framework/FrontBoard", RTLD_NOW);
  for (int i = 1; i < c; i++) {
    if (v[i][0] == '?') { unsigned n; Class *l = objc_copyClassList(&n); for (unsigned j = 0; j < n; j++) if (strcasestr(class_getName(l[j]), v[i] + 1)) printf("%s\n", class_getName(l[j])); continue; }
    if (v[i][0] == '@') { Protocol *p = objc_getProtocol(v[i] + 1); printf("%s %s\n", v[i], p ? "" : "missing");
      for (int q = 0; p && q < 4; q++) { unsigned n; struct objc_method_description *d = protocol_copyMethodDescriptionList(p, q & 1, q & 2 ? NO : YES, &n);
        for (unsigned j = 0; j < n; j++) printf("  %s%s  %s\n", q & 1 ? "" : "optional ", sel_getName(d[j].name), d[j].types); } continue; }
    char *sub = strchr(v[i], ':'); if (sub) *sub++ = 0;
    Class k = objc_getClass(v[i]); printf("%s : %s\n", v[i], k ? class_getName(class_getSuperclass(k)) : "missing"); if (!k) continue;
    show(object_getClass(k), sub, '+'); show(k, sub, '-');
  }
}
