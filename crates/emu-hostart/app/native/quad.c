// PROOF for simee#5573, not for merging. Android's long double as text and back, exactly: the host has no type that
// holds one. Whole numbers of any size, by hand.
#if defined(__APPLE__) && defined(__aarch64__)
#define BIG 4096
struct big { int n; uint32_t w[BIG]; };
static void big_times(struct big *b, uint32_t by, uint32_t plus) {
  uint64_t c = plus;
  for (int i = 0; i < b->n; i++) { c += (uint64_t)b->w[i] * by; b->w[i] = (uint32_t)c; c >>= 32; }
  if (c && b->n < BIG) b->w[b->n++] = (uint32_t)c;
}
static uint32_t big_over(struct big *b, uint32_t by) {
  uint64_t c = 0;
  for (int i = b->n - 1; i >= 0; i--) { c = c << 32 | b->w[i]; b->w[i] = (uint32_t)(c / by); c %= by; }
  while (b->n && !b->w[b->n - 1]) b->n--;
  return (uint32_t)c;
}
static void big_shift(struct big *b, int bits) {
  int words = bits / 32, rest = bits % 32;
  if (!b->n || b->n + words + 1 > BIG) return;
  memmove(b->w + words, b->w, (size_t)b->n * 4);
  memset(b->w, 0, (size_t)words * 4);
  b->n += words;
  if (rest) big_times(b, 1u << rest, 0);
}
static int big_bits(const struct big *b) { return b->n ? 32 * b->n - __builtin_clz(b->w[b->n - 1]) : 0; }

#define QUAD_INF ((quad)0x7fff << 112)
#define QUAD_SIGN ((quad)1 << 127)
static int quad_exponent(quad q) { return (int)(q >> 112) & 0x7fff; }

// The decimal digits of |q|, all of them: the value is 0.DIGITS times ten to *point. Freed by the caller.
static char *quad_digits(quad q, int *point) {
  int e = quad_exponent(q);
  quad m = q & (((quad)1 << 112) - 1);
  if (e) m |= (quad)1 << 112; else e = 1;
  e -= 16383 + 112;
  struct big *b = calloc(1, sizeof *b);
  for (; m; m >>= 32) b->w[b->n++] = (uint32_t)m;
  if (e >= 0) big_shift(b, e);
  else for (int k = -e; k > 0; k -= 13) {
    uint32_t five = 1;
    for (int i = 0; i < (k < 13 ? k : 13); i++) five *= 5;
    big_times(b, five, 0);
  }
  char *text = malloc(BIG * 10 + 16), *at = text + BIG * 10 + 15;
  *at = 0;
  while (b->n) {
    uint32_t nine = big_over(b, 1000000000);
    for (int i = 0; i < 9 && (b->n || nine); i++, nine /= 10) *--at = (char)('0' + nine % 10);
  }
  free(b);
  size_t n = strlen(at);
  memmove(text, at, n + 1);
  *point = (int)n + (e < 0 ? e : 0);
  if (!n) { strcpy(text, "0"); *point = 1; }
  return text;
}
// Keeps `n` digits, to nearest and then even.
static void round_digits(char *d, int *point, int n) {
  int len = (int)strlen(d);
  if (n >= len) return;
  if (n < 0) { strcpy(d, ""); return; }
  int up = d[n] > '5' || (d[n] == '5' && (strspn(d + n + 1, "0") != strlen(d + n + 1) || (n && (d[n - 1] & 1))));
  d[n] = 0;
  if (!up) return;
  int i = n - 1;
  while (i >= 0 && d[i] == '9') d[i--] = '0';
  if (i >= 0) { d[i]++; return; }
  memmove(d + 1, d, (size_t)n + 1);
  d[0] = '1';
  ++*point;
}
struct spec { int left, plus, space, alternate, zero, width, precision, letter; };
// One %Lf, %Le, %Lg or %La (or its capital) as text.
static char *quad_text(quad q, struct spec s) {
  int capital = s.letter < 'a', letter = s.letter | 32, e = quad_exponent(q), minus = (int)(q >> 127), precision = s.precision;
  char *body = calloc(1, 13000 + (size_t)(precision > 0 ? precision : 0)), *p = body, *digits = 0;
  quad fraction = q & (((quad)1 << 112) - 1);
  const char *prefix = "";
  if (e == 0x7fff) {
    strcpy(body, fraction ? "nan" : "inf");
    s.zero = 0;
  } else if (letter == 'a') {
    prefix = "0x";
    int lead = e != 0, power = e ? e - 16383 : 0;
    if (!e && fraction) { for (power = -16382; !(fraction >> 112); power--) fraction <<= 1; lead = 1; fraction &= ((quad)1 << 112) - 1; }
    quad all = (quad)lead << 112 | fraction;
    if (precision >= 0 && precision < 28) {
      int drop = 4 * (28 - precision);
      // The BSDs' rule, which Android has: up if the next digit is over 8, or is 8 and the one after it is odd.
      int next = (int)(all >> (drop - 4)) & 15, after = drop > 4 ? (int)(all >> (drop - 8)) & 15 : 0;
      all >>= drop;
      if (next > 8 || (next == 8 && (after & 1))) all++;
      all <<= drop;
    }
    p += sprintf(p, "%d", (int)(all >> 112));
    char hex[29];
    for (int i = 0; i < 28; i++) hex[i] = "0123456789abcdef"[(int)(all >> (108 - 4 * i)) & 15];
    int n = 28;
    if (precision < 0) while (n && hex[n - 1] == '0') n--;
    else if (precision < 28) n = precision;
    if (n || s.alternate || precision > 0) *p++ = '.';
    p += sprintf(p, "%.*s", n, hex);
    for (; n < precision; n++) *p++ = '0';
    sprintf(p, "p%+d", power);
  } else {
    int point, zero;
    digits = quad_digits(q, &point);
    zero = !strcmp(digits, "0");
    if (precision < 0) precision = 6;
    int plain = letter == 'f', strip = 0;
    if (letter == 'g') {
      if (!precision) precision = 1;
      round_digits(digits, &point, precision);
      int x = zero ? 0 : point - 1;
      plain = x >= -4 && x < precision;
      precision = plain ? precision - 1 - x : precision - 1;
      strip = !s.alternate;
    } else round_digits(digits, &point, plain ? point + precision : precision + 1);
    int have = (int)strlen(digits), first = plain ? point : 1;
#define DIGIT(i) ((i) >= 0 && (i) < have ? digits[i] : '0')
    if (first <= 0) *p++ = '0';
    for (int i = 0; i < first; i++) *p++ = DIGIT(i);
    char *dot = p;
    *p++ = '.';
    for (int i = 0; i < precision; i++) *p++ = DIGIT(first + i);
    if (strip) while (p[-1] == '0') p--;
    if (p == dot + 1 && !s.alternate) p--;
    *p = 0;
    if (!plain) sprintf(p, "e%+03d", zero ? 0 : point - 1);
  }
  const char *sign = minus ? "-" : s.plus ? "+" : s.space ? " " : "";
  int n = (int)(strlen(sign) + strlen(prefix) + strlen(body)), pad = s.width > n ? s.width - n : 0;
  char *out = malloc((size_t)(n + pad) + 1);
  if (s.left) sprintf(out, "%s%s%s%*s", sign, prefix, body, pad, "");
  else if (s.zero) { int k = sprintf(out, "%s%s", sign, prefix); memset(out + k, '0', (size_t)pad); strcpy(out + k + pad, body); }
  else sprintf(out, "%*s%s%s%s", pad, "", sign, prefix, body);
  if (capital) for (char *c = out; *c; c++) if (*c >= 'a' && *c <= 'z') *c -= 32;
  free(body);
  free(digits);
  return out;
}
// The nearest one to b * 2^e, where `more` says that something nonzero was left off below b.
static quad quad_nearest(const struct big *b, int e, int more, int *range) {
  int bits = big_bits(b);
  if (!bits) { *range = more; return 0; }
  int top = e + bits - 1, keep = top < -16382 ? 113 - (-16382 - top) : 113; // fewer bits below the smallest normal one
  if (top > 16383) { *range = 1; return QUAD_INF; }
  if (keep < 0) { *range = 1; return 0; }
#define BIT(i) ((i) >= 0 && (i) < bits ? (b->w[(i) / 32] >> ((i) % 32) & 1) : 0)
  quad m = 0;
  for (int i = 0; i < keep; i++) m = m << 1 | BIT(bits - 1 - i);
  int half = BIT(bits - 1 - keep), rest = more;
  for (int i = bits - 2 - keep; i >= 0 && !rest; i--) rest = BIT(i);
  int exact = !half && !rest;
  if (half && (rest || (m & 1))) m++;
  if (top < -16382) { if (!exact) *range = 1; return m; } // a carry into bit 112 is the smallest normal one
  if (m >> 113) { m >>= 1; top++; }
  if (top > 16383) { *range = 1; return QUAD_INF; }
  return (quad)(top + 16383) << 112 | (m & (((quad)1 << 112) - 1));
}
static quad quad_parse(const char *text, char **end, int *range) {
  const char *p = text;
  *range = 0;
  while (*p == ' ' || (*p >= 9 && *p <= 13)) p++;
  quad sign = *p == '-' ? QUAD_SIGN : 0;
  if (*p == '-' || *p == '+') p++;
  if (!strncasecmp(p, "inf", 3)) { if (end) *end = (char *)p + (strncasecmp(p, "infinity", 8) ? 3 : 8); return sign | QUAD_INF; }
  if (!strncasecmp(p, "nan", 3)) {
    p += 3;
    if (*p == '(') { const char *q = p + 1; while (*q == '_' || (*q | 32) - 'a' < 26u || *q - '0' < 10u) q++; if (*q == ')') p = q + 1; }
    if (end) *end = (char *)p;
    return sign | QUAD_INF | (quad)1 << 111;
  }
  int hex = p[0] == '0' && (p[1] | 32) == 'x', any = 0, dot = 0, more = 0, used = 0;
  long exponent = 0;
  const char *zero = p + 1;
  struct big *b = calloc(1, sizeof *b);
  if (hex) p += 2;
  for (;; p++) {
    int c = *p, v = c >= '0' && c <= '9' ? c - '0' : hex && (c | 32) >= 'a' && (c | 32) <= 'f' ? (c | 32) - 'a' + 10 : -1;
    if (c == '.' && !dot) { dot = 1; continue; }
    if (v < 0) break;
    any = 1;
    if (used < 12000) {
      if (b->n || v) used++;
      big_times(b, hex ? 16 : 10, (uint32_t)v);
      if (dot) exponent -= hex ? 4 : 1;
    } else { more |= v; if (!dot) exponent += hex ? 4 : 1; }
  }
  if (!any) { free(b); if (end) *end = (char *)(hex ? zero : text); return hex ? sign : 0; }
  if ((*p | 32) == (hex ? 'p' : 'e')) {
    const char *q = p + 1;
    int down = *q == '-';
    if (*q == '-' || *q == '+') q++;
    if (*q >= '0' && *q <= '9') {
      long x = 0;
      for (; *q >= '0' && *q <= '9'; q++) if (x < 1000000) x = x * 10 + *q - '0';
      exponent += down ? -x : x;
      p = q;
    }
  }
  if (end) *end = (char *)p;
  quad q = 0;
  if (b->n) {
    if (hex) q = exponent > 100000 ? (*range = 1, QUAD_INF) : exponent < -100000 ? (*range = 1, (quad)0) : quad_nearest(b, (int)exponent, more != 0, range);
    else if (used + exponent > 5000) { *range = 1; q = QUAD_INF; }
    else if (used + exponent < -5100) *range = 1;
    else {
      int e = 0;
      for (; exponent > 0; exponent--) big_times(b, 10, 0);
      if (exponent < 0) {
        int k = (int)-exponent, room = k * 7 / 3 + 128;
        big_shift(b, room);
        e = -room - k;
        for (; k > 0; k -= 13) {
          uint32_t five = 1;
          for (int i = 0; i < (k < 13 ? k : 13); i++) five *= 5;
          if (big_over(b, five)) more = 1;
        }
      }
      q = quad_nearest(b, e, more != 0, range);
    }
  }
  free(b);
  return sign | q;
}
#endif
