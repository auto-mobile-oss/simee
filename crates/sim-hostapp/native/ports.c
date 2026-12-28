// Put into the app: answers the three services it can have, Metal, its shader compiler and shared surfaces, with the ports that
// launch.c registered in that order. Anything else it asks for stays unanswered; the known ones are named in the answer.
#include <dlfcn.h>
#include <mach/mach.h>
#include <string.h>
#include <stdio.h>
#include <xpc/xpc.h>
#include <dispatch/dispatch.h>
#include "app.h"
// The SDK marks this unavailable on iOS; the runtime exports it.
extern xpc_connection_t create_mach_service(const char *, dispatch_queue_t, uint64_t) __asm("_xpc_connection_create_mach_service");
// Features whose own error is left alone: the answer says what the app can't have.
static void missing(const char *n) {
  static const char *const known[][2] = {{"com.apple.storekit", "StoreKit"},
                                         {"com.apple.storeagent", "StoreKit"},
                                         {"com.apple.appstored", "StoreKit"},
                                         {"com.apple.securityd", "the keychain"},
                                         {"com.apple.photos", "the photo library"},
                                         {"com.apple.locationd", "location"},
                                         {"com.apple.apsd", "push"},
                                         {"com.apple.contactsd", "contacts"},
                                         {"com.apple.calaccessd", "calendars"}};
  for (unsigned i = 0; i < sizeof known / sizeof *known; i++)
    if (!strncmp(n, known[i][0], strlen(known[i][0]))) {
      notHere(known[i][1], known[i][0]);
    }
}
static xpc_connection_t passed(unsigned i, dispatch_queue_t q) {
  mach_port_array_t ports;
  mach_msg_type_number_t n = 0;
  if (mach_ports_lookup(mach_task_self(), &ports, &n) || n <= i || !ports[i]) return NULL;
  xpc_endpoint_t (*make)(mach_port_t) = dlsym(RTLD_DEFAULT, "xpc_endpoint_create_mach_port_4sim");
  xpc_endpoint_t e = make ? make(ports[i]) : NULL;
  xpc_connection_t c = e ? xpc_connection_create_from_endpoint(e) : NULL;
  if (c && q) xpc_connection_set_target_queue(c, q);
  return c;
}
static xpc_connection_t xm(const char *n, dispatch_queue_t q, uint64_t f) {
  if (!strcmp(n, "com.apple.IOSurface.Remote")) {
    xpc_connection_t c = passed(2, q);
    if (c) return c;
  }
  if (!strcmp(n, "com.apple.metal.simulator")) {
    xpc_connection_t c = passed(0, q);
    if (c) return c;
  }
  missing(n);
  return create_mach_service(n, q, f);
}
static xpc_connection_t xc(const char *n, dispatch_queue_t q) {
  if (n && !strcmp(n, "com.apple.MTLCompilerService")) {
    xpc_connection_t c = passed(1, q);
    if (c) return c;
  }
  return xpc_connection_create(n, q);
}
INTERPOSE(xm, create_mach_service) INTERPOSE(xc, xpc_connection_create)
