//! Android's `long double`, IEEE's 128-bit one, as text and back, exactly: Apple's is a `double`, so nothing on the
//! host does it. A value is its 128 bits here, and the arithmetic is on whole numbers of any size.

use std::cmp::Ordering;

const FRACTION: u128 = (1 << 112) - 1;
const INFINITE: u128 = 0x7fff << 112;
const SIGN: u128 = 1 << 127;

/// A whole number, its lowest 32 bits first, and no zero last.
#[derive(Clone, Debug, Default)]
struct Big(Vec<u32>);

impl Big {
    fn new(mut n: u128) -> Big {
        let mut words = Vec::new();
        while n != 0 {
            words.push(n as u32);
            n >>= 32;
        }
        Big(words)
    }

    fn is_zero(&self) -> bool {
        self.0.is_empty()
    }

    fn times(&mut self, by: u32, plus: u32) {
        let mut carry = u64::from(plus);
        for w in &mut self.0 {
            carry += u64::from(*w) * u64::from(by);
            *w = carry as u32;
            carry >>= 32;
        }
        if carry != 0 {
            self.0.push(carry as u32);
        }
    }

    /// Divides by `by`, and answers what is left.
    fn over(&mut self, by: u32) -> u32 {
        let mut rest = 0u64;
        for w in self.0.iter_mut().rev() {
            rest = rest << 32 | u64::from(*w);
            *w = (rest / u64::from(by)) as u32;
            rest %= u64::from(by);
        }
        while self.0.last() == Some(&0) {
            self.0.pop();
        }
        rest as u32
    }

    fn shift(&mut self, bits: u32) {
        if !self.is_zero() {
            self.0.splice(0..0, std::iter::repeat_n(0, (bits / 32) as usize));
            self.times(1 << (bits % 32), 0);
        }
    }

    fn bits(&self) -> i64 {
        self.0.last().map_or(0, |w| 32 * self.0.len() as i64 - i64::from(w.leading_zeros()))
    }

    fn bit(&self, i: i64) -> bool {
        usize::try_from(i).is_ok_and(|i| self.0.get(i / 32).is_some_and(|w| w >> (i % 32) & 1 == 1))
    }
}

/// The factors 5 of `5^n`, as many at a time as 32 bits hold.
fn fives(n: u32) -> impl Iterator<Item = u32> {
    (0..n.div_ceil(13)).map(move |i| 5u32.pow((n - 13 * i).min(13)))
}

fn exponent(q: u128) -> i32 {
    (q >> 112) as i32 & 0x7fff
}

/// Decimal digits, as ASCII: the value is 0.DIGITS times ten to `point`.
struct Digits {
    text: Vec<u8>,
    point: i64,
}

impl Digits {
    /// All of |q|'s, which is finite.
    fn of(q: u128) -> Digits {
        let e = exponent(q);
        let (mantissa, e) = if e == 0 { (q & FRACTION, 1) } else { (q & FRACTION | 1 << 112, e) };
        let e = e - 16383 - 112;
        let mut b = Big::new(mantissa);
        if b.is_zero() {
            return Digits { text: b"0".to_vec(), point: 1 };
        }
        // m / 2^k is m * 5^k / 10^k.
        if e >= 0 {
            b.shift(e as u32)
        } else {
            fives(-e as u32).for_each(|f| b.times(f, 0))
        }
        let mut text = Vec::new();
        while !b.is_zero() {
            let mut nine = b.over(1_000_000_000);
            for _ in 0..9 {
                text.push(b'0' + (nine % 10) as u8);
                nine /= 10;
            }
        }
        while text.last() == Some(&b'0') {
            text.pop();
        }
        text.reverse();
        let point = text.len() as i64 + i64::from(e.min(0));
        Digits { text, point }
    }

    /// Keeps `n`, to nearest and then even.
    fn round(&mut self, n: i64) {
        let Ok(n) = usize::try_from(n) else { return self.text.clear() };
        let Some(&next) = self.text.get(n) else { return };
        let odd = n > 0 && self.text[n - 1] % 2 == 1;
        let up = match next.cmp(&b'5') {
            Ordering::Less => false,
            Ordering::Greater => true,
            Ordering::Equal => odd || self.text[n + 1..].iter().any(|&d| d != b'0'),
        };
        self.text.truncate(n);
        if !up {
            return;
        }
        for d in self.text.iter_mut().rev() {
            if *d != b'9' {
                *d += 1;
                return;
            }
            *d = b'0';
        }
        self.text.insert(0, b'1');
        self.point += 1;
    }

    fn at(&self, i: i64) -> char {
        usize::try_from(i).ok().and_then(|i| self.text.get(i)).copied().map_or('0', char::from)
    }
}

/// What a conversion of `printf` says beside its letter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Spec {
    pub left: bool,
    pub plus: bool,
    pub space: bool,
    pub alternate: bool,
    pub zero: bool,
    pub width: usize,
    pub precision: Option<usize>,
}

/// One `%Lf`, `%Le`, `%Lg` or `%La`, or its capital.
pub fn text(q: u128, letter: u8, mut s: Spec) -> String {
    let (e, fraction) = (exponent(q), q & FRACTION);
    let mut prefix = "";
    let mut body = match letter.to_ascii_lowercase() {
        _ if e == 0x7fff => {
            s.zero = false;
            if fraction == 0 { "inf".into() } else { "nan".into() }
        }
        b'a' => {
            prefix = "0x";
            hex(e, fraction, s)
        }
        letter => decimal(q, letter, s),
    };
    let sign = if q & SIGN != 0 {
        "-"
    } else if s.plus {
        "+"
    } else if s.space {
        " "
    } else {
        ""
    };
    let pad = s.width.saturating_sub(sign.len() + prefix.len() + body.len());
    let (before, zeros, behind) = if s.left {
        (0, 0, pad)
    } else if s.zero {
        (0, pad, 0)
    } else {
        (pad, 0, 0)
    };
    body = format!("{:before$}{sign}{prefix}{}{body}{:behind$}", "", "0".repeat(zeros), "");
    if letter.is_ascii_uppercase() { body.to_ascii_uppercase() } else { body }
}

fn hex(e: i32, mut fraction: u128, s: Spec) -> String {
    let (mut lead, mut power) = if e == 0 { (0, 0) } else { (1, e - 16383) };
    if e == 0 && fraction != 0 {
        let up = fraction.leading_zeros() - 15;
        (fraction, lead, power) = (fraction << up & FRACTION, 1, -16382 - up as i32);
    }
    let mut all: u128 = lead << 112 | fraction;
    if let Some(p) = s.precision.filter(|&p| p < 28) {
        let drop = 4 * (28 - p);
        // The BSDs' rule, which Android has: up if the next digit is over 8, or is 8 and the one after it is odd.
        let next = all >> (drop - 4) & 15;
        let after = if drop > 4 { all >> (drop - 8) & 15 } else { 0 };
        all >>= drop;
        if next > 8 || next == 8 && after % 2 == 1 {
            all += 1;
        }
        all <<= drop;
    }
    let mut digits = format!("{:028x}", all & FRACTION);
    match s.precision {
        None => digits.truncate(digits.trim_end_matches('0').len()),
        Some(p) if p < 28 => digits.truncate(p),
        Some(p) => digits.push_str(&"0".repeat(p - 28)),
    }
    let dot = if digits.is_empty() && !s.alternate { "" } else { "." };
    format!("{}{dot}{digits}p{power:+}", all >> 112)
}

fn decimal(q: u128, letter: u8, s: Spec) -> String {
    let mut d = Digits::of(q);
    let zero = q & !SIGN == 0;
    let mut precision = s.precision.map_or(6, |p| p as i64);
    let mut plain = letter == b'f';
    if letter == b'g' {
        precision = precision.max(1);
        d.round(precision);
        let x = if zero { 0 } else { d.point - 1 };
        plain = x >= -4 && x < precision;
        precision -= 1 + if plain { x } else { 0 };
    } else {
        let keep = if plain { d.point } else { 1 };
        d.round(keep.saturating_add(precision));
    }
    let first = if plain { d.point } else { 1 };
    let whole: String = if first <= 0 { "0".into() } else { (0..first).map(|i| d.at(i)).collect() };
    let mut part: String = (0..precision).map(|i| d.at(first + i)).collect();
    if letter == b'g' && !s.alternate {
        part.truncate(part.trim_end_matches('0').len());
    }
    let dot = if part.is_empty() && !s.alternate { "" } else { "." };
    let power = if plain {
        String::new()
    } else {
        let x = if zero { 0 } else { d.point - 1 };
        format!("e{}{:02}", if x < 0 { '-' } else { '+' }, x.abs())
    };
    format!("{whole}{dot}{part}{power}")
}

/// What a text says, as far as it is a number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Parsed {
    pub value: u128,
    /// How many bytes of the text it is: none when it isn't a number.
    pub length: usize,
    /// It is too large or too small to be exact, or at all.
    pub range: bool,
}

/// `strtold`.
pub fn parse(text: &[u8]) -> Parsed {
    let at = |i: usize| text.get(i).copied().unwrap_or(0);
    let mut i = 0;
    while matches!(at(i), b' ' | 9..=13) {
        i += 1;
    }
    let sign = if at(i) == b'-' { SIGN } else { 0 };
    if matches!(at(i), b'-' | b'+') {
        i += 1;
    }
    let is = |word: &[u8]| text.get(i..i + word.len()).is_some_and(|t| t.eq_ignore_ascii_case(word));
    if is(b"inf") {
        return Parsed { value: sign | INFINITE, length: i + if is(b"infinity") { 8 } else { 3 }, range: false };
    }
    if is(b"nan") {
        i += 3;
        if at(i) == b'(' {
            let named = (i + 1..).take_while(|&n| at(n) == b'_' || at(n).is_ascii_alphanumeric()).count();
            if at(i + 1 + named) == b')' {
                i += named + 2;
            }
        }
        return Parsed { value: sign | INFINITE | 1 << 111, length: i, range: false };
    }
    let base: u32 = if at(i) == b'0' && at(i + 1) | 32 == b'x' { 16 } else { 10 };
    let digit_is = if base == 16 { 4 } else { 1 };
    // "0x" and no digit is a zero, and then an x.
    let zero = i + 1;
    if base == 16 {
        i += 2;
    }
    let (mut b, mut power, mut used) = (Big::default(), 0i64, 0i64);
    let (mut any, mut dot, mut more) = (false, false, false);
    loop {
        if at(i) == b'.' && !dot {
            dot = true;
        } else if let Some(v) = char::from(at(i)).to_digit(base) {
            any = true;
            // As many as decide the nearest value, and then only whether there is more.
            if used < 12000 {
                used += i64::from(used > 0 || v != 0);
                b.times(base, v);
                power -= if dot { digit_is } else { 0 };
            } else {
                more |= v != 0;
                power += if dot { 0 } else { digit_is };
            }
        } else {
            break;
        }
        i += 1;
    }
    if !any {
        let hex = base == 16;
        return Parsed { value: if hex { sign } else { 0 }, length: if hex { zero } else { 0 }, range: false };
    }
    if at(i) | 32 == if base == 16 { b'p' } else { b'e' } {
        let mut n = i + 1;
        let down = at(n) == b'-';
        if matches!(at(n), b'-' | b'+') {
            n += 1;
        }
        if at(n).is_ascii_digit() {
            let mut x = 0i64;
            while at(n).is_ascii_digit() {
                x = (x * 10 + i64::from(at(n) - b'0')).min(1_000_000_000_000);
                n += 1;
            }
            power += if down { -x } else { x };
            i = n;
        }
    }
    let (value, range) = if b.is_zero() {
        (0, false)
    } else if base == 16 {
        nearest(&b, power, more)
    } else if used + power > 5000 {
        (INFINITE, true)
    } else if used + power < -5100 {
        (0, true)
    } else {
        let mut e = 0;
        for _ in 0..power {
            b.times(10, 0);
        }
        if power < 0 {
            // b / 10^k is b * 2^room / 5^k / 2^(room + k), with room for the bits that are kept.
            let k = -power as u32;
            let room = k * 7 / 3 + 128;
            b.shift(room);
            e = -i64::from(room + k);
            for f in fives(k) {
                more |= b.over(f) != 0;
            }
        }
        nearest(&b, e, more)
    };
    Parsed { value: sign | value, length: i, range }
}

/// The nearest one to `b * 2^e`, where `more` says that something was left off below `b`, and whether it is out of
/// range.
fn nearest(b: &Big, e: i64, more: bool) -> (u128, bool) {
    let bits = b.bits();
    let mut top = e.saturating_add(bits - 1);
    if top > 16383 {
        return (INFINITE, true);
    }
    // Fewer bits below the smallest normal one.
    let small = top < -16382;
    let keep = if small { 113 - (-16382 - top) } else { 113 };
    if bits == 0 || keep < 0 {
        return (0, true);
    }
    let mut m = (0..keep).fold(0u128, |m, i| m << 1 | u128::from(b.bit(bits - 1 - i)));
    let half = b.bit(bits - 1 - keep);
    let rest = more || (0..bits - 1 - keep).any(|i| b.bit(i));
    if half && (rest || m % 2 == 1) {
        m += 1;
    }
    if small {
        // A carry into bit 112 is the smallest normal one.
        return (m, half || rest);
    }
    if m >> 113 != 0 {
        m >>= 1;
        top += 1;
    }
    if top > 16383 { (INFINITE, true) } else { (((top + 16383) as u128) << 112 | m & FRACTION, false) }
}

/// A `double`, all of which this holds exactly.
pub fn of(d: f64) -> u128 {
    let bits = u128::from(d.to_bits());
    let sign = bits >> 63 << 127;
    let fraction = bits & ((1 << 52) - 1);
    match bits >> 52 & 0x7ff {
        0 if fraction == 0 => sign,
        // Below the smallest normal one: the first bit that is set goes in front of the point.
        0 => {
            let up = fraction.leading_zeros() - 75;
            sign | u128::from(16383 - 1022 - up) << 112 | fraction << up << 60 & FRACTION
        }
        0x7ff => sign | INFINITE | fraction << 60,
        e => sign | (e + 16383 - 1023) << 112 | fraction << 60,
    }
}

/// Which of two is the larger; `None` when one is no number.
pub fn order(a: u128, b: u128) -> Option<std::cmp::Ordering> {
    let place = |q: u128| {
        let size = (q & !SIGN).cast_signed();
        (q & !SIGN <= INFINITE).then_some(if q & SIGN == 0 { size } else { -size })
    };
    Some(place(a)?.cmp(&place(b)?))
}
