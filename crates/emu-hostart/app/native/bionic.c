// PROOF for simee#5573, not for merging. Android's C library, as far as C++'s runtime library uses it, over the
// Mac's. A name is only in `bionic_names` after a look at both sides' headers and documentation. DIRECT is for
// functions whose arguments, results, errno values and meaning are the same; ADAPTER for the rest. A name in
// neither list stays missing, and a call to it ends the run.
#if defined(__APPLE__) && defined(__aarch64__)
#include <ctype.h>
#include <dirent.h>
#include <errno.h>
#include <limits.h>
#include <locale.h>
#include <mach/mach.h>
#include <mach/mach_vm.h>
#include <math.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <strings.h>
#include <sys/ioctl.h>
#include <sys/random.h>
#include <sys/statvfs.h>
#include <sys/sysctl.h>
#include <wchar.h>
#include <wctype.h>
#include <xlocale.h>

static _Noreturn void unsupported(const char *function, const char *what, long value) {
  SAY("%s: %s %ld is not supported on the host", function, what, value);
  _exit(97);
}

// --- errno. Both count alike up to 34, but for 11. `__errno` is the host's own variable, so a function that fails
// with another number has it put right here.
static const uint8_t linux_errno[107] = {
  [11] = 35, [35] = 11, [36] = 115, [37] = 114, [38] = 88, [39] = 89, [40] = 90, [41] = 91, [42] = 92, [43] = 93, [44] = 94, [45] = 95, [46] = 96,
  [47] = 97, [48] = 98, [49] = 99, [50] = 100, [51] = 101, [52] = 102, [53] = 103, [54] = 104, [55] = 105, [56] = 106, [57] = 107, [58] = 108,
  [59] = 109, [60] = 110, [61] = 111, [62] = 40, [63] = 36, [64] = 112, [65] = 113, [66] = 39, [68] = 87, [69] = 122, [70] = 116, [71] = 66,
  [77] = 37, [78] = 38, [84] = 75, [89] = 125, [90] = 43, [91] = 42, [92] = 84, [94] = 74, [96] = 61, [100] = 71, [102] = 95, [104] = 131, [105] = 130};
static int linux_error(int e) {
  if (e >= 0 && e < 35 && e != 11) return e;
  if (e < 0 || e > 106 || !linux_errno[e]) unsupported("errno", "the Mac's number", e);
  return linux_errno[e];
}
static void put_errno(void) { errno = linux_error(errno); }
#define OR_ERRNO(type, bad, call) ({ type r_ = (call); if (bad) put_errno(); r_; })
#define INT(call) OR_ERRNO(int, r_ == -1, call)
#define LONG(call) OR_ERRNO(ssize_t, r_ == -1, call)
#define POINTER(type, call) OR_ERRNO(type, !r_, call)
static int *g_errno(void) { return &errno; }
// What Android calls each of its own numbers.
static const char *g_strerror_text(int e, char *b, size_t n) {
  if (e >= 0 && e < (int)(sizeof errno_names / sizeof *errno_names) && errno_names[e]) return errno_names[e];
  snprintf(b, n, "Unknown error %d", e);
  return b;
}
static int g_strerror_r(int e, char *b, size_t n) {
  char room[64];
  const char *t = g_strerror_text(e, room, sizeof room);
  if (strlcpy(b, t, n) >= n) return 34;
  return 0;
}
static char *g_gnu_strerror_r(int e, char *b, size_t n) { g_strerror_r(e, b, n); return b; }
static char *g_strerror(int e) { static _Thread_local char b[64], c[64]; strlcpy(c, g_strerror_text(e, b, sizeof b), sizeof c); return c; }

// --- Locales: Android has two, C and C.UTF-8, and its multibyte functions are UTF-8 in both.
static locale_t utf8;
struct g_locale { size_t most; };
#define G_GLOBAL ((struct g_locale *)-1l)
static _Thread_local struct g_locale *here = G_GLOBAL;
static _Atomic int global_utf8 = 1;
static int locale_known(const char *n) { return !*n || !strcmp(n, "C") || !strcmp(n, "POSIX") || !strcmp(n, "C.UTF-8") || !strcmp(n, "en_US.UTF-8"); }
static int locale_utf8(const char *n) { return !*n || !strcmp(n, "C.UTF-8") || !strcmp(n, "en_US.UTF-8"); }
static struct g_locale *g_newlocale(int mask, const char *name, struct g_locale *base) {
  if ((mask & ~0x1fff) || !name) { errno = EINVAL; return 0; }
  if (!locale_known(name)) { errno = ENOENT; return 0; }
  struct g_locale *l = malloc(sizeof *l);
  l->most = locale_utf8(name) ? 4 : 1;
  return l;
}
static void g_freelocale(struct g_locale *l) { free(l); }
static struct g_locale *g_uselocale(struct g_locale *l) { struct g_locale *old = here; if (l) here = l; return old; }
static char *g_setlocale(int category, const char *name) {
  if (category < 0 || category > 12) { errno = EINVAL; return 0; }
  if (name) {
    if (!locale_known(name)) { errno = ENOENT; return 0; }
    global_utf8 = locale_utf8(name);
  }
  return global_utf8 ? "C.UTF-8" : "C";
}
static size_t g_mb_cur_max(void) { return here == G_GLOBAL ? global_utf8 ? 4 : 1 : here->most; }
struct g_lconv { char *text[10]; uint8_t numbers[14]; };
static struct g_lconv *g_localeconv(void) {
  static struct g_lconv l = {{".", "", "", "", "", "", "", "", "", ""}, {255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255}};
  return &l;
}
#define WIDE_CLASS(name) static int g_##name##_l(uint32_t c, void *l) { return name##_l((wint_t)c, utf8); }
WIDE_CLASS(iswalpha) WIDE_CLASS(iswblank) WIDE_CLASS(iswcntrl) WIDE_CLASS(iswdigit) WIDE_CLASS(iswlower) WIDE_CLASS(iswprint)
WIDE_CLASS(iswpunct) WIDE_CLASS(iswspace) WIDE_CLASS(iswupper) WIDE_CLASS(iswxdigit)
static uint32_t g_towlower_l(uint32_t c, void *l) { return (uint32_t)towlower_l((wint_t)c, utf8); }
static uint32_t g_towupper_l(uint32_t c, void *l) { return (uint32_t)towupper_l((wint_t)c, utf8); }
static int g_strcoll_l(const char *a, const char *b, void *l) { return strcmp(a, b); }
static size_t g_strxfrm_l(char *a, const char *b, size_t n, void *l) { return strlcpy(a, b, n); }
static int g_wcscoll_l(const wchar_t *a, const wchar_t *b, void *l) { for (; *a && *a == *b; a++, b++) {} return *(uint32_t *)a < *(uint32_t *)b ? -1 : *(uint32_t *)a > *(uint32_t *)b; }
static size_t g_wcsxfrm_l(wchar_t *a, const wchar_t *b, size_t n, void *l) { return wcslcpy(a, b, n); }
static size_t g_strftime_l(char *b, size_t n, const char *f, const struct tm *t, void *l) { return strftime_l(b, n, f, t, LC_C_LOCALE); }
static int g_toupper_l(int c, void *l) { return c >= 'a' && c <= 'z' ? c - 32 : c; }
static int g_tolower_l(int c, void *l) { return c >= 'A' && c <= 'Z' ? c + 32 : c; }

// --- UTF-8 a byte at a time. The state is Android's: the bytes of a character not yet complete.
struct g_state { uint8_t seen[4], unused[4]; };
static size_t g_mbrtowc(uint32_t *out, const char *text, size_t n, struct g_state *st) {
  static _Thread_local struct g_state own;
  if (!st) st = &own;
  const uint8_t *s = (const uint8_t *)text;
  if (!s) { s = (const uint8_t *)""; n = 1; out = 0; }
  if (!n) return (size_t)-2;
  int had = st->seen[0] ? st->seen[1] ? st->seen[2] ? 3 : 2 : 1 : 0;
  if (!had && *s < 0x80) { if (out) *out = *s; return *s != 0; }
  uint8_t first = had ? st->seen[0] : *s;
  int length = first >= 0xc0 && first < 0xe0 ? 2 : first >= 0xe0 && first < 0xf0 ? 3 : first >= 0xf0 && first < 0xf8 ? 4 : 0;
  size_t took = 0;
  while (length && had < length && took < n) {
    if (had && (s[took] & 0xc0) != 0x80) { length = 0; break; }
    st->seen[had++] = s[took++];
  }
  if (length && had < length) return (size_t)-2;
  uint32_t c = 0;
  if (length) {
    c = first & (0x7f >> length);
    for (int i = 1; i < length; i++) c = c << 6 | (st->seen[i] & 0x3f);
  }
  *st = (struct g_state){{0}, {0}};
  if (!length || c < (length == 2 ? 0x80u : length == 3 ? 0x800u : 0x10000u) || (c >= 0xd800 && c < 0xe000) || c > 0x10ffff) { errno = 84; return (size_t)-1; }
  if (out) *out = c;
  return took;
}
static size_t g_mbrlen(const char *s, size_t n, struct g_state *st) { static _Thread_local struct g_state own; return g_mbrtowc(0, s, n, st ? st : &own); }
static int g_mbtowc(uint32_t *out, const char *s, size_t n) {
  static _Thread_local struct g_state st;
  if (!s) { st = (struct g_state){{0}, {0}}; return 0; }
  size_t r = g_mbrtowc(out, s, n, &st);
  if (r == (size_t)-2) { st = (struct g_state){{0}, {0}}; errno = 84; }
  return (ssize_t)r < 0 ? -1 : (int)r;
}
static size_t g_wcrtomb(char *s, uint32_t c, struct g_state *st) {
  static _Thread_local struct g_state own;
  if (!st) st = &own;
  if (!s) { *st = (struct g_state){{0}, {0}}; return 1; }
  if (st->seen[0]) { *st = (struct g_state){{0}, {0}}; errno = 84; return (size_t)-1; }
  if (c < 0x80) { *s = (char)c; return 1; }
  if (c > 0x1fffff) { errno = 84; return (size_t)-1; }
  int n = c < 0x800 ? 2 : c < 0x10000 ? 3 : 4;
  for (int i = n - 1; i; i--, c >>= 6) s[i] = (char)(0x80 | (c & 0x3f));
  *s = (char)((0xf00 >> n & 0xff) | c);
  return (size_t)n;
}
static size_t g_mbsnrtowcs(uint32_t *out, const char **from, size_t bytes, size_t room, struct g_state *st) {
  static _Thread_local struct g_state own;
  if (!st) st = &own;
  const char *s = *from;
  size_t n = 0;
  for (; !out || n < room; n++) {
    uint32_t c;
    if (!bytes) break;
    size_t r = g_mbrtowc(&c, s, bytes, st);
    if (r == (size_t)-1) { if (out) *from = s; return r; }
    if (r == (size_t)-2) { s += bytes; break; }
    if (out) out[n] = c;
    if (!r) { if (out) *from = 0; return n; }
    s += r;
    bytes -= r;
  }
  if (out) *from = s;
  return n;
}
static size_t g_mbsrtowcs(uint32_t *out, const char **from, size_t room, struct g_state *st) { return g_mbsnrtowcs(out, from, SIZE_MAX, room, st); }
static size_t g_wcsnrtombs(char *out, const uint32_t **from, size_t chars, size_t room, struct g_state *st) {
  const uint32_t *s = *from;
  size_t n = 0;
  for (; chars; chars--, s++) {
    char b[4];
    size_t r = g_wcrtomb(b, *s, st);
    if (r == (size_t)-1) { if (out) *from = s; return r; }
    if (out && n + r > room) break;
    if (out) memcpy(out + n, b, r);
    if (!*s) { if (out) *from = 0; return n; }
    n += r;
  }
  if (out) *from = s;
  return n;
}
static size_t g_wcsrtombs(char *out, const uint32_t **from, size_t room, struct g_state *st) { return g_wcsnrtombs(out, from, SIZE_MAX, room, st); }
static uint32_t g_btowc(int c) { return c >= 0 && c < 0x80 ? (uint32_t)c : ~0u; }
static int g_wctob(uint32_t c) { return c < 0x80 ? (int)c : -1; }

// --- Numbers. The Mac's own follow the process's locale, and its strtol says EINVAL for no number at all.
#define TEXT_TO(type, name, call) static type g_##name { int before = errno; errno = 0; type r = call; if (errno != ERANGE && !(errno == EINVAL && (base < 0 || base == 1 || base > 36))) errno = before; return r; }
TEXT_TO(long long, strtoll(const char *s, char **end, int base), strtoll_l(s, end, base, LC_C_LOCALE))
TEXT_TO(unsigned long long, strtoull(const char *s, char **end, int base), strtoull_l(s, end, base, LC_C_LOCALE))
TEXT_TO(long long, wcstoll(const wchar_t *s, wchar_t **end, int base), wcstoll_l(s, end, base, utf8))
TEXT_TO(unsigned long long, wcstoull(const wchar_t *s, wchar_t **end, int base), wcstoull_l(s, end, base, utf8))
static double g_strtod(const char *s, char **end) { return strtod_l(s, end, LC_C_LOCALE); }
static float g_strtof(const char *s, char **end) { return strtof_l(s, end, LC_C_LOCALE); }
static double g_wcstod(const wchar_t *s, wchar_t **end) { return wcstod_l(s, end, utf8); }
static float g_wcstof(const wchar_t *s, wchar_t **end) { return wcstof_l(s, end, utf8); }
static quad strtold_(const char *s, char **end) { int range; quad q = quad_parse(s, end, &range); if (range) errno = ERANGE; return q; }
static quad wcstold_(const wchar_t *s, wchar_t **end) {
  size_t n = wcslen(s);
  char *narrow = malloc(n + 1), *stop;
  for (size_t i = 0; i <= n; i++) narrow[i] = (uint32_t)s[i] < 0x80 ? (char)s[i] : 1;
  quad q = strtold_(narrow, &stop);
  if (end) *end = (wchar_t *)s + (stop - narrow);
  free(narrow);
  return q;
}
// A long double's answer goes in q0, where the Mac's compiler has only a double's.
typedef struct { __attribute__((vector_size(16))) uint64_t v; } in_q0;
static in_q0 q0(quad q) { in_q0 r; memcpy(&r, &q, 16); return r; }
static in_q0 g_strtold(const char *s, char **end) { return q0(strtold_(s, end)); }
static in_q0 g_wcstold(const wchar_t *s, wchar_t **end) { return q0(wcstold_(s, end)); }

// --- printf and scanf. The arguments are laid out again as the Mac's va_list, eight bytes each, and the text is read
// for what each one is.
#define MOST 64
static int render(int wide, const void *format, struct arguments *a, void **out) {
  size_t length = wide ? wcslen(format) : strlen(format), n = 0, room = length + 256;
  uint32_t *f = calloc(length + 1, 4), *o = calloc(room, 4);
  for (size_t i = 0; i < length; i++) f[i] = wide ? ((uint32_t *)format)[i] : ((uint8_t *)format)[i];
  uint64_t slot[MOST];
  char *made[MOST], number[32], text[64];
  int slots = 0, mades = 0, error = errno;
  for (const uint32_t *p = f; *p; p++) {
    if (n + 128 > room) o = realloc(o, (room *= 2) * 4);
    if (*p != '%') { o[n++] = *p; continue; }
    if (*++p == '%') { o[n++] = '%'; o[n++] = '%'; continue; }
    if (slots >= MOST) unsupported("printf", "more arguments than", MOST);
    for (const uint32_t *d = p; *d; d++) { if (*d == '$') unsupported("printf", "a numbered argument,", (long)*p - '0'); if (*d < '0' || *d > '9') break; }
    struct spec s = {.precision = -1};
    for (;; p++) {
      if (*p == '-') s.left = 1; else if (*p == '+') s.plus = 1; else if (*p == ' ') s.space = 1; else if (*p == '#') s.alternate = 1;
      else if (*p == '0') s.zero = 1; else if (*p != '\'') break;
    }
    if (*p == '*') { s.width = (int)next_int(a); p++; if (s.width < 0) { s.left = 1; s.width = -s.width; } }
    else while (*p >= '0' && *p <= '9') s.width = s.width * 10 + (int)*p++ - '0';
    if (*p == '.') {
      s.precision = 0;
      if (*++p == '*') { s.precision = (int)next_int(a); p++; }
      else while (*p >= '0' && *p <= '9') s.precision = s.precision * 10 + (int)*p++ - '0';
    }
    int size = 8 * 4, quads = 0, longs = 0;
    for (;; p++) {
      if (*p == 'h') size /= 2; else if (*p == 'l' || *p == 'j' || *p == 'z' || *p == 't' || *p == 'q') { size = 64; longs = 1; }
      else if (*p == 'L') { size = 64; quads = 1; } else break;
    }
    s.letter = (int)*p;
    const char *letter = text;
    uint64_t v;
    int shift = 64 - size;
    if (strchr("di", (int)*p) && *p) { v = next_int(a); v = (uint64_t)((int64_t)(v << shift) >> shift); snprintf(text, sizeof text, "ll%c", (char)*p); }
    else if (strchr("ouxX", (int)*p) && *p) { v = next_int(a) << shift >> shift; snprintf(text, sizeof text, "ll%c", (char)*p); }
    else if (*p == 'c' || *p == 'C') { v = (uint32_t)next_int(a); letter = longs || *p == 'C' ? "lc" : "c"; }
    else if (*p == 's' || *p == 'S') { v = next_int(a); letter = longs || *p == 'S' ? "ls" : "s"; }
    else if (*p == 'p') { v = next_int(a); letter = "p"; }
    else if (*p == 'm') { v = (uint64_t)(made[mades++] = strdup(g_strerror_text(error, text, sizeof text))); letter = "s"; }
    else if (strchr("aAeEfFgG", (int)*p) && *p) {
      if (quads) {
        v = (uint64_t)(made[mades++] = quad_text(next_quad(a), s));
        letter = "s";
        s = (struct spec){.precision = -1};
      } else { double d = next_double(a); memcpy(&v, &d, 8); snprintf(text, sizeof text, "%c", (char)*p); }
    } else unsupported("printf", "the conversion", (long)*p);
    slot[slots++] = v;
    o[n++] = '%';
    if (s.left) o[n++] = '-';
    if (s.plus) o[n++] = '+';
    if (s.space) o[n++] = ' ';
    if (s.alternate) o[n++] = '#';
    if (s.zero) o[n++] = '0';
    char tail[64];
    snprintf(number, sizeof number, s.width ? "%d" : "", s.width);
    snprintf(tail, sizeof tail, "%s%s", number, "");
    if (s.precision >= 0) snprintf(tail + strlen(tail), 16, ".%d", s.precision);
    strlcat(tail, letter, sizeof tail);
    for (char *c = tail; *c; c++) o[n++] = (uint8_t)*c;
  }
  o[n] = 0;
  va_list list = (va_list)slot;
  int r;
  errno = 0;
  if (wide) {
    wchar_t *b = 0;
    room = 256;
    do { room *= 2; b = realloc(b, room * 4); r = vswprintf_l(b, room, utf8, (wchar_t *)o, list); } while (r < 0 && errno != EILSEQ && room < 1 << 28);
    *out = b;
  } else {
    char *narrow = malloc(n + 1);
    for (size_t i = 0; i <= n; i++) narrow[i] = (char)o[i];
    r = vasprintf_l((char **)out, utf8, narrow, list);
    free(narrow);
    if (r < 0) *out = 0;
  }
  if (r < 0) put_errno(); else errno = error;
  while (mades) free(made[--mades]);
  free(f);
  free(o);
  return r;
}
static int g_vsnprintf(char *b, size_t n, const char *f, struct arguments *a) {
  void *t;
  int r = render(0, f, a, &t);
  if (r >= 0 && n) { size_t k = (size_t)r < n ? (size_t)r : n - 1; memcpy(b, t, k); b[k] = 0; }
  free(t);
  return r;
}
static int g_vasprintf(char **out, const char *f, struct arguments *a) { return render(0, f, a, (void **)out); }
// Android's first three files were an array once, and a library built for Android 5 still says &__sF[2].
static struct { char private[152]; } g_sF[3];
static FILE *file(void *f) {
  size_t i = (size_t)((char *)f - (char *)g_sF);
  return i < sizeof g_sF ? (FILE *[]){stdin, stdout, stderr}[i / sizeof *g_sF] : f;
}
static int g_vfprintf(void *f, const char *format, struct arguments *a) {
  void *t;
  int r = render(0, format, a, &t);
  if (r >= 0 && fwrite(t, 1, (size_t)r, file(f)) != (size_t)r) { put_errno(); r = -1; }
  free(t);
  return r;
}
static int g_vswprintf(wchar_t *b, size_t n, const wchar_t *f, struct arguments *a) {
  void *t;
  int r = render(1, f, a, &t);
  if (r >= 0 && n) { size_t k = (size_t)r < n ? (size_t)r : n - 1; memcpy(b, t, k * 4); b[k] = 0; }
  free(t);
  if (r >= 0 && (size_t)r >= n) { errno = 75; return -1; }
  return r;
}
// Every argument is an address, which the Mac takes as it is, but a long double's: the text it covers is found with
// two %n and read here.
static int g_vsscanf(const char *text, const char *format, struct arguments *a) {
  size_t length = strlen(format), n = 0;
  char *o = malloc(length * 5 + 16);
  uint64_t slot[MOST];
  struct { quad *to; int from, till; } quads[MOST];
  int slots = 0, count = 0;
  for (const char *p = format; *p; p++) {
    if (*p != '%') { o[n++] = *p; continue; }
    if (slots + 3 >= MOST) unsupported("scanf", "more arguments than", MOST);
    const char *q = p + 1;
    int skip = *q == '*', big = 0;
    if (skip) q++;
    const char *width = q;
    while (*q >= '0' && *q <= '9') q++;
    if (*q == '$' || *q == 'm') unsupported("scanf", "the modifier", *q);
    const char *size = q;
    while (*q && strchr("hljztqL", *q)) big |= *q++ == 'L';
    if (*q == '%') { o[n++] = '%'; o[n++] = '%'; p = q; continue; }
    if (big && *q && strchr("aAeEfFgG", *q)) {
      n += (size_t)sprintf(o + n, " %%n%%*%.*sl%c%%n", (int)(size - width), width, *q);
      if (!skip) {
        quads[count].to = (quad *)next_int(a);
        quads[count].till = -1;
        slot[slots++] = (uint64_t)&quads[count].from;
        slot[slots++] = (uint64_t)&quads[count++].till;
      } else unsupported("scanf", "a skipped long double", 0);
      p = q;
      continue;
    }
    if (*q == '[') { q++; if (*q == '^') q++; if (*q == ']') q++; while (*q && *q != ']') q++; }
    if (!*q) break;
    memcpy(o + n, p, (size_t)(q - p) + 1);
    n += (size_t)(q - p) + 1;
    if (!skip) slot[slots++] = next_int(a);
    p = q;
  }
  o[n] = 0;
  int r = vsscanf_l(text, utf8, o, (va_list)slot), found = 0;
  for (int i = 0; i < count && quads[i].till >= 0; i++, found++) {
    char *copy = strndup(text + quads[i].from, (size_t)(quads[i].till - quads[i].from));
    int range;
    *quads[i].to = quad_parse(copy, 0, &range);
    free(copy);
  }
  free(o);
  return r < 0 && !found ? r : (r < 0 ? 0 : r) + found;
}
#define WITH(fixed) struct arguments a = after(r, stack, fixed)
VARIADIC(g_snprintf) { WITH(3); r->result = g_vsnprintf((char *)r->x[0], r->x[1], (char *)r->x[2], &a); }
VARIADIC(g_sprintf) { WITH(2); r->result = g_vsnprintf((char *)r->x[0], SIZE_MAX, (char *)r->x[1], &a); }
VARIADIC(g_asprintf) { WITH(2); r->result = g_vasprintf((char **)r->x[0], (char *)r->x[1], &a); }
VARIADIC(g_fprintf) { WITH(2); r->result = g_vfprintf((void *)r->x[0], (char *)r->x[1], &a); }
VARIADIC(g_printf) { WITH(1); r->result = g_vfprintf(stdout, (char *)r->x[0], &a); }
VARIADIC(g_swprintf) { WITH(3); r->result = g_vswprintf((wchar_t *)r->x[0], r->x[1], (wchar_t *)r->x[2], &a); }
VARIADIC(g_sscanf) { WITH(2); r->result = g_vsscanf((char *)r->x[0], (char *)r->x[1], &a); }

// --- The log, which is this process's error output here. The Mac's own system log is not for an app's lines.
static void log_line(int priority, const char *tag, const char *text) { fprintf(stderr, "%c %s: %s\n", priority >= 0 && priority < 8 ? "  VDIWEF"[priority] : '?', tag ? tag : "", text); }
static int g_log_write(int priority, const char *tag, const char *text) { log_line(priority, tag, text); return 1; }
static int g_log_vprint(int priority, const char *tag, const char *f, struct arguments *a) {
  void *t;
  if (render(0, f, a, &t) >= 0) log_line(priority, tag, t);
  free(t);
  return 1;
}
VARIADIC(g_log_print) { WITH(3); r->result = g_log_vprint((int)r->x[0], (char *)r->x[1], (char *)r->x[2], &a); }
VARIADIC(g_syslog) { WITH(2); r->result = g_log_vprint(((int[]){7, 7, 6, 6, 5, 4, 4, 3})[r->x[0] & 7], "syslog", (char *)r->x[1], &a); }
static void g_openlog(const char *tag, int option, int facility) {}
static void g_closelog(void) {}

// --- Ending.
static _Atomic(const char *) abort_message;
static void g_set_abort_message(const char *m) { if (m) abort_message = strdup(m); }
static _Noreturn void g_abort(void) {
  const char *m = abort_message;
  SAY("a library called abort: %s", m ? m : "it gave no reason");
  _exit(97);
}

// --- Threads. Android's objects are smaller than the Mac's, and start as zeros without a call, so each holds the
// address of a Mac one made at its first use. Two threads may race for that: one address wins.
static _Atomic(void *) *cell(void *object) { return (_Atomic(void *) *)(((uintptr_t)object + 15) & ~7ull); }
static void *host_object(void *object, void *(*make)(int), void (*drop)(void *)) {
  void *had = atomic_load_explicit(cell(object), memory_order_acquire);
  if (had) return had;
  int state = *(int *)object;
  if (state == 0xffff) unsupported("pthread", "an object that was destroyed,", (long)object);
  void *made = make(state);
  if (atomic_compare_exchange_strong(cell(object), &had, made)) return made;
  drop(made);
  return had;
}
static void *make_mutex(int state) {
  static const int types[] = {PTHREAD_MUTEX_NORMAL, PTHREAD_MUTEX_RECURSIVE, PTHREAD_MUTEX_ERRORCHECK, PTHREAD_MUTEX_NORMAL};
  pthread_mutexattr_t a;
  pthread_mutexattr_init(&a);
  pthread_mutexattr_settype(&a, types[state >> 14 & 3]);
  pthread_mutex_t *m = malloc(sizeof *m);
  pthread_mutex_init(m, &a);
  pthread_mutexattr_destroy(&a);
  return m;
}
static void drop_mutex(void *m) { pthread_mutex_destroy(m); free(m); }
static void *make_cond(int state) { pthread_cond_t *c = malloc(sizeof *c); pthread_cond_init(c, 0); return c; }
static void drop_cond(void *c) { pthread_cond_destroy(c); free(c); }
static void *make_rwlock(int state) { pthread_rwlock_t *l = malloc(sizeof *l); pthread_rwlock_init(l, 0); return l; }
static void drop_rwlock(void *l) { pthread_rwlock_destroy(l); free(l); }
#define MUTEX(m) ((pthread_mutex_t *)host_object(m, make_mutex, drop_mutex))
#define COND(c) ((pthread_cond_t *)host_object(c, make_cond, drop_cond))
#define RWLOCK(l) ((pthread_rwlock_t *)host_object(l, make_rwlock, drop_rwlock))
static int start_object(void *object, int state) { *(int *)object = state; atomic_store(cell(object), 0); return 0; }
#define END_OBJECT(object, destroy) \
  void *had = atomic_load(cell(object)); \
  int e = had ? destroy(had) : 0; \
  if (e) return linux_error(e); \
  free(had); \
  atomic_store(cell(object), 0); \
  *(int *)object = 0xffff; \
  return 0
static int g_mutexattr_init(long *a) { *a = 0; return 0; }
static int g_mutexattr_destroy(long *a) { *a = -1; return 0; }
static int g_mutexattr_settype(long *a, int type) { if (type < 0 || type > 2) return EINVAL; *a = (*a & ~15l) | type; return 0; }
static int g_mutex_init(void *m, const long *a) {
  if (a && (*a & ~15l)) unsupported("pthread_mutex_init", "the attributes", *a);
  return start_object(m, a ? (int)(*a & 3) << 14 : 0);
}
static int g_mutex_destroy(void *m) { END_OBJECT(m, pthread_mutex_destroy); }
static int g_mutex_lock(void *m) { return linux_error(pthread_mutex_lock(MUTEX(m))); }
static int g_mutex_trylock(void *m) { return linux_error(pthread_mutex_trylock(MUTEX(m))); }
static int g_mutex_unlock(void *m) { return linux_error(pthread_mutex_unlock(MUTEX(m))); }
static int host_clock(int clock) {
  // Java's System.nanoTime() is CLOCK_MONOTONIC on a Mac, which goes on while the machine sleeps; Android's stops.
  static const int clocks[] = {CLOCK_REALTIME, CLOCK_MONOTONIC, CLOCK_PROCESS_CPUTIME_ID, CLOCK_THREAD_CPUTIME_ID, CLOCK_MONOTONIC_RAW, CLOCK_REALTIME, CLOCK_MONOTONIC, CLOCK_MONOTONIC};
  return clock >= 0 && clock < 8 ? clocks[clock] : -1;
}
static int g_clock_gettime(int clock, struct timespec *t) { int c = host_clock(clock); if (c < 0) { errno = EINVAL; return -1; } return clock_gettime((clockid_t)c, t); }
static int g_clock_getres(int clock, struct timespec *t) { int c = host_clock(clock); if (c < 0) { errno = EINVAL; return -1; } return clock_getres((clockid_t)c, t); }
static int g_condattr_init(long *a) { *a = 0; return 0; }
static int g_condattr_destroy(long *a) { *a = -1; return 0; }
static int g_condattr_setclock(long *a, int clock) { if (clock > 1 || clock < 0) return EINVAL; *a = (*a & ~2l) | clock << 1; return 0; }
static int g_cond_init(void *c, const long *a) {
  if (a && (*a & 1)) unsupported("pthread_cond_init", "the attributes", *a);
  return start_object(c, a ? (int)*a : 0);
}
static int g_cond_destroy(void *c) { END_OBJECT(c, pthread_cond_destroy); }
static int g_cond_signal(void *c) { return linux_error(pthread_cond_signal(COND(c))); }
static int g_cond_broadcast(void *c) { return linux_error(pthread_cond_broadcast(COND(c))); }
static int g_cond_wait(void *c, void *m) { return linux_error(pthread_cond_wait(COND(c), MUTEX(m))); }
static int g_cond_clockwait(void *c, void *m, int clock, const struct timespec *until) {
  if (!until) return g_cond_wait(c, m);
  if (until->tv_nsec < 0 || until->tv_nsec > 999999999) return EINVAL;
  if (clock == 0) return linux_error(pthread_cond_timedwait(COND(c), MUTEX(m), until));
  struct timespec now;
  if (g_clock_gettime(clock, &now)) return EINVAL;
  int64_t left = (until->tv_sec - now.tv_sec) * 1000000000ll + until->tv_nsec - now.tv_nsec;
  if (left <= 0) return 110;
  struct timespec wait = {left / 1000000000, left % 1000000000};
  return linux_error(pthread_cond_timedwait_relative_np(COND(c), MUTEX(m), &wait));
}
static int g_cond_timedwait(void *c, void *m, const struct timespec *until) { return g_cond_clockwait(c, m, *(int *)c >> 1 & 1, until); }
static int g_rwlock_init(void *l, const long *a) { if (a && *a) unsupported("pthread_rwlock_init", "the attributes", *a); return start_object(l, 0); }
static int g_rwlock_destroy(void *l) { END_OBJECT(l, pthread_rwlock_destroy); }
static int g_rwlock_rdlock(void *l) { return linux_error(pthread_rwlock_rdlock(RWLOCK(l))); }
static int g_rwlock_wrlock(void *l) { return linux_error(pthread_rwlock_wrlock(RWLOCK(l))); }
static int g_rwlock_tryrdlock(void *l) { return linux_error(pthread_rwlock_tryrdlock(RWLOCK(l))); }
static int g_rwlock_trywrlock(void *l) { return linux_error(pthread_rwlock_trywrlock(RWLOCK(l))); }
static int g_rwlock_unlock(void *l) { return linux_error(pthread_rwlock_unlock(RWLOCK(l))); }
static int g_once(_Atomic int *once, void (*run)(void)) {
  static pthread_mutex_t m = PTHREAD_MUTEX_INITIALIZER;
  static pthread_cond_t done = PTHREAD_COND_INITIALIZER;
  int seen = atomic_load_explicit(once, memory_order_acquire);
  if (seen == 2) return 0;
  seen = 0;
  if (atomic_compare_exchange_strong(once, &seen, 1)) {
    run();
    pthread_mutex_lock(&m);
    atomic_store(once, 2);
    pthread_cond_broadcast(&done);
    pthread_mutex_unlock(&m);
    return 0;
  }
  pthread_mutex_lock(&m);
  while (atomic_load(once) != 2) pthread_cond_wait(&done, &m);
  pthread_mutex_unlock(&m);
  return 0;
}
// Android's keys have their top bit set, so that 0 is no key.
static int g_key_create(int *key, void (*end)(void *)) {
  pthread_key_t k;
  int e = pthread_key_create(&k, end);
  if (!e) *key = (int)(k | 1u << 31);
  return linux_error(e);
}
#define KEY(k) ((pthread_key_t)((unsigned)(k) & 0x7fffffff))
static int g_key_delete(int k) { return k >= 0 ? EINVAL : linux_error(pthread_key_delete(KEY(k))); }
static void *g_getspecific(int k) { return k >= 0 ? 0 : pthread_getspecific(KEY(k)); }
static int g_setspecific(int k, const void *v) { return k >= 0 ? EINVAL : linux_error(pthread_setspecific(KEY(k), v)); }
struct g_attr { uint32_t flags; void *stack; size_t stack_size, guard_size; int32_t policy, priority; char unused[16]; };
#define STACK (1024 * 1024 - 16384) // Android's own, less the signal stack. The Mac's default is half of it.
static int g_attr_init(struct g_attr *a) { *a = (struct g_attr){.stack_size = STACK, .guard_size = 4096}; return 0; }
static int g_attr_destroy(struct g_attr *a) { memset(a, 0x42, sizeof *a); return 0; }
static int g_attr_setdetachstate(struct g_attr *a, int s) { if (s != 0 && s != 1) return EINVAL; a->flags = (a->flags & ~1u) | (uint32_t)s; return 0; }
static int g_attr_setstacksize(struct g_attr *a, size_t n) { if (n < 16384) return EINVAL; a->stack_size = n; return 0; }
static int g_pthread_create(pthread_t *t, const struct g_attr *g, void *(*run)(void *), void *arg) {
  if (g && ((g->flags & ~1u) || g->stack || g->policy || g->priority)) unsupported("pthread_create", "the attributes", g->flags);
  pthread_attr_t a;
  pthread_attr_init(&a);
  size_t stack = g ? g->stack_size : STACK;
  pthread_attr_setstacksize(&a, (stack + PAGE - 1) & ~(PAGE - 1));
  pthread_attr_setdetachstate(&a, g && (g->flags & 1) ? PTHREAD_CREATE_DETACHED : PTHREAD_CREATE_JOINABLE);
  int e = pthread_create(t, &a, run, arg);
  pthread_attr_destroy(&a);
  return linux_error(e);
}
static int g_pthread_join(pthread_t t, void **r) { return linux_error(pthread_join(t, r)); }
static int g_pthread_setname_np(pthread_t t, const char *name) {
  if (strlen(name) > 15) return ERANGE;
  // The Mac names only the calling thread: another's isn't found, as when Android can't open its file in /proc.
  return pthread_equal(t, pthread_self()) ? linux_error(pthread_setname_np(name)) : ENOENT;
}
extern void _tlv_atexit(void (*)(void *), void *); // the Mac's own, before the keys' destructors as on Android
static int g_thread_atexit(void (*f)(void *), void *p, void *dso) { _tlv_atexit(f, p); return 0; }

// Futexes: each waiter is in a list, of 64 by address.
struct waiter { const void *word; int woken; struct waiter *next; };
static struct { pthread_mutex_t m; pthread_cond_t c; struct waiter *first; } beds[64];
static long futex(_Atomic uint32_t *word, int op, uint32_t value, const struct timespec *left, uint32_t mask) {
  int kind = op & 127, i = (int)((uintptr_t)word >> 2 & 63);
  long r = 0;
  if (kind == 1) {
    pthread_mutex_lock(&beds[i].m);
    for (struct waiter *w = beds[i].first; w && r < (long)(int)value; w = w->next) if (w->word == word && !w->woken) { w->woken = 1; r++; }
    if (r) pthread_cond_broadcast(&beds[i].c);
    pthread_mutex_unlock(&beds[i].m);
    return r;
  }
  if (kind != 0 && !(kind == 9 && mask == ~0u && !left)) unsupported("futex", "the operation", op);
  struct timespec now, until;
  clock_gettime(CLOCK_REALTIME, &now);
  if (left) {
    int64_t ns = now.tv_nsec + left->tv_nsec;
    until = (struct timespec){now.tv_sec + left->tv_sec + ns / 1000000000, ns % 1000000000};
  }
  pthread_mutex_lock(&beds[i].m);
  if (atomic_load(word) != value) { errno = 11; r = -1; }
  else {
    struct waiter me = {(void *)word, 0, beds[i].first}, **at = &beds[i].first;
    beds[i].first = &me;
    while (!me.woken && !r) if (left) { if (pthread_cond_timedwait(&beds[i].c, &beds[i].m, &until) == ETIMEDOUT) r = -1; } else pthread_cond_wait(&beds[i].c, &beds[i].m);
    if (me.woken) r = 0; else errno = 110;
    while (*at != &me) at = &(*at)->next;
    *at = me.next;
  }
  pthread_mutex_unlock(&beds[i].m);
  return r;
}
static int g_gettid(void) { uint64_t id; pthread_threadid_np(0, &id); return (int)id; }
VARIADIC(g_syscall) {
  uint64_t *x = r->x;
  switch (x[0]) {
    case 98: r->result = futex((void *)x[1], (int)x[2], (uint32_t)x[3], (void *)x[4], (uint32_t)x[6]); break;
    case 135: { // rt_sigprocmask, but only as the C++ unwinder uses it: an impossible `how` asks whether an address can be read
      uint64_t b;
      mach_vm_size_t n = 0;
      if ((int)x[1] != -1 || x[3]) unsupported("rt_sigprocmask", "how", (long)(int)x[1]);
      errno = mach_vm_read_overwrite(mach_task_self(), x[2], 8, (mach_vm_address_t)&b, &n) == KERN_SUCCESS ? EINVAL : EFAULT;
      r->result = -1;
      break;
    }
    case 178: r->result = g_gettid(); break;
    case 278: arc4random_buf((void *)x[1], x[2]); r->result = (int64_t)x[2]; break;
    default: unsupported("syscall", "the number", (long)x[0]);
  }
}

// --- Files. Flags, `*at` directories and structures differ.
static int open_flags(int f) {
  static const struct { int android, mac; } pairs[] = {{0x40, O_CREAT}, {0x80, O_EXCL}, {0x100, O_NOCTTY}, {0x200, O_TRUNC}, {0x400, O_APPEND}, {0x800, O_NONBLOCK},
    {0x4000, O_DIRECTORY}, {0x8000, O_NOFOLLOW}, {0x20000, 0}, {0x80000, O_CLOEXEC}, {0x101000, O_SYNC}, {0x1000, O_DSYNC}};
  int out = f & 3, left = f & ~3;
  for (size_t i = 0; i < sizeof pairs / sizeof *pairs; i++) if ((left & pairs[i].android) == pairs[i].android) { out |= pairs[i].mac; left &= ~pairs[i].android; }
  if (left) unsupported("open", "the flags", left);
  return out;
}
#define AT(fd) ((fd) == -100 ? AT_FDCWD : (fd))
static int at_flags(int f, int removes) {
  int left = f & ~(0x100 | (removes ? 0x200 : 0));
  if (left) unsupported("a file function", "the flags", left);
  return (f & 0x100 ? AT_SYMLINK_NOFOLLOW : 0) | (f & 0x200 ? AT_REMOVEDIR : 0);
}
// Variadic on Android, where that makes no difference to a caller with one more integer.
static int g_open(const char *p, int f, int mode) { return INT(open(p, open_flags(f), mode)); }
static int g_openat(int d, const char *p, int f, int mode) { return INT(openat(AT(d), p, open_flags(f), mode)); }
struct g_stat { uint64_t dev, ino; uint32_t mode, nlink, uid, gid; uint64_t rdev, pad; int64_t size; int32_t blksize, pad2; int64_t blocks; struct timespec a, m, c; uint32_t unused[2]; };
_Static_assert(sizeof(struct g_stat) == 128, "Android's struct stat");
static int put_stat(int r, const struct stat *s, struct g_stat *g) {
  if (r) { put_errno(); return r; }
  *g = (struct g_stat){.dev = (uint32_t)s->st_dev, .ino = s->st_ino, .mode = s->st_mode, .nlink = s->st_nlink, .uid = s->st_uid, .gid = s->st_gid, .rdev = (uint32_t)s->st_rdev,
    .size = s->st_size, .blksize = s->st_blksize, .blocks = s->st_blocks, .a = s->st_atimespec, .m = s->st_mtimespec, .c = s->st_ctimespec};
  return 0;
}
static int g_stat(const char *p, struct g_stat *g) { struct stat s; return put_stat(stat(p, &s), &s, g); }
static int g_lstat(const char *p, struct g_stat *g) { struct stat s; return put_stat(lstat(p, &s), &s, g); }
static int g_fstat(int f, struct g_stat *g) { struct stat s; return put_stat(fstat(f, &s), &s, g); }
static int g_fstatat(int d, const char *p, struct g_stat *g, int f) { struct stat s; return put_stat(fstatat(AT(d), p, &s, at_flags(f, 0)), &s, g); }
struct g_statvfs { uint64_t bsize, frsize, blocks, bfree, bavail, files, ffree, favail, fsid, flag, namemax; uint32_t unused[6]; };
_Static_assert(sizeof(struct g_statvfs) == 112, "Android's struct statvfs");
static int g_statvfs(const char *p, struct g_statvfs *g) {
  struct statvfs s;
  if (statvfs(p, &s)) { put_errno(); return -1; }
  *g = (struct g_statvfs){s.f_bsize, s.f_frsize, s.f_blocks, s.f_bfree, s.f_bavail, s.f_files, s.f_ffree, s.f_favail, s.f_fsid, s.f_flag & 3, s.f_namemax, {0}};
  return 0;
}
struct g_dirent { uint64_t ino; int64_t off; uint16_t reclen; uint8_t type; char name[256]; };
struct g_dir { DIR *dir; struct g_dirent entry; };
static struct g_dir *put_dir(DIR *d) { if (!d) { put_errno(); return 0; } struct g_dir *g = calloc(1, sizeof *g); g->dir = d; return g; }
static struct g_dir *g_opendir(const char *p) { return put_dir(opendir(p)); }
static struct g_dir *g_fdopendir(int f) { return put_dir(fdopendir(f)); }
static int g_closedir(struct g_dir *g) { int r = INT(closedir(g->dir)); free(g); return r; }
static int g_dirfd(struct g_dir *g) { return dirfd(g->dir); }
static struct g_dirent *g_readdir(struct g_dir *g) {
  int before = errno;
  errno = 0;
  struct dirent *d = readdir(g->dir);
  if (!d) { if (errno) put_errno(); else errno = before; return 0; }
  errno = before;
  g->entry = (struct g_dirent){.ino = d->d_ino, .off = (int64_t)d->d_seekoff, .reclen = sizeof(struct g_dirent), .type = d->d_type};
  strlcpy(g->entry.name, d->d_name, sizeof g->entry.name);
  return &g->entry;
}
static int g_unlinkat(int d, const char *p, int f) { return INT(unlinkat(AT(d), p, at_flags(f, 1))); }
// Android's mode_t has 32 bits and the Mac's 16, which its functions take to be all there is.
static int g_fchmodat(int d, const char *p, uint32_t m, int f) { return INT(fchmodat(AT(d), p, (mode_t)m, at_flags(f, 0))); }
static int g_chmod(const char *p, uint32_t m) { return INT(chmod(p, (mode_t)m)); }
static uint32_t g_umask(uint32_t m) { return umask((mode_t)(m & 0777)); }
static int g_utimensat(int d, const char *p, const struct timespec t[2], int f) {
  struct timespec m[2];
  if (t) for (int i = 0; i < 2; i++) { m[i] = t[i]; if (t[i].tv_nsec == (1 << 30) - 1) m[i].tv_nsec = UTIME_NOW; if (t[i].tv_nsec == (1 << 30) - 2) m[i].tv_nsec = UTIME_OMIT; }
  if (!p) return INT(futimens(d, t ? m : 0));
  return INT(utimensat(AT(d), p, t ? m : 0, at_flags(f, 0)));
}
static ssize_t g_sendfile(int to, int from, int64_t *at, size_t n) {
  char *b = malloc(65536);
  ssize_t done = 0, r = 0;
  while (n) {
    r = at ? pread(from, b, n < 65536 ? n : 65536, *at) : read(from, b, n < 65536 ? n : 65536);
    if (r <= 0) break;
    ssize_t w = write(to, b, (size_t)r);
    if (w > 0) { done += w; n -= (size_t)w; if (at) *at += w; }
    if (w != r) { if (!at) lseek(from, (w < 0 ? 0 : w) - r, SEEK_CUR); r = w < 0 ? -1 : 0; break; }
  }
  if (r < 0 && !done) put_errno();
  free(b);
  return r < 0 && !done ? -1 : done;
}
static long g_pathconf(const char *p, int name) {
  static const int names[] = {_PC_FILESIZEBITS, _PC_LINK_MAX, _PC_MAX_CANON, _PC_MAX_INPUT, _PC_NAME_MAX, _PC_PATH_MAX, _PC_PIPE_BUF};
  if (name < 0 || name > 6) unsupported("pathconf", "the name", name);
  if (name == 5) return access(p, F_OK) ? (put_errno(), -1) : 4096; // Android's PATH_MAX; the Mac's is 1024
  return LONG(pathconf(p, names[name]));
}
static long g_sysconf(int name) {
  switch (name) {
    case 0x27: case 0x28: return sysconf(_SC_PAGESIZE);
    case 0x60: return sysconf(_SC_NPROCESSORS_CONF);
    case 0x61: return sysconf(_SC_NPROCESSORS_ONLN);
    case 0x62: return sysconf(_SC_PHYS_PAGES);
    case 0x06: return sysconf(_SC_CLK_TCK);
    case 0x0b: return sysconf(_SC_OPEN_MAX);
    default: unsupported("sysconf", "the name", name);
  }
}
static int g_ioctl(int f, int request, void *arg) {
  switch ((unsigned)request) {
    case 0x541b: return INT(ioctl(f, FIONREAD, arg));
    case 0x80045200: *(int *)arg = 256; return 0; // RNDGETENTCNT: Linux's pool is always full since 5.18
    default: unsupported("ioctl", "the request", request);
  }
}
static int64_t g_lseek(int f, int64_t o, int whence) { return LONG(lseek(f, o, whence == 3 ? SEEK_DATA : whence == 4 ? SEEK_HOLE : whence)); }
static int g_pipe2(int f[2], int flags) {
  if (flags & ~0x80800) { errno = EINVAL; return -1; }
  if (pipe(f)) { put_errno(); return -1; }
  // Not at once as on Android: a fork on another thread between the two calls would inherit them.
  for (int i = 0; i < 2; i++) { if (flags & 0x80000) fcntl(f[i], F_SETFD, FD_CLOEXEC); if (flags & 0x800) fcntl(f[i], F_SETFL, O_NONBLOCK); }
  return 0;
}
static ssize_t g_read(int f, void *b, size_t n) { return LONG(read(f, b, n)); }
static ssize_t g_write(int f, const void *b, size_t n) { return LONG(write(f, b, n)); }
static int g_chdir(const char *p) { return INT(chdir(p)); }
static int g_fchmod(int f, uint32_t m) { return INT(fchmod(f, (mode_t)m)); }
static int g_ftruncate(int f, int64_t n) { return INT(ftruncate(f, n)); }
static int g_truncate(const char *p, int64_t n) { return INT(truncate(p, n)); }
static int g_link(const char *a, const char *b) { return INT(linkat(AT_FDCWD, a, AT_FDCWD, b, 0)); } // Android links a link itself
static int g_symlink(const char *a, const char *b) { return INT(symlink(a, b)); }
static ssize_t g_readlink(const char *p, char *b, size_t n) { return LONG(readlink(p, b, n)); }
static char *g_realpath(const char *p, char *b) {
  char *r = POINTER(char *, realpath(p, 0));
  if (r && b) { if (strlcpy(b, r, 4096) >= 4096) errno = 36; free(r); return b; }
  return r;
}
static int g_mkdir(const char *p, uint32_t m) { return INT(mkdir(p, (mode_t)m)); }
static int g_rmdir(const char *p) { return INT(rmdir(p)); }
static int g_remove(const char *p) {
  int r = remove(p);
  if (r) put_errno();
  return r;
}
static int g_rename(const char *a, const char *b) { return INT(rename(a, b)); }
static char *g_getcwd(char *b, size_t n) { return POINTER(char *, getcwd(b, n)); }
static void *g_fopen(const char *p, const char *mode) { return POINTER(void *, fopen(p, mode)); }
static void *g_fdopen(int f, const char *mode) { return POINTER(void *, fdopen(f, mode)); }
static int g_fclose(void *f) { return INT(fclose(file(f))); }
static int g_fflush(void *f) { return INT(fflush(f ? file(f) : 0)); }
static int g_fileno(void *f) { return INT(fileno(file(f))); }
static int g_ferror(void *f) { return ferror(file(f)); }
static int g_feof(void *f) { return feof(file(f)); }
static char *g_fgets(char *b, int n, void *f) { char *r = fgets(b, n, file(f)); if (!r && ferror(file(f))) put_errno(); return r; }
static int g_fputc(int c, void *f) { return INT(fputc(c, file(f))); }
static int g_fputs(const char *s, void *f) { return INT(fputs(s, file(f))); }
static int g_puts(const char *s) { return INT(puts(s)); }
static int g_getc(void *f) { return INT(getc(file(f))); }
static int g_ungetc(int c, void *f) { return ungetc(c, file(f)); }
static size_t g_fread(void *b, size_t s, size_t n, void *f) { size_t r = fread(b, s, n, file(f)); if (r < n && ferror(file(f))) put_errno(); return r; }
static size_t g_fwrite(const void *b, size_t s, size_t n, void *f) { size_t r = fwrite(b, s, n, file(f)); if (r < n && ferror(file(f))) put_errno(); return r; }
static int g_fseek(void *f, long o, int w) { return INT(fseek(file(f), o, w)); }
static int64_t g_ftello(void *f) { return LONG(ftello(file(f))); }
static void g_setbuf(void *f, char *b) { setvbuf(file(f), b, b ? _IOFBF : _IONBF, 1024); } // Android's BUFSIZ and the Mac's
static uint32_t g_fputwc(uint32_t c, void *f) {
  // The Mac's own take the locale of the stream's first use.
  char b[4];
  size_t n = g_wcrtomb(b, c, 0);
  fwide(file(f), 1);
  return n == (size_t)-1 || fputwc_l((wchar_t)c, file(f), utf8) == WEOF ? ~0u : c;
}
static uint32_t g_getwc(void *f) { errno = 0; wint_t c = getwc_l(file(f), utf8); if (c == WEOF && errno) put_errno(); return (uint32_t)c; }
static uint32_t g_ungetwc(uint32_t c, void *f) { return (uint32_t)ungetwc_l((wint_t)c, file(f), utf8); }

// --- The rest.
static int g_wmemcmp(const uint32_t *a, const uint32_t *b, size_t n) { for (; n; n--, a++, b++) if (*a != *b) return *a < *b ? -1 : 1; return 0; } // wchar_t is unsigned on Android
static int g_mbsinit(const struct g_state *st) { return !st || !st->seen[0]; }
static void *g_realloc(void *p, size_t n) {
  if (p && !n) { free(p); return 0; }
  return realloc(p, n);
}
static uint64_t g_getauxval(uint64_t type) {
  if (type == 6) return PAGE;
  if (type == 16) {
    static const struct { const char *name; int bit; } features[] = {{"hw.optional.AdvSIMD", 0}, {"hw.optional.AdvSIMD", 1}, {"hw.optional.arm.FEAT_AES", 3}, {"hw.optional.arm.FEAT_PMULL", 4},
      {"hw.optional.arm.FEAT_SHA1", 5}, {"hw.optional.arm.FEAT_SHA256", 6}, {"hw.optional.armv8_crc32", 7}, {"hw.optional.arm.FEAT_LSE", 8}, {"hw.optional.arm.FEAT_FP16", 9}, {"hw.optional.arm.FEAT_FP16", 10}};
    uint64_t bits = 0;
    for (size_t i = 0; i < sizeof features / sizeof *features; i++) { int on = 0; size_t n = sizeof on; if (!sysctlbyname(features[i].name, &on, &n, 0, 0) && on) bits |= 1ull << features[i].bit; }
    return bits;
  }
  errno = ENOENT;
  return 0;
}
static char g_sdk[8] = "36";
static int g_property_get(const char *name, char *value) { strcpy(value, strcmp(name, "ro.build.version.sdk") ? "" : g_sdk); return (int)strlen(value); }
static int g_cxa_atexit(void (*f)(void *), void *arg, void *dso) { return 0; } // no library is unloaded, and the run ends with _exit
static void g_cxa_finalize(void *dso) {}
static int g_register_atfork(void (*a)(void), void (*b)(void), void (*c)(void), void *dso) { return linux_error(pthread_atfork(a, b, c)); }
static _Noreturn void g_stack_chk_fail(void) { SAY("a library's stack guard was overwritten"); _exit(97); }
static _Noreturn void g_exit(int code) { SAY("a library called exit(%d)", code); _exit(97); }
struct g_phdr_info { uint64_t base; const char *name; const void *headers; uint16_t count; uint64_t adds, subs; size_t tls_module; void *tls; };

// Variables, not functions: what the name stands for is its place.
static void *g_stdin, *g_stdout, *g_stderr;
static void bionic_start(void) {
  utf8 = newlocale(LC_CTYPE_MASK, "UTF-8", 0);
  if (!utf8) { SAY("the host has no UTF-8 locale"); _exit(97); }
  for (int i = 0; i < 64; i++) { pthread_mutex_init(&beds[i].m, 0); pthread_cond_init(&beds[i].c, 0); }
  g_stdin = stdin; g_stdout = stdout; g_stderr = stderr;
}
#endif
