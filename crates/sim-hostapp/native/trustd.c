// Put into the runtime's own trustd, which checks certificates. It listens by a name that launchd would hold; here it listens
// anonymously and sends the listener's port to launch.c, which names it to the app. What it trusts and how it checks are the
// runtime's alone.
#include <dispatch/dispatch.h>
#include <dlfcn.h>
#include <mach/mach.h>
#include <stdio.h>
#include <string.h>
#include <xpc/xpc.h>
#include "app.h"
// The SDK marks this unavailable on iOS; the runtime exports it.
extern xpc_connection_t create_mach_service(const char *, dispatch_queue_t, uint64_t) __asm("_xpc_connection_create_mach_service");
static void send_port(xpc_connection_t l) {
  mach_port_t (*port)(xpc_object_t) = dlsym(RTLD_DEFAULT, "xpc_endpoint_copy_listener_port_4sim");
  mach_port_array_t to;
  mach_msg_type_number_t n = 0;
  if (!port || mach_ports_lookup(mach_task_self(), &to, &n) || !n) {
    fprintf(stderr, "trustd: nobody to answer\n");
    return;
  }
  struct {
    mach_msg_header_t h;
    mach_msg_body_t b;
    mach_msg_port_descriptor_t p;
  } m = {0};
  m.h.msgh_bits = MACH_MSGH_BITS_SET(MACH_MSG_TYPE_COPY_SEND, 0, 0, MACH_MSGH_BITS_COMPLEX);
  m.h.msgh_size = sizeof m;
  m.h.msgh_remote_port = to[0];
  m.b.msgh_descriptor_count = 1;
  m.p.name = port(xpc_endpoint_create(l));
  m.p.disposition = MACH_MSG_TYPE_COPY_SEND;
  m.p.type = MACH_MSG_PORT_DESCRIPTOR;
  kern_return_t r = mach_msg(&m.h, MACH_SEND_MSG, sizeof m, 0, 0, 0, 0);
  if (r) fprintf(stderr, "trustd: nobody took the port (%d)\n", r);
}
static xpc_connection_t ours;
static xpc_connection_t listen_here(const char *name, dispatch_queue_t q, uint64_t flags) {
  if (name && (flags & XPC_CONNECTION_MACH_SERVICE_LISTENER) && !strcmp(name, "com.apple.trustd")) {
    xpc_connection_t l = xpc_connection_create(NULL, q);
    ours = l; // its port goes once trustd has given it a handler and resumed it
    return l;
  }
  return create_mach_service(name, q, flags);
}
static void sent(xpc_connection_t c) {
  if (c == ours) {
    ours = NULL;
    send_port(c);
  }
}
static void resume_here(xpc_connection_t c) {
  xpc_connection_resume(c);
  sent(c);
}
static void activate_here(xpc_connection_t c) {
  xpc_connection_activate(c);
  sent(c);
}
INTERPOSE(listen_here, create_mach_service) INTERPOSE(resume_here, xpc_connection_resume) INTERPOSE(activate_here, xpc_connection_activate)
