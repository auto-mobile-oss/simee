// Inserted into the app: logs every service name it looks up. Answers three: Metal, its shader compiler and shared surfaces, with the
// ports launch --metal passed.
#include <dlfcn.h>
#include <mach/mach.h>
#include <string.h>
#include <stdio.h>
#include <xpc/xpc.h>
#include <dispatch/dispatch.h>
#define INTERPOSE(n, o) __attribute__((used, section("__DATA,__interpose"))) static struct { const void *a, *b; } i_##o = {(void *)n, (void *)o};
extern kern_return_t bootstrap_look_up(mach_port_t, const char *, mach_port_t *);
extern kern_return_t bootstrap_check_in(mach_port_t, const char *, mach_port_t *);
// The SDK marks this unavailable on iOS; the runtime exports it.
extern xpc_connection_t create_mach_service(const char *, dispatch_queue_t, uint64_t) __asm("_xpc_connection_create_mach_service");
extern kern_return_t bootstrap_look_up2(mach_port_t, const char *, mach_port_t *, pid_t, uint64_t);
extern kern_return_t bootstrap_look_up3(mach_port_t, const char *, mach_port_t *, pid_t, const unsigned char *, uint64_t);
// Features whose own error is left alone: the log says once what the app can't have.
static void missing(const char *n) {
  static const char *const known[][2] = {{"com.apple.storekit", "StoreKit"}, {"com.apple.storeagent", "StoreKit"}, {"com.apple.appstored", "StoreKit"}, {"com.apple.securityd", "the keychain"},
    {"com.apple.photos", "the photo library"}, {"com.apple.locationd", "location"}, {"com.apple.apsd", "push"}, {"com.apple.contactsd", "contacts"}, {"com.apple.calaccessd", "calendars"}};
  static unsigned said;
  for (unsigned i = 0; i < sizeof known / sizeof *known; i++) if (!(said & 1u << i) && !strncmp(n, known[i][0], strlen(known[i][0]))) {
    said |= 1u << i; fprintf(stderr, "not available here: %s (needs %s)\n", known[i][1], n); }
}
static kern_return_t l1(mach_port_t b, const char *n, mach_port_t *p) { kern_return_t r = bootstrap_look_up(b, n, p); fprintf(stderr, "svc look_up %s -> 0x%x\n", n, r); return r; }
static kern_return_t l2(mach_port_t b, const char *n, mach_port_t *p, pid_t t, uint64_t f) { kern_return_t r = bootstrap_look_up2(b, n, p, t, f); fprintf(stderr, "svc look_up2 %s -> 0x%x\n", n, r); return r; }
static kern_return_t l3(mach_port_t b, const char *n, mach_port_t *p, pid_t t, const unsigned char *i, uint64_t f) { kern_return_t r = bootstrap_look_up3(b, n, p, t, i, f); fprintf(stderr, "svc look_up3 %s -> 0x%x\n", n, r); return r; }
static kern_return_t ci(mach_port_t b, const char *n, mach_port_t *p) { kern_return_t r = bootstrap_check_in(b, n, p); fprintf(stderr, "svc check_in %s -> 0x%x\n", n, r); return r; }
static xpc_connection_t passed(unsigned i, const char *name, dispatch_queue_t q) {
  mach_port_array_t ports; mach_msg_type_number_t n = 0;
  if (mach_ports_lookup(mach_task_self(), &ports, &n) || n <= i || !ports[i]) return NULL;
  xpc_endpoint_t (*make)(mach_port_t) = dlsym(RTLD_DEFAULT, "xpc_endpoint_create_mach_port_4sim");
  xpc_endpoint_t e = make ? make(ports[i]) : NULL; fprintf(stderr, "svc %s: port 0x%x from launch\n", name, ports[i]);
  xpc_connection_t c = e ? xpc_connection_create_from_endpoint(e) : NULL;
  if (c && q) xpc_connection_set_target_queue(c, q);
  return c;
}
static xpc_connection_t xm(const char *n, dispatch_queue_t q, uint64_t f) {
  if (!strcmp(n, "com.apple.IOSurface.Remote")) { xpc_connection_t c = passed(2, n, q); if (c) return c; }
  if (!strcmp(n, "com.apple.metal.simulator")) { xpc_connection_t c = passed(0, n, q); if (c) return c; }
  missing(n); fprintf(stderr, "svc xpc %s flags=%llu\n", n, f); return create_mach_service(n, q, f); }
static xpc_connection_t xc(const char *n, dispatch_queue_t q) {
  if (n && !strcmp(n, "com.apple.MTLCompilerService")) { xpc_connection_t c = passed(1, n, q); if (c) return c; }
  if (n) fprintf(stderr, "svc xpc-bundled %s\n", n); return xpc_connection_create(n, q); }
INTERPOSE(l1, bootstrap_look_up) INTERPOSE(l2, bootstrap_look_up2) INTERPOSE(l3, bootstrap_look_up3)
INTERPOSE(ci, bootstrap_check_in) INTERPOSE(xm, create_mach_service) INTERPOSE(xc, xpc_connection_create)
