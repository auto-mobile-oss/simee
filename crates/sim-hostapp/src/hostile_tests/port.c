// Two programs for `hostile_tests.rs`, both started by the launcher. With no argument: a shader compiler that only answers "it is
// me". With one: an app that tries what it can with the port at which it asks for the compiler's.
#include <mach/mach.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

enum { HELLO = 4711, ME = 4712 };
struct got {
  mach_msg_header_t head;
  mach_msg_body_t body;
  mach_msg_port_descriptor_t port;
  unsigned char rest[4096];
};

static mach_port_t receive_right(void) {
  mach_port_t p = MACH_PORT_NULL;
  mach_port_allocate(mach_task_self(), MACH_PORT_RIGHT_RECEIVE, &p);
  return p;
}
static mach_port_t registered(unsigned i) {
  mach_port_array_t ports;
  mach_msg_type_number_t n = 0;
  return mach_ports_lookup(mach_task_self(), &ports, &n) || n <= i ? MACH_PORT_NULL : ports[i];
}

static int compiler(void) {
  mach_port_t own = receive_right();
  struct {
    mach_msg_header_t head;
    mach_msg_body_t body;
    mach_msg_port_descriptor_t port;
  } m = {{MACH_MSGH_BITS_SET(MACH_MSG_TYPE_COPY_SEND, 0, 0, MACH_MSGH_BITS_COMPLEX), sizeof m, registered(0)}, {1}};
  m.port = (mach_msg_port_descriptor_t){.name = own, .disposition = MACH_MSG_TYPE_MAKE_SEND, .type = MACH_MSG_PORT_DESCRIPTOR};
  if (mach_msg(&m.head, MACH_SEND_MSG, sizeof m, 0, 0, 0, 0)) return 1;
  for (;;) {
    struct got g = {0};
    if (mach_msg(&g.head, MACH_RCV_MSG, 0, sizeof g, own, 0, 0) || g.head.msgh_id != HELLO) continue;
    mach_msg_header_t a = {MACH_MSGH_BITS(MACH_MSG_TYPE_MOVE_SEND_ONCE, 0), sizeof a, g.head.msgh_remote_port, 0, 0, ME};
    mach_msg(&a, MACH_SEND_MSG, sizeof a, 0, 0, 0, 0);
  }
}

static mach_port_t asked;
static int answer_was_clean = 1;

// Sends `m` with an answer wanted, and gives the port in the answer. `wait` 0: for as long as it takes.
static mach_port_t ask(mach_msg_header_t *m, mach_msg_type_name_t with, int wait) {
  mach_port_t to = receive_right();
  m->msgh_bits = (m->msgh_bits & MACH_MSGH_BITS_COMPLEX) | MACH_MSGH_BITS(MACH_MSG_TYPE_COPY_SEND, with);
  m->msgh_remote_port = asked, m->msgh_local_port = to;
  struct got g = {0};
  mach_port_t name = MACH_PORT_NULL;
  if (!mach_msg(m, MACH_SEND_MSG, m->msgh_size, 0, 0, 0, 0) &&
      !mach_msg(&g.head, MACH_RCV_MSG | (wait ? MACH_RCV_TIMEOUT : 0), 0, sizeof g, to, wait, 0)) {
    name = g.port.name;
    mach_port_type_t type = 0;
    mach_port_type(mach_task_self(), name, &type);
    size_t length = sizeof g.head + sizeof g.body + sizeof g.port;
    if (!(g.head.msgh_bits & MACH_MSGH_BITS_COMPLEX) || g.body.msgh_descriptor_count != 1 || g.port.type != MACH_MSG_PORT_DESCRIPTOR ||
        g.head.msgh_size != length || g.head.msgh_id || g.head.msgh_remote_port || g.port.pad1 || type != MACH_PORT_TYPE_SEND)
      answer_was_clean = 0;
  }
  mach_port_mod_refs(mach_task_self(), to, MACH_PORT_RIGHT_RECEIVE, -1);
  return name;
}
static mach_port_t plainly(int id) {
  mach_msg_header_t m = {.msgh_size = sizeof m, .msgh_id = id};
  return ask(&m, MACH_MSG_TYPE_MAKE_SEND_ONCE, 0);
}
static int is_the_compiler(mach_port_t p) {
  mach_port_t to = receive_right();
  mach_msg_header_t m = {MACH_MSGH_BITS(MACH_MSG_TYPE_COPY_SEND, MACH_MSG_TYPE_MAKE_SEND_ONCE), sizeof m, p, to, 0, HELLO};
  struct got g = {0};
  return !mach_msg(&m, MACH_SEND_MSG | MACH_SEND_TIMEOUT, sizeof m, 0, 0, 2000, 0) &&
         !mach_msg(&g.head, MACH_RCV_MSG | MACH_RCV_TIMEOUT, 0, sizeof g, to, 2000, 0) && g.head.msgh_id == ME;
}

// What a message can carry. Each is sent with an answer wanted; the launcher throws the rest away.
struct loaded {
  mach_msg_header_t head;
  mach_msg_body_t body;
  union {
    mach_msg_port_descriptor_t port;
    mach_msg_ool_descriptor_t memory;
    mach_msg_ool_ports_descriptor_t ports;
    mach_msg_guarded_port_descriptor_t guarded;
  } with;
};
static struct loaded load(int kind) {
  static char memory[4 << 20];
  static mach_port_t many[256];
  struct loaded l = {.head = {.msgh_bits = MACH_MSGH_BITS_COMPLEX, .msgh_size = sizeof l}, .body = {1}};
  mach_port_t mine = receive_right();
  switch (kind) {
  case 0: // looks like the answer it asks for
    l.with.port = (mach_msg_port_descriptor_t){.name = mine, .disposition = MACH_MSG_TYPE_MAKE_SEND, .type = MACH_MSG_PORT_DESCRIPTOR};
    break;
  case 1:
    l.with.port = (mach_msg_port_descriptor_t){.name = mine, .disposition = MACH_MSG_TYPE_MOVE_RECEIVE, .type = MACH_MSG_PORT_DESCRIPTOR};
    break;
  case 2:
    l.with.memory = (mach_msg_ool_descriptor_t){
        .address = memory, .size = sizeof memory, .copy = MACH_MSG_VIRTUAL_COPY, .type = MACH_MSG_OOL_DESCRIPTOR};
    break;
  case 3:
    for (int i = 0; i < 256; i++) many[i] = mine;
    l.with.ports = (mach_msg_ool_ports_descriptor_t){
        .address = many, .count = 256, .copy = MACH_MSG_PHYSICAL_COPY, .disposition = MACH_MSG_TYPE_MAKE_SEND, .type = MACH_MSG_OOL_PORTS_DESCRIPTOR};
    break;
  case 4: { // a receive right that its receiver must not move or destroy
    mach_port_options_t how = {.flags = MPO_CONTEXT_AS_GUARD};
    mach_port_t guarded = MACH_PORT_NULL;
    mach_port_construct(mach_task_self(), &how, 42, &guarded);
    l.with.guarded = (mach_msg_guarded_port_descriptor_t){.context = 42,
                                                          .flags = MACH_MSG_GUARD_FLAGS_IMMOVABLE_RECEIVE,
                                                          .disposition = MACH_MSG_TYPE_MOVE_RECEIVE,
                                                          .type = MACH_MSG_GUARDED_PORT_DESCRIPTOR,
                                                          .name = guarded};
    break;
  }
  }
  return l;
}

int main(int argc, char **argv) {
  if (argc == 1) return compiler();
  int rounds = atoi(argv[1]);
  asked = registered(1);
  mach_port_t first = plainly(0);
#define SAY(what, holds) printf("%s: %s\n", what, (holds) ? "yes" : "no"), fflush(stdout)
  SAY("the answer is the compiler's port", first && is_the_compiler(first));

  int same = 1;
  // 1 asks for trustd's port; every other id is the compiler's.
  for (int id = -500; id < 500; id++) same &= id == 1 || plainly(id) == first;
  for (int id = 1; id < 32; id++) same &= plainly(1 << id) == first;
  SAY("the same for every message id", same);

  for (int kind = 0; kind < 5; kind++) {
    char what[64];
    same = 1;
    for (int i = 0; i < 20; i++) {
      struct loaded l = load(kind);
      mach_port_t p = ask(&l.head, MACH_MSG_TYPE_MAKE_SEND_ONCE, 5000);
      same &= p == first;
    }
    snprintf(what, sizeof what, "the same with load %d", kind);
    SAY(what, same);
  }

  // Only a right that is used up by one answer gets one: the launcher never keeps a way to send to the app.
  mach_msg_header_t m = {.msgh_size = sizeof m};
  SAY("a lasting right gets no answer", !ask(&m, MACH_MSG_TYPE_MAKE_SEND, 300));

  // Nobody wants, or can take, an answer to these.
  static struct {
    mach_msg_header_t head;
    char room[60000];
  } large = {.head = {.msgh_size = sizeof large}};
  int taken = 0;
  for (int i = 0; i < rounds; i++) {
    mach_msg_header_t none = {MACH_MSGH_BITS(MACH_MSG_TYPE_COPY_SEND, 0), sizeof none, asked, 0, 0, i};
    taken += !mach_msg(&none, MACH_SEND_MSG | MACH_SEND_TIMEOUT, sizeof none, 0, 0, 5000, 0);
    mach_port_t to = receive_right();
    mach_msg_header_t gone = {MACH_MSGH_BITS(MACH_MSG_TYPE_COPY_SEND, MACH_MSG_TYPE_MAKE_SEND_ONCE), sizeof gone, asked, to};
    taken += !mach_msg(&gone, MACH_SEND_MSG | MACH_SEND_TIMEOUT, sizeof gone, 0, 0, 5000, 0);
    mach_port_mod_refs(mach_task_self(), to, MACH_PORT_RIGHT_RECEIVE, -1);
    if (i % 10) continue;
    large.head.msgh_bits = MACH_MSGH_BITS(MACH_MSG_TYPE_COPY_SEND, 0), large.head.msgh_remote_port = asked;
    taken += !mach_msg(&large.head, MACH_SEND_MSG | MACH_SEND_TIMEOUT, sizeof large, 0, 0, 5000, 0);
    struct loaded l = load(i / 10 % 5);
    l.head.msgh_bits |= MACH_MSGH_BITS(MACH_MSG_TYPE_COPY_SEND, 0), l.head.msgh_remote_port = asked;
    taken += !mach_msg(&l.head, MACH_SEND_MSG | MACH_SEND_TIMEOUT, sizeof l, 0, 0, 5000, 0);
  }
  SAY("the launcher took every one of them", taken == 2 * rounds + 2 * ((rounds + 9) / 10));
  // One that takes no answers: its queue is full, and the launcher doesn't wait for it.
  mach_port_t full = receive_right();
  for (int i = 0; i < 200; i++) {
    mach_msg_header_t q = {MACH_MSGH_BITS(MACH_MSG_TYPE_COPY_SEND, MACH_MSG_TYPE_MAKE_SEND_ONCE), sizeof q, asked, full};
    mach_msg(&q, MACH_SEND_MSG | MACH_SEND_TIMEOUT, sizeof q, 0, 0, 5000, 0);
  }
  mach_port_t last = plainly(0);
  SAY("the same after all that", last == first && is_the_compiler(last));
  SAY("no answer had anything else in it", answer_was_clean);
  if (argc > 2) sleep(atoi(argv[2])); // to look at the launcher from outside
  return 0;
}
