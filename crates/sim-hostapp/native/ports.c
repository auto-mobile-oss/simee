// Put into the app: answers the three services it can have, Metal, its shader compiler and shared surfaces, with the ports that
// launch.c registered in that order (for the compiler, one to ask for it). Anything else it asks for stays unanswered; the known ones are named in the answer.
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
static mach_port_t registered(unsigned i) {
  mach_port_array_t ports;
  mach_msg_type_number_t n = 0;
  return mach_ports_lookup(mach_task_self(), &ports, &n) || n <= i ? MACH_PORT_NULL : ports[i];
}
// The shader compiler (0) and trustd (1) start beside the app: launch.c names the port of each once it is there. The answer
// comes within launch.c's own wait.
static mach_port_t asked_for(mach_msg_id_t which) {
  struct {
    mach_msg_header_t head;
    mach_msg_body_t body;
    mach_msg_port_descriptor_t port;
    char room[128];
  } m = {0};
  mach_port_t to = registered(1), answer;
  if (!to || mach_port_allocate(mach_task_self(), MACH_PORT_RIGHT_RECEIVE, &answer)) return MACH_PORT_NULL;
  m.head.msgh_bits = MACH_MSGH_BITS(MACH_MSG_TYPE_COPY_SEND, MACH_MSG_TYPE_MAKE_SEND_ONCE);
  m.head.msgh_size = sizeof m.head;
  m.head.msgh_remote_port = to;
  m.head.msgh_local_port = answer;
  m.head.msgh_id = which;
  kern_return_t r = mach_msg(&m.head, MACH_SEND_MSG | MACH_RCV_MSG, sizeof m.head, sizeof m, answer, MACH_MSG_TIMEOUT_NONE, 0);
  mach_port_mod_refs(mach_task_self(), answer, MACH_PORT_RIGHT_RECEIVE, -1);
  return r ? MACH_PORT_NULL : m.port.name;
}
static xpc_connection_t passed(mach_port_t port, dispatch_queue_t q) {
  xpc_endpoint_t (*make)(mach_port_t) = dlsym(RTLD_DEFAULT, "xpc_endpoint_create_mach_port_4sim");
  xpc_endpoint_t e = make && port ? make(port) : NULL;
  xpc_connection_t c = e ? xpc_connection_create_from_endpoint(e) : NULL;
  if (c && q) xpc_connection_set_target_queue(c, q);
  return c;
}
static xpc_connection_t xm(const char *n, dispatch_queue_t q, uint64_t f) {
  if (!strcmp(n, "com.apple.IOSurface.Remote")) {
    xpc_connection_t c = passed(registered(2), q);
    if (c) return c;
  }
  if (!strcmp(n, "com.apple.metal.simulator")) {
    xpc_connection_t c = passed(registered(0), q);
    if (c) return c;
  }
  // The simulator's Security asks by securityd's name for a certificate check. trustd is there only when the app has the
  // network; its keychain isn't, so the keychain is still named as missing and answers that it can't.
  int trust = !strcmp(n, "com.apple.trustd"), keychain = !strcmp(n, "com.apple.securityd");
  if ((trust || keychain) && !(f & XPC_CONNECTION_MACH_SERVICE_LISTENER)) {
    mach_port_t port = asked_for(1);
    if (port && keychain) missing(n);
    xpc_connection_t c = passed(port, q);
    if (c) return c;
  }
  missing(n);
  return create_mach_service(n, q, f);
}
static xpc_connection_t xc(const char *n, dispatch_queue_t q) {
  if (n && !strcmp(n, "com.apple.MTLCompilerService")) {
    xpc_connection_t c = passed(asked_for(0), q);
    if (c) return c;
  }
  return xpc_connection_create(n, q);
}
// libxpc finds no launchd here (no XPC_SIMULATOR_LAUNCHD_NAME) and takes the process for one without a bootstrap, so it
// turns libinfo's mDNS module off: getaddrinfo then reads /etc/hosts alone, while URLSession resolves. A simulator's app
// has the module on. The sandbox still decides whether mDNSResponder is reachable.
__attribute__((constructor)) static void resolve_as_an_app(void) {
  int (*set)(const char *, int) = dlsym(RTLD_DEFAULT, "si_search_module_set_flags");
  if (set) set("mdns", 0);
}
INTERPOSE(xm, create_mach_service) INTERPOSE(xc, xpc_connection_create)
