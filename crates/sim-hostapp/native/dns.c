// A run's own names (`dns`): `hosts` are answered before anyone is asked, and `servers` are asked over UDP in place of the
// Mac's resolver. simee hands them over as SIMEE_DNS, one `host NAME ADDRESS` or `server ADDRESS:PORT` a line. Lookups come
// through getaddrinfo and through dns_sd, which Network.framework (and so URLSession) asks.
#include <arpa/inet.h>
#include <dns_sd.h>
#include <netdb.h>
#include <netinet/in.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <unistd.h>

#include "app.h"

enum { A = 1, AAAA = 28, MOST = 8 };
typedef struct {
  int family;
  unsigned char bytes[16];
} address_t;

static const char *config(void) { return getenv("SIMEE_DNS"); }

/// Calls `each` with the two words of every line that starts with `key`, until it says to stop.
static void lines(const char *key, bool (^each)(const char *, const char *)) {
  for (const char *at = config(); at && *at;) {
    char kind[8] = "", first[260] = "", second[64] = "";
    int got = sscanf(at, "%7s %259s %63s", kind, first, second);
    if (got >= 2 && !strcmp(kind, key) && each(first, second)) return;
    at = strchr(at, '\n');
    at = at ? at + 1 : NULL;
  }
}

static bool numeric(const char *s, address_t *out) {
  out->family = inet_pton(AF_INET, s, out->bytes) == 1 ? AF_INET : inet_pton(AF_INET6, s, out->bytes) == 1 ? AF_INET6 : 0;
  return out->family != 0;
}

/// Whether two names are one, with or without the last dot.
static bool same(const char *a, const char *b) {
  size_t x = strlen(a), y = strlen(b);
  x -= x && a[x - 1] == '.';
  y -= y && b[y - 1] == '.';
  return x == y && !strncasecmp(a, b, x);
}

/// `server ADDRESS:PORT` as a socket address; an IPv6 address is in brackets.
static socklen_t server_at(const char *text, struct sockaddr_storage *to) {
  char host[64];
  const char *colon = strrchr(text, ':');
  if (!colon || colon == text) return 0;
  size_t n = (size_t)(colon - text);
  if (text[0] == '[' && n >= 2) text++, n -= 2;
  if (n >= sizeof host) return 0;
  memcpy(host, text, n);
  host[n] = 0;
  uint16_t port = htons((uint16_t)atoi(colon + 1));
  struct sockaddr_in *v4 = (void *)to;
  struct sockaddr_in6 *v6 = (void *)to;
  memset(to, 0, sizeof *to);
  if (inet_pton(AF_INET, host, &v4->sin_addr) == 1) {
    v4->sin_family = AF_INET, v4->sin_port = port, v4->sin_len = sizeof *v4;
    return sizeof *v4;
  }
  if (inet_pton(AF_INET6, host, &v6->sin6_addr) == 1) {
    v6->sin6_family = AF_INET6, v6->sin6_port = port, v6->sin6_len = sizeof *v6;
    return sizeof *v6;
  }
  return 0;
}

/// Past the name at `at`, or 0 when it runs out of the message.
static size_t past_name(const unsigned char *m, size_t n, size_t at) {
  while (at < n) {
    if (m[at] >= 0xc0) return at + 2 <= n ? at + 2 : 0;
    if (!m[at]) return at + 1;
    at += 1u + m[at];
  }
  return 0;
}

/// One question to one server. -1: it didn't answer. Else how many addresses of `type` the answer holds.
static int ask(const struct sockaddr_storage *to, socklen_t len, const char *name, int type, address_t *out) {
  unsigned char m[1500] = {0};
  uint16_t id = (uint16_t)arc4random();
  m[0] = id >> 8, m[1] = id & 255, m[2] = 1 /* recurse */, m[5] = 1 /* one question */;
  size_t at = 12;
  for (const char *label = name; *label;) {
    size_t n = strcspn(label, ".");
    if (!n || n > 63 || at + n + 6 > 270) return 0;
    m[at++] = (unsigned char)n;
    memcpy(m + at, label, n);
    at += n;
    label += n + (label[n] == '.');
  }
  m[at++] = 0, m[at++] = 0, m[at++] = (unsigned char)type, m[at++] = 0, m[at++] = 1 /* internet */;
  int s = socket(to->ss_family, SOCK_DGRAM, 0);
  if (s < 0) return -1;
  struct timeval wait = {.tv_sec = 2};
  setsockopt(s, SOL_SOCKET, SO_RCVTIMEO, &wait, sizeof wait);
  ssize_t got = -1;
  if (!connect(s, (const void *)to, len) && send(s, m, at, 0) == (ssize_t)at) got = recv(s, m, sizeof m, 0);
  close(s);
  if (got < 12 || m[0] != id >> 8 || m[1] != (id & 255) || !(m[2] & 0x80)) return -1;
  size_t n = (size_t)got;
  unsigned questions = m[4] << 8 | m[5], answers = m[6] << 8 | m[7];
  at = 12;
  for (unsigned i = 0; i < questions; i++)
    if (!(at = past_name(m, n, at)) || (at += 4) > n) return 0;
  int found = 0;
  for (unsigned i = 0; i < answers && found < MOST; i++) {
    if (!(at = past_name(m, n, at)) || at + 10 > n) break;
    unsigned kind = m[at] << 8 | m[at + 1], length = m[at + 8] << 8 | m[at + 9];
    at += 10;
    if (length > n - at) break;
    if (kind == (unsigned)type && length == (type == A ? 4u : 16u)) {
      out[found].family = type == A ? AF_INET : AF_INET6;
      memcpy(out[found++].bytes, m + at, length);
    }
    at += length;
  }
  return found;
}

/// Whether the run answers for `name`, and with which addresses of `family` (AF_UNSPEC: both). None: it has none of that
/// family, or no server knows it.
static bool ours(const char *name, int family, address_t *out, int *count) {
  *count = 0;
  address_t literal;
  if (!name || !config() || numeric(name, &literal)) return false;
  __block bool listed = false;
  __block int n = 0;
  lines("host", ^bool(const char *host, const char *address) {
    address_t a;
    if (!same(host, name) || !numeric(address, &a)) return false;
    listed = true;
    if (family == AF_UNSPEC || family == a.family) out[n++] = a;
    return true;
  });
  size_t len = strlen(name);
  len -= len && name[len - 1] == '.';
  bool local = same(name, "localhost") || (len > 6 && !strncasecmp(name + len - 6, ".local", 6));
  if (!listed && !local) {
    __block bool served = false;
    int types[] = {A, AAAA};
    for (int t = 0; t < 2; t++) {
      int type = types[t];
      if (family != AF_UNSPEC && family != (type == A ? AF_INET : AF_INET6)) continue;
      lines("server", ^bool(const char *text, const char *unused) {
        struct sockaddr_storage to;
        socklen_t size = server_at(text, &to);
        served = true;
        address_t got[MOST];
        int k = size ? ask(&to, size, name, type, got) : -1;
        for (int i = 0; i < k && n < MOST; i++) out[n++] = got[i];
        return k >= 0;
      });
    }
    listed = served;
  }
  *count = n;
  return listed;
}

static int my_getaddrinfo(const char *node, const char *service, const struct addrinfo *hints, struct addrinfo **res) {
  address_t a[MOST];
  int n;
  if (!ours(node, hints ? hints->ai_family : AF_UNSPEC, a, &n)) return getaddrinfo(node, service, hints, res);
  struct addrinfo *first = NULL, **next = &first;
  for (int i = 0; i < n; i++) {
    char text[INET6_ADDRSTRLEN];
    if (!inet_ntop(a[i].family, a[i].bytes, text, sizeof text)) continue;
    if (!getaddrinfo(text, service, hints, next))
      while (*next) next = &(*next)->ai_next;
  }
  if (!first) return EAI_NONAME;
  *res = first;
  return 0;
}

// dns_sd answers on the caller's own ref, so a name of the run's is asked as `localhost` on this device alone, and what
// comes back is replaced.
typedef struct {
  void *reply, *context;
  int count;
  bool answered;
  address_t address[MOST];
  char name[260];
} query_t;

static query_t *query(const char *name, int family, void *reply, void *context) {
  address_t a[MOST];
  int n;
  if (!ours(name, family, a, &n)) return NULL;
  // Kept for the run: a lookup can answer again until its ref goes, and there are few.
  query_t *q = calloc(1, sizeof *q);
  if (!q) return NULL;
  q->reply = reply, q->context = context, q->count = n;
  memcpy(q->address, a, sizeof a);
  snprintf(q->name, sizeof q->name, "%s%s", name, name[0] && name[strlen(name) - 1] == '.' ? "" : ".");
  return q;
}

static void address_info(DNSServiceRef ref, DNSServiceFlags flags, uint32_t interface, DNSServiceErrorType error, const char *host,
                         const struct sockaddr *address, uint32_t ttl, void *context) {
  query_t *q = context;
  if (q->answered) return;
  q->answered = true;
  DNSServiceGetAddrInfoReply reply = q->reply;
  if (!q->count) {
    reply(ref, 0, 0, kDNSServiceErr_NoSuchRecord, q->name, address, 0, q->context);
    return;
  }
  for (int i = 0; i < q->count; i++) {
    struct sockaddr_storage s = {0};
    struct sockaddr_in *v4 = (void *)&s;
    struct sockaddr_in6 *v6 = (void *)&s;
    if (q->address[i].family == AF_INET) {
      v4->sin_family = AF_INET, v4->sin_len = sizeof *v4;
      memcpy(&v4->sin_addr, q->address[i].bytes, 4);
    } else {
      v6->sin6_family = AF_INET6, v6->sin6_len = sizeof *v6;
      memcpy(&v6->sin6_addr, q->address[i].bytes, 16);
    }
    reply(ref, kDNSServiceFlagsAdd | (i + 1 < q->count ? kDNSServiceFlagsMoreComing : 0), 0, 0, q->name, (void *)&s, 60, q->context);
  }
}

static DNSServiceErrorType my_address_info(DNSServiceRef *ref, DNSServiceFlags flags, uint32_t interface, DNSServiceProtocol protocol,
                                           const char *host, DNSServiceGetAddrInfoReply reply, void *context) {
  int family = protocol == kDNSServiceProtocol_IPv4 ? AF_INET : protocol == kDNSServiceProtocol_IPv6 ? AF_INET6 : AF_UNSPEC;
  query_t *q = query(host, family, (void *)reply, context);
  if (!q) return DNSServiceGetAddrInfo(ref, flags, interface, protocol, host, reply, context);
  return DNSServiceGetAddrInfo(ref, flags & ~kDNSServiceFlagsTimeout, kDNSServiceInterfaceIndexLocalOnly, kDNSServiceProtocol_IPv4,
                               "localhost", address_info, q);
}

static void record(DNSServiceRef ref, DNSServiceFlags flags, uint32_t interface, DNSServiceErrorType error, const char *fullname,
                   uint16_t type, uint16_t class, uint16_t length, const void *data, uint32_t ttl, void *context) {
  query_t *q = context;
  if (q->answered) return;
  q->answered = true;
  DNSServiceQueryRecordReply reply = q->reply;
  // `type` is the stand-in's; the one the app asked for is told by the addresses, of which one family was kept.
  if (!q->count) {
    reply(ref, 0, 0, kDNSServiceErr_NoSuchRecord, q->name, type, class, 0, NULL, 0, q->context);
    return;
  }
  for (int i = 0; i < q->count; i++)
    reply(ref, kDNSServiceFlagsAdd | (i + 1 < q->count ? kDNSServiceFlagsMoreComing : 0), 0, 0, q->name,
          q->address[i].family == AF_INET ? A : AAAA, class, q->address[i].family == AF_INET ? 4 : 16, q->address[i].bytes, 60,
          q->context);
}

/// The query to stand in for one the run answers. Any record but an address (HTTPS, for one) is none for such a name.
static query_t *record_query(const char *fullname, uint16_t type, void *reply, void *context) {
  int family = type == A ? AF_INET : type == AAAA ? AF_INET6 : -1;
  return query(fullname, family, reply, context);
}

static DNSServiceErrorType my_query(DNSServiceRef *ref, DNSServiceFlags flags, uint32_t interface, const char *fullname, uint16_t type,
                                    uint16_t class, DNSServiceQueryRecordReply reply, void *context) {
  query_t *q = record_query(fullname, type, (void *)reply, context);
  if (!q) return DNSServiceQueryRecord(ref, flags, interface, fullname, type, class, reply, context);
  return DNSServiceQueryRecord(ref, flags & ~kDNSServiceFlagsTimeout, kDNSServiceInterfaceIndexLocalOnly, "localhost.",
                               type == AAAA ? AAAA : A, class, record, q);
}

static DNSServiceErrorType my_query_with(DNSServiceRef *ref, DNSServiceFlags flags, uint32_t interface, const char *fullname,
                                         uint16_t type, uint16_t class, const DNSServiceAttributeRef attribute,
                                         DNSServiceQueryRecordReply reply, void *context) {
  query_t *q = record_query(fullname, type, (void *)reply, context);
  if (!q) return DNSServiceQueryRecordWithAttribute(ref, flags, interface, fullname, type, class, attribute, reply, context);
  return DNSServiceQueryRecord(ref, flags & ~kDNSServiceFlagsTimeout, kDNSServiceInterfaceIndexLocalOnly, "localhost.",
                               type == AAAA ? AAAA : A, class, record, q);
}

INTERPOSE(my_getaddrinfo, getaddrinfo)
INTERPOSE(my_address_info, DNSServiceGetAddrInfo)
INTERPOSE(my_query, DNSServiceQueryRecord)
INTERPOSE(my_query_with, DNSServiceQueryRecordWithAttribute)
