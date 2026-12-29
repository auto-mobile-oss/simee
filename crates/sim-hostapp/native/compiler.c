// Put into the runtime's own MTLCompilerService, the shader compiler. Its xpc_main waits for launchd; here it listens
// anonymously and sends the listener's port to launch.c, which passes it to the app.
#include <dispatch/dispatch.h>
#include <dlfcn.h>
#include <mach/mach.h>
#include <stdio.h>
#include <xpc/xpc.h>
extern void real_main(void (*)(xpc_connection_t)) __asm("_xpc_main");
static void serve(void (*handler)(xpc_connection_t)) {
  xpc_connection_t l = xpc_connection_create(NULL, NULL);
  // The service asks launchd for one process per connection (_MultipleInstances). One process serves them all here, one
  // request at a time: iOS 26.5's compiler crashes when two compiles share a process.
  dispatch_queue_t one = dispatch_queue_create("compiles", NULL);
  xpc_connection_set_event_handler(l, ^(xpc_object_t e) {
    if (xpc_get_type(e) != XPC_TYPE_CONNECTION) return;
    xpc_connection_set_target_queue((xpc_connection_t)e, one);
    handler((xpc_connection_t)e);
  });
  xpc_connection_resume(l);
  mach_port_t (*port)(xpc_object_t) = dlsym(RTLD_DEFAULT, "xpc_endpoint_copy_listener_port_4sim");
  mach_port_array_t to;
  mach_msg_type_number_t n = 0;
  if (!port || mach_ports_lookup(mach_task_self(), &to, &n) || !n) {
    fprintf(stderr, "compiler: nobody to answer\n");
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
  if (r) fprintf(stderr, "compiler: nobody took the port (%d)\n", r);
  dispatch_main();
}
__attribute__((used, section("__DATA,__interpose"))) static struct {
  const void *a, *b;
} i = {(void *)serve, (void *)real_main};
