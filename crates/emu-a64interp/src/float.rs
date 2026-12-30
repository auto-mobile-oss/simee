//! IEEE 754 arithmetic as the Arm ARM's pseudocode has it (`FPUnpack`, `FPRound` and what calls
//! them, DDI 0487 "shared pseudocode"), in integers: the rounding modes of `FPCR`, flush-to-zero,
//! default NaN, alternative half precision and the cumulative flags of `FPSR`. Nothing here uses
//! the host's floating point, so results don't depend on the host.
//!
//! `FEAT_AFP` and `FEAT_EBF16` aren't here: the ID registers don't offer them and their `FPCR` bits
//! stay zero. There are no trapped exceptions.

use core::cmp::Ordering;

/// `FPCR` bits.
pub(crate) mod fpcr {
    pub const FZ16: u64 = 1 << 19;
    pub const RMODE: u32 = 22;
    pub const FZ: u64 = 1 << 24;
    pub const DN: u64 = 1 << 25;
    pub const AHP: u64 = 1 << 26;
    /// The bits that can be set; the others read as zero.
    pub const WRITABLE: u64 = AHP | DN | FZ | (3 << RMODE) | FZ16;
}

/// `FPSR` bits.
pub(crate) mod fpsr {
    /// Invalid operation.
    pub const IOC: u64 = 1 << 0;
    /// Division by zero.
    pub const DZC: u64 = 1 << 1;
    /// Overflow.
    pub const OFC: u64 = 1 << 2;
    /// Underflow.
    pub const UFC: u64 = 1 << 3;
    /// Inexact.
    pub const IXC: u64 = 1 << 4;
    /// Input denormal.
    pub const IDC: u64 = 1 << 7;
    /// Saturation, of Advanced SIMD integer instructions.
    pub const QC: u64 = 1 << 27;
    /// The bits that can be set; the others read as zero.
    pub const WRITABLE: u64 = QC | IDC | IXC | UFC | OFC | DZC | IOC;
}

/// The widths of a format's fields.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Format {
    pub(crate) exponent: u32,
    pub(crate) fraction: u32,
}

pub(crate) const HALF: Format = Format { exponent: 5, fraction: 10 };
pub(crate) const SINGLE: Format = Format { exponent: 8, fraction: 23 };
pub(crate) const DOUBLE: Format = Format { exponent: 11, fraction: 52 };
pub(crate) const BFLOAT: Format = Format { exponent: 8, fraction: 7 };

impl Format {
    pub(crate) const fn bits(self) -> u32 {
        1 + self.exponent + self.fraction
    }
    const fn max_exponent(self) -> u64 {
        (1 << self.exponent) - 1
    }
    const fn bias(self) -> i32 {
        (1 << (self.exponent - 1)) - 1
    }
    /// The exponent of the smallest normal number.
    const fn minimum(self) -> i32 {
        1 - self.bias()
    }
    pub(crate) const fn sign_bit(self) -> u64 {
        1 << (self.exponent + self.fraction)
    }
    const fn quiet_bit(self) -> u64 {
        1 << (self.fraction - 1)
    }
    const fn fraction_mask(self) -> u64 {
        (1 << self.fraction) - 1
    }
    pub(crate) const fn pack(self, sign: bool, exponent: u64, fraction: u64) -> u64 {
        ((sign as u64) << (self.exponent + self.fraction)) | (exponent << self.fraction) | (fraction & self.fraction_mask())
    }
    pub(crate) const fn zero(self, sign: bool) -> u64 {
        self.pack(sign, 0, 0)
    }
    pub(crate) const fn infinity(self, sign: bool) -> u64 {
        self.pack(sign, self.max_exponent(), 0)
    }
    const fn largest(self, sign: bool) -> u64 {
        self.pack(sign, self.max_exponent() - 1, self.fraction_mask())
    }
    pub(crate) const fn default_nan(self) -> u64 {
        self.pack(false, self.max_exponent(), self.quiet_bit())
    }
    pub(crate) const fn neg(self, value: u64) -> u64 {
        value ^ self.sign_bit()
    }
    pub(crate) const fn abs(self, value: u64) -> u64 {
        value & !self.sign_bit()
    }
    /// 2.0 and 1.5, which some operations answer infinity times zero with.
    const fn two(self, sign: bool) -> u64 {
        self.pack(sign, self.bias() as u64 + 1, 0)
    }
    const fn three_halves(self) -> u64 {
        self.pack(false, self.bias() as u64, self.quiet_bit())
    }
}

/// How a result is rounded. The first four are `FPCR.RMode`'s values.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rounding {
    TieEven,
    PosInf,
    NegInf,
    Zero,
    TieAway,
    Odd,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Class {
    Zero,
    Finite,
    Infinite,
    Quiet,
    Signaling,
}

/// A value taken apart: a finite one is `mantissa * 2^exponent`.
#[derive(Clone, Copy)]
pub(crate) struct Number {
    class: Class,
    sign: bool,
    exponent: i32,
    mantissa: u64,
    /// The bits as given, for NaNs.
    bits: u64,
    /// The bits without the sign, zero for a zero: it orders numbers of one format.
    magnitude: u64,
}

impl Number {
    fn is_nan(&self) -> bool {
        matches!(self.class, Class::Quiet | Class::Signaling)
    }
    fn is_zero(&self) -> bool {
        self.class == Class::Zero
    }
    fn is_infinite(&self) -> bool {
        self.class == Class::Infinite
    }
    /// The value as something that compares; both zeros are 0.
    fn key(&self) -> i128 {
        let m = i128::from(self.magnitude);
        if self.sign { -m } else { m }
    }
    fn exact(&self) -> Exact {
        Exact { sign: self.sign, exponent: self.exponent, mantissa: u128::from(self.mantissa) }
    }
}

/// `(-1)^sign * mantissa * 2^exponent`, not yet rounded. The mantissa has at most 108 bits; its
/// lowest bit may stand for any nonzero amount below it.
#[derive(Clone, Copy)]
pub(crate) struct Exact {
    sign: bool,
    exponent: i32,
    mantissa: u128,
}

impl Exact {
    fn times(self, other: Exact) -> Exact {
        Exact {
            sign: self.sign != other.sign,
            exponent: self.exponent + other.exponent,
            mantissa: self.mantissa.wrapping_mul(other.mantissa),
        }
    }

    /// The same value with the top bit at 124. Not for zero.
    fn normalized(self) -> Exact {
        let shift = self.mantissa.leading_zeros().saturating_sub(3);
        Exact { exponent: self.exponent - shift as i32, mantissa: self.mantissa << shift, ..self }
    }

    /// The sum, or `None` when it is exactly zero.
    fn plus(self, other: Exact) -> Option<Exact> {
        match (self.mantissa, other.mantissa) {
            (0, 0) => return None,
            (0, _) => return Some(other),
            (_, 0) => return Some(self),
            _ => {}
        }
        let (mut a, mut b) = (self.normalized(), other.normalized());
        if (b.exponent, b.mantissa) > (a.exponent, a.mantissa) {
            core::mem::swap(&mut a, &mut b);
        }
        let by = (a.exponent - b.exponent) as u32;
        // Bits shifted out only when the difference is large, and then no cancellation can bring
        // them near the precision.
        let small = if by >= 127 { 1 } else { (b.mantissa >> by) | u128::from(b.mantissa & ((1 << by) - 1) != 0) };
        let mantissa = if a.sign == b.sign { a.mantissa + small } else { a.mantissa - small };
        (mantissa != 0).then_some(Exact { sign: a.sign, exponent: a.exponent, mantissa })
    }
}

/// An exact value's whole part and how the rest compares with a half.
struct Whole {
    integer: u128,
    inexact: bool,
    /// The part cut off against one half.
    half: Ordering,
}

/// `mantissa / 2^by`.
fn whole(mantissa: u128, by: i32) -> Whole {
    if by <= 0 {
        // Far out of every range this is compared with, and a multiple of 2^32.
        let lead = 128 - mantissa.leading_zeros() as i32;
        let integer = if lead - by > 100 { 1 << 100 } else { mantissa << (-by) };
        return Whole { integer, inexact: false, half: Ordering::Less };
    }
    if by > 127 {
        return Whole { integer: 0, inexact: mantissa != 0, half: Ordering::Less };
    }
    let rest = mantissa & ((1 << by) - 1);
    Whole { integer: mantissa >> by, inexact: rest != 0, half: rest.cmp(&(1 << (by - 1))) }
}

fn round_up(rounding: Rounding, sign: bool, w: &Whole) -> bool {
    match rounding {
        Rounding::TieEven => w.half == Ordering::Greater || (w.half == Ordering::Equal && w.integer & 1 != 0),
        Rounding::PosInf => w.inexact && !sign,
        Rounding::NegInf => w.inexact && sign,
        Rounding::TieAway => w.inexact && w.half != Ordering::Less,
        Rounding::Zero | Rounding::Odd => false,
    }
}

/// `RecipEstimate`: `a` is 256 to 511.
fn recip_estimate(a: u64) -> u64 {
    let b = (1u64 << 19) / (a * 2 + 1);
    b.div_ceil(2)
}

/// `RecipSqrtEstimate`: `a` is 128 to 511.
fn rsqrt_estimate(a: u64) -> u64 {
    let a = if a < 256 { a * 2 + 1 } else { ((a >> 1) << 1) * 2 + 2 };
    let mut b = 512;
    while a * (b + 1) * (b + 1) < (1 << 28) {
        b += 1;
    }
    b.div_ceil(2)
}

/// `URECPE` on one 32-bit element.
pub(crate) fn unsigned_recip_estimate(op: u32) -> u32 {
    if op >> 31 == 0 {
        return u32::MAX;
    }
    (recip_estimate(u64::from(op >> 23)) as u32) << 23
}

/// `URSQRTE` on one 32-bit element.
pub(crate) fn unsigned_rsqrt_estimate(op: u32) -> u32 {
    if op >> 30 == 0 {
        return u32::MAX;
    }
    (rsqrt_estimate(u64::from(op >> 23)) as u32) << 23
}

/// What one instruction computes with: `FPCR` as it is and the flags it raises, which the caller
/// adds to `FPSR`.
pub(crate) struct Float {
    pub(crate) control: u64,
    pub(crate) flags: u64,
}

impl Float {
    pub(crate) fn new(control: u64) -> Float {
        Float { control, flags: 0 }
    }

    /// `FPCR.RMode`.
    pub(crate) fn mode(&self) -> Rounding {
        match (self.control >> fpcr::RMODE) & 3 {
            0 => Rounding::TieEven,
            1 => Rounding::PosInf,
            2 => Rounding::NegInf,
            _ => Rounding::Zero,
        }
    }

    fn set(&self, bit: u64) -> bool {
        self.control & bit != 0
    }

    /// Whether denormals of the format are flushed to zero.
    fn flushes(&self, f: Format) -> bool {
        self.set(if f == HALF { fpcr::FZ16 } else { fpcr::FZ })
    }

    /// `FPUnpack`; with `conversion`, `FPUnpackCV`: half precision is not flushed, and may be the
    /// alternative format.
    fn unpack_as(&mut self, f: Format, value: u64, conversion: bool) -> Number {
        let sign = value & f.sign_bit() != 0;
        let exponent = (value >> f.fraction) & f.max_exponent();
        let fraction = value & f.fraction_mask();
        let mut n =
            Number { class: Class::Finite, sign, exponent: 0, mantissa: 0, bits: value, magnitude: f.abs(value) & (f.sign_bit() - 1) };
        let alternative = conversion && f == HALF && self.set(fpcr::AHP);
        if exponent == 0 {
            let flush = !(conversion && f == HALF) && self.flushes(f);
            if fraction == 0 || flush {
                n.class = Class::Zero;
                n.magnitude = 0;
                if fraction != 0 && f != HALF {
                    self.flags |= fpsr::IDC;
                }
            } else {
                n.exponent = f.minimum() - f.fraction as i32;
                n.mantissa = fraction;
            }
        } else if exponent == f.max_exponent() && !alternative {
            n.class = if fraction == 0 {
                Class::Infinite
            } else if fraction & f.quiet_bit() != 0 {
                Class::Quiet
            } else {
                Class::Signaling
            };
        } else {
            n.exponent = exponent as i32 - f.bias() - f.fraction as i32;
            n.mantissa = fraction | (1 << f.fraction);
        }
        n
    }

    pub(crate) fn unpack(&mut self, f: Format, value: u64) -> Number {
        self.unpack_as(f, value, false)
    }

    /// `FPRound`; with `conversion`, `FPRoundCV`.
    fn round_as(&mut self, f: Format, x: Exact, rounding: Rounding, conversion: bool) -> u64 {
        let Exact { sign, exponent, mantissa } = x;
        if mantissa == 0 {
            return f.zero(sign);
        }
        let top = exponent + 127 - mantissa.leading_zeros() as i32;
        let flush = !(conversion && f == HALF) && self.flushes(f);
        if flush && top < f.minimum() {
            self.flags |= fpsr::UFC;
            return f.zero(sign);
        }
        let mut biased = (top - f.minimum() + 1).max(0) as u64;
        let last = if biased == 0 { f.minimum() } else { top } - f.fraction as i32;
        let w = whole(mantissa, last - exponent);
        if biased == 0 && w.inexact {
            self.flags |= fpsr::UFC;
        }
        let mut integer = w.integer as u64;
        if round_up(rounding, sign, &w) {
            integer += 1;
            if integer == 1 << f.fraction {
                biased = 1;
            }
            if integer == 1 << (f.fraction + 1) {
                biased += 1;
                integer >>= 1;
            }
        }
        if rounding == Rounding::Odd && w.inexact {
            integer |= 1;
        }
        let mut inexact = w.inexact;
        let result = if conversion && f == HALF && self.set(fpcr::AHP) {
            if biased >= 32 {
                self.flags |= fpsr::IOC;
                inexact = false;
                (f.sign_bit() * u64::from(sign)) | (f.sign_bit() - 1)
            } else {
                f.pack(sign, biased, integer)
            }
        } else if biased >= f.max_exponent() {
            let infinite = match rounding {
                Rounding::TieEven | Rounding::TieAway => true,
                Rounding::PosInf => !sign,
                Rounding::NegInf => sign,
                Rounding::Zero | Rounding::Odd => false,
            };
            self.flags |= fpsr::OFC;
            inexact = true;
            if infinite { f.infinity(sign) } else { f.largest(sign) }
        } else {
            f.pack(sign, biased, integer)
        };
        if inexact {
            self.flags |= fpsr::IXC;
        }
        result
    }

    fn round(&mut self, f: Format, x: Exact) -> u64 {
        let mode = self.mode();
        self.round_as(f, x, mode, false)
    }

    /// The sum rounded, with the sign an exact zero has under the rounding mode.
    fn round_sum(&mut self, f: Format, sum: Option<Exact>) -> u64 {
        match sum {
            Some(x) => self.round(f, x),
            None => f.zero(self.mode() == Rounding::NegInf),
        }
    }

    fn invalid(&mut self, f: Format) -> u64 {
        self.flags |= fpsr::IOC;
        f.default_nan()
    }

    /// `FPProcessNaN`.
    fn nan(&mut self, f: Format, n: &Number) -> u64 {
        if n.class == Class::Signaling {
            self.flags |= fpsr::IOC;
        }
        if self.set(fpcr::DN) { f.default_nan() } else { n.bits | f.quiet_bit() }
    }

    /// `FPProcessNaNs` and `FPProcessNaNs3`: a signaling NaN before a quiet one, each in the
    /// operands' order.
    fn nans(&mut self, f: Format, operands: &[Number]) -> Option<u64> {
        let pick = |class| operands.iter().find(|n| n.class == class);
        let n = pick(Class::Signaling).or_else(|| pick(Class::Quiet))?;
        Some(self.nan(f, n))
    }

    pub(crate) fn add(&mut self, f: Format, a: u64, b: u64) -> u64 {
        self.add_or_subtract(f, a, b, false)
    }

    pub(crate) fn sub(&mut self, f: Format, a: u64, b: u64) -> u64 {
        self.add_or_subtract(f, a, b, true)
    }

    fn add_or_subtract(&mut self, f: Format, a: u64, b: u64, subtract: bool) -> u64 {
        let (a, mut b) = (self.unpack(f, a), self.unpack(f, b));
        if let Some(r) = self.nans(f, &[a, b]) {
            return r;
        }
        b.sign ^= subtract;
        if a.is_infinite() && b.is_infinite() && a.sign != b.sign {
            self.invalid(f)
        } else if a.is_infinite() {
            f.infinity(a.sign)
        } else if b.is_infinite() {
            f.infinity(b.sign)
        } else if a.is_zero() && b.is_zero() && a.sign == b.sign {
            f.zero(a.sign)
        } else {
            self.round_sum(f, a.exact().plus(b.exact()))
        }
    }

    pub(crate) fn mul(&mut self, f: Format, a: u64, b: u64) -> u64 {
        self.multiply(f, a, b, false)
    }

    /// `FMULX`: infinity times zero is 2.0.
    pub(crate) fn mulx(&mut self, f: Format, a: u64, b: u64) -> u64 {
        self.multiply(f, a, b, true)
    }

    fn multiply(&mut self, f: Format, a: u64, b: u64, extended: bool) -> u64 {
        let (a, b) = (self.unpack(f, a), self.unpack(f, b));
        if let Some(r) = self.nans(f, &[a, b]) {
            return r;
        }
        let sign = a.sign != b.sign;
        if (a.is_infinite() && b.is_zero()) || (a.is_zero() && b.is_infinite()) {
            if extended { f.two(sign) } else { self.invalid(f) }
        } else if a.is_infinite() || b.is_infinite() {
            f.infinity(sign)
        } else if a.is_zero() || b.is_zero() {
            f.zero(sign)
        } else {
            self.round(f, a.exact().times(b.exact()))
        }
    }

    /// `FPMulAdd`: `addend + a * b`, rounded once.
    pub(crate) fn mul_add(&mut self, f: Format, addend: u64, a: u64, b: u64) -> u64 {
        let (c, a, b) = (self.unpack(f, addend), self.unpack(f, a), self.unpack(f, b));
        let undefined = (a.is_infinite() && b.is_zero()) || (a.is_zero() && b.is_infinite());
        let nan = self.nans(f, &[c, a, b]);
        if c.class == Class::Quiet && undefined {
            return self.invalid(f);
        }
        match nan {
            Some(r) => r,
            None => self.fused(f, c, a, b),
        }
    }

    /// `FPMulAddH`: half precision factors into a single precision sum.
    pub(crate) fn mul_add_long(&mut self, addend: u64, a: u64, b: u64) -> u64 {
        let (c, a, b) = (self.unpack(SINGLE, addend), self.unpack(HALF, a), self.unpack(HALF, b));
        let undefined = (a.is_infinite() && b.is_zero()) || (a.is_zero() && b.is_infinite());
        let widened = |n: Number| {
            let bits = if n.is_nan() { convert_nan(HALF, SINGLE, n.bits) } else { n.bits };
            Number { bits, ..n }
        };
        let nan = self.nans(SINGLE, &[c, widened(a), widened(b)]);
        if c.class == Class::Quiet && undefined {
            return self.invalid(SINGLE);
        }
        match nan {
            Some(r) => r,
            None => self.fused(SINGLE, c, a, b),
        }
    }

    fn fused(&mut self, f: Format, c: Number, a: Number, b: Number) -> u64 {
        let sign = a.sign != b.sign;
        let infinite = a.is_infinite() || b.is_infinite();
        let zero = a.is_zero() || b.is_zero();
        if (a.is_infinite() && b.is_zero()) || (a.is_zero() && b.is_infinite()) || (c.is_infinite() && infinite && c.sign != sign) {
            self.invalid(f)
        } else if c.is_infinite() {
            f.infinity(c.sign)
        } else if infinite {
            f.infinity(sign)
        } else if c.is_zero() && zero && c.sign == sign {
            f.zero(c.sign)
        } else {
            let sum = c.exact().plus(a.exact().times(b.exact()));
            self.round_sum(f, sum)
        }
    }

    /// `FRECPS`: `2 - a * b`.
    pub(crate) fn recip_step(&mut self, f: Format, a: u64, b: u64) -> u64 {
        self.step(f, a, b, false)
    }

    /// `FRSQRTS`: `(3 - a * b) / 2`.
    pub(crate) fn rsqrt_step(&mut self, f: Format, a: u64, b: u64) -> u64 {
        self.step(f, a, b, true)
    }

    fn step(&mut self, f: Format, a: u64, b: u64, root: bool) -> u64 {
        let (a, b) = (self.unpack(f, f.neg(a)), self.unpack(f, b));
        if let Some(r) = self.nans(f, &[a, b]) {
            return r;
        }
        let sign = a.sign != b.sign;
        if (a.is_infinite() && b.is_zero()) || (a.is_zero() && b.is_infinite()) {
            if root { f.three_halves() } else { f.two(false) }
        } else if a.is_infinite() || b.is_infinite() {
            f.infinity(sign)
        } else {
            let constant = Exact { sign: false, exponent: 0, mantissa: if root { 3 } else { 2 } };
            let sum = constant.plus(a.exact().times(b.exact()));
            self.round_sum(f, sum.map(|x| Exact { exponent: x.exponent - i32::from(root), ..x }))
        }
    }

    pub(crate) fn div(&mut self, f: Format, a: u64, b: u64) -> u64 {
        let (a, b) = (self.unpack(f, a), self.unpack(f, b));
        if let Some(r) = self.nans(f, &[a, b]) {
            return r;
        }
        let sign = a.sign != b.sign;
        if (a.is_infinite() && b.is_infinite()) || (a.is_zero() && b.is_zero()) {
            self.invalid(f)
        } else if a.is_infinite() || b.is_zero() {
            if !a.is_infinite() {
                self.flags |= fpsr::DZC;
            }
            f.infinity(sign)
        } else if a.is_zero() || b.is_infinite() {
            f.zero(sign)
        } else {
            // Both with the top bit at 52, so the quotient has 70 or 71 bits.
            let (up_a, up_b) = (a.mantissa.leading_zeros() - 11, b.mantissa.leading_zeros() - 11);
            let dividend = u128::from(a.mantissa << up_a) << 70;
            let divisor = u128::from((b.mantissa << up_b).max(1));
            let quotient = (dividend / divisor) << 1 | u128::from(dividend % divisor != 0);
            let exponent = (a.exponent - up_a as i32) - (b.exponent - up_b as i32) - 71;
            self.round(f, Exact { sign, exponent, mantissa: quotient })
        }
    }

    pub(crate) fn sqrt(&mut self, f: Format, a: u64) -> u64 {
        let a = self.unpack(f, a);
        if a.is_nan() {
            self.nan(f, &a)
        } else if a.is_zero() {
            f.zero(a.sign)
        } else if a.sign {
            self.invalid(f)
        } else if a.is_infinite() {
            f.infinity(false)
        } else {
            // An even exponent and the top bit at 124 or 125: the root has 63 bits, more than
            // any format's precision.
            let mut up = a.mantissa.leading_zeros() + 61;
            if (a.exponent - up as i32) & 1 != 0 {
                up += 1;
            }
            let wide = u128::from(a.mantissa) << up;
            let root = wide.isqrt();
            let mantissa = root << 1 | u128::from(root * root != wide);
            let exponent = (a.exponent - up as i32) / 2 - 1;
            self.round(f, Exact { sign: false, exponent, mantissa })
        }
    }

    pub(crate) fn max(&mut self, f: Format, a: u64, b: u64) -> u64 {
        self.extreme(f, a, b, true)
    }

    pub(crate) fn min(&mut self, f: Format, a: u64, b: u64) -> u64 {
        self.extreme(f, a, b, false)
    }

    fn extreme(&mut self, f: Format, a: u64, b: u64, max: bool) -> u64 {
        let (a, b) = (self.unpack(f, a), self.unpack(f, b));
        if let Some(r) = self.nans(f, &[a, b]) {
            return r;
        }
        let first = if max { a.key() > b.key() } else { a.key() < b.key() };
        let n = if first { a } else { b };
        match n.class {
            Class::Zero => f.zero(if max { a.sign && b.sign } else { a.sign || b.sign }),
            _ => n.bits,
        }
    }

    pub(crate) fn max_number(&mut self, f: Format, a: u64, b: u64) -> u64 {
        let (a, b) = self.prefer_number(f, a, b, f.infinity(true));
        self.max(f, a, b)
    }

    pub(crate) fn min_number(&mut self, f: Format, a: u64, b: u64) -> u64 {
        let (a, b) = self.prefer_number(f, a, b, f.infinity(false));
        self.min(f, a, b)
    }

    /// For `FPMaxNum` and `FPMinNum`: a quiet NaN against anything else loses.
    fn prefer_number(&mut self, f: Format, a: u64, b: u64, lose: u64) -> (u64, u64) {
        let quiet = |v: u64| f.abs(v) >= f.default_nan();
        match (quiet(a), quiet(b)) {
            (true, false) => (lose, b),
            (false, true) => (a, lose),
            _ => (a, b),
        }
    }

    /// The order of two numbers, `None` when either is a NaN; `signals` makes a quiet NaN invalid
    /// too.
    fn order(&mut self, f: Format, a: u64, b: u64, signals: bool) -> Option<Ordering> {
        let (a, b) = (self.unpack(f, a), self.unpack(f, b));
        if a.is_nan() || b.is_nan() {
            if signals || a.class == Class::Signaling || b.class == Class::Signaling {
                self.flags |= fpsr::IOC;
            }
            return None;
        }
        Some(a.key().cmp(&b.key()))
    }

    /// `FCMP` and `FCMPE`: NZCV.
    pub(crate) fn compare(&mut self, f: Format, a: u64, b: u64, signals: bool) -> u8 {
        match self.order(f, a, b, signals) {
            None => 0b0011,
            Some(Ordering::Equal) => 0b0110,
            Some(Ordering::Less) => 0b1000,
            Some(Ordering::Greater) => 0b0010,
        }
    }

    pub(crate) fn equal(&mut self, f: Format, a: u64, b: u64) -> bool {
        self.order(f, a, b, false) == Some(Ordering::Equal)
    }

    pub(crate) fn greater_or_equal(&mut self, f: Format, a: u64, b: u64) -> bool {
        matches!(self.order(f, a, b, true), Some(Ordering::Greater | Ordering::Equal))
    }

    pub(crate) fn greater(&mut self, f: Format, a: u64, b: u64) -> bool {
        self.order(f, a, b, true) == Some(Ordering::Greater)
    }

    /// `FRECPE`.
    pub(crate) fn recip(&mut self, f: Format, value: u64) -> u64 {
        let a = self.unpack(f, value);
        if a.is_nan() {
            return self.nan(f, &a);
        }
        if a.is_infinite() {
            return f.zero(a.sign);
        }
        if a.is_zero() {
            self.flags |= fpsr::DZC;
            return f.infinity(a.sign);
        }
        // Smaller than a quarter of the smallest normal number: the reciprocal overflows.
        let top = a.exponent + 63 - a.mantissa.leading_zeros() as i32;
        if top < f.minimum() - 2 {
            let infinite = match self.mode() {
                Rounding::PosInf => !a.sign,
                Rounding::NegInf => a.sign,
                Rounding::Zero => false,
                _ => true,
            };
            self.flags |= fpsr::OFC | fpsr::IXC;
            return if infinite { f.infinity(a.sign) } else { f.largest(a.sign) };
        }
        if self.flushes(f) && top >= -f.minimum() {
            self.flags |= fpsr::UFC;
            return f.zero(a.sign);
        }
        let mut fraction = (value & f.fraction_mask()) << (52 - f.fraction);
        let mut exponent = ((value >> f.fraction) & f.max_exponent()) as i64;
        let mask = (1u64 << 52) - 1;
        if exponent == 0 {
            if fraction & (1 << 51) == 0 {
                exponent = -1;
                fraction = (fraction << 2) & mask;
            } else {
                fraction = (fraction << 1) & mask;
            }
        }
        let scaled = 0x100 | (fraction >> 44);
        let mut result_exponent = 2 * i64::from(f.bias()) - 1 - exponent;
        let mut fraction = (recip_estimate(scaled) & 0xff) << 44;
        if result_exponent == 0 {
            fraction = (1 << 51) | (fraction >> 1);
        } else if result_exponent == -1 {
            fraction = (1 << 50) | (fraction >> 2);
            result_exponent = 0;
        }
        f.pack(a.sign, result_exponent as u64 & f.max_exponent(), fraction >> (52 - f.fraction))
    }

    /// `FRSQRTE`.
    pub(crate) fn rsqrt(&mut self, f: Format, value: u64) -> u64 {
        let a = self.unpack(f, value);
        if a.is_nan() {
            return self.nan(f, &a);
        }
        if a.is_zero() {
            self.flags |= fpsr::DZC;
            return f.infinity(a.sign);
        }
        if a.sign {
            return self.invalid(f);
        }
        if a.is_infinite() {
            return f.zero(false);
        }
        let mask = (1u64 << 52) - 1;
        let mut fraction = (value & f.fraction_mask()) << (52 - f.fraction);
        let mut exponent = ((value >> f.fraction) & f.max_exponent()) as i64;
        if exponent == 0 {
            while fraction != 0 && fraction & (1 << 51) == 0 {
                fraction = (fraction << 1) & mask;
                exponent -= 1;
            }
            fraction = (fraction << 1) & mask;
        }
        let scaled = if exponent & 1 == 0 { 0x100 | (fraction >> 44) } else { 0x80 | (fraction >> 45) };
        let result_exponent = (3 * i64::from(f.bias()) - 1 - exponent) >> 1;
        let estimate = rsqrt_estimate(scaled) & 0xff;
        f.pack(false, result_exponent as u64 & f.max_exponent(), estimate << (f.fraction - 8))
    }

    /// `FRECPX`.
    pub(crate) fn recip_exponent(&mut self, f: Format, value: u64) -> u64 {
        let a = self.unpack(f, value);
        if a.is_nan() {
            return self.nan(f, &a);
        }
        // For a zero or a denormal, the largest exponent a normal number has.
        let exponent = ((value >> f.fraction) & f.max_exponent()).max(1);
        f.pack(a.sign, !exponent & f.max_exponent(), 0)
    }

    /// `FPToFixed`: to an integer of `bits` bits with `fbits` below the point, saturating.
    pub(crate) fn float_to_fixed(&mut self, f: Format, value: u64, fbits: u32, bits: u32, unsigned: bool, rounding: Rounding) -> u64 {
        let a = self.unpack(f, value);
        if a.is_nan() {
            self.flags |= fpsr::IOC;
            return 0;
        }
        let (min, max) = if unsigned { (0, (1i128 << bits) - 1) } else { (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1) };
        let mask = u64::MAX >> (64 - bits);
        if a.is_infinite() {
            self.flags |= fpsr::IOC;
            return (if a.sign { min } else { max }) as u64 & mask;
        }
        let w = whole(u128::from(a.mantissa), -(a.exponent + fbits as i32));
        let magnitude = w.integer + u128::from(round_up(rounding, a.sign, &w));
        let signed = if a.sign { -(magnitude as i128) } else { magnitude as i128 };
        let result = signed.clamp(min, max);
        if result != signed {
            self.flags |= fpsr::IOC;
        } else if w.inexact {
            self.flags |= fpsr::IXC;
        }
        result as u64 & mask
    }

    /// `FixedToFP`: an integer of `bits` bits with `fbits` below the point.
    pub(crate) fn fixed_to_float(&mut self, f: Format, value: u64, fbits: u32, bits: u32, unsigned: bool) -> u64 {
        let value = value & (u64::MAX >> (64 - bits));
        let sign = !unsigned && value >> (bits - 1) != 0;
        let magnitude = if sign { value.wrapping_neg() & (u64::MAX >> (64 - bits)) } else { value };
        if magnitude == 0 {
            return f.zero(false);
        }
        self.round(f, Exact { sign, exponent: -(fbits as i32), mantissa: u128::from(magnitude) })
    }

    /// `FJCVTZS`: a double to a 32-bit integer modulo 2^32, and whether that was exact.
    pub(crate) fn javascript(&mut self, value: u64) -> (u32, bool) {
        let denormal = DOUBLE.abs(value) != 0 && DOUBLE.abs(value) >> DOUBLE.fraction == 0;
        let a = self.unpack(DOUBLE, value);
        if a.is_nan() || a.is_infinite() {
            self.flags |= fpsr::IOC;
            return (0, false);
        }
        let w = whole(u128::from(a.mantissa), -a.exponent);
        let signed = if a.sign { -(w.integer as i128) } else { w.integer as i128 };
        let mut exact = !denormal || !a.is_zero();
        if signed < i128::from(i32::MIN) || signed > i128::from(i32::MAX) {
            self.flags |= fpsr::IOC;
            exact = false;
        } else if w.inexact {
            self.flags |= fpsr::IXC;
            exact = false;
        } else if a.sign && a.is_zero() {
            exact = false;
        }
        (signed as u32, exact)
    }

    /// `FPRoundInt`: to an integral value; `exact` says a change is inexact (`FRINTX`).
    pub(crate) fn round_integral(&mut self, f: Format, value: u64, rounding: Rounding, exact: bool) -> u64 {
        let a = self.unpack(f, value);
        if a.is_nan() {
            return self.nan(f, &a);
        }
        if a.is_infinite() {
            return f.infinity(a.sign);
        }
        if a.is_zero() {
            return f.zero(a.sign);
        }
        if a.exponent >= 0 {
            return value;
        }
        let w = whole(u128::from(a.mantissa), -a.exponent);
        let magnitude = w.integer + u128::from(round_up(rounding, a.sign, &w));
        if exact && w.inexact {
            self.flags |= fpsr::IXC;
        }
        // At most the format's precision, so this packs exactly and raises nothing.
        self.round_as(f, Exact { sign: a.sign, exponent: 0, mantissa: magnitude }, Rounding::Zero, false)
    }

    /// `FPRoundIntN` (`FRINT32*`, `FRINT64*`): to an integral value that fits `bits` bits.
    pub(crate) fn round_within(&mut self, f: Format, value: u64, rounding: Rounding, bits: u32) -> u64 {
        let lowest = f.pack(true, (f.bias() + bits as i32 - 1) as u64, 0);
        let a = self.unpack(f, value);
        if a.is_nan() || a.is_infinite() {
            self.flags |= fpsr::IOC;
            return lowest;
        }
        if a.is_zero() {
            return f.zero(a.sign);
        }
        let w = whole(u128::from(a.mantissa), -a.exponent);
        let magnitude = w.integer + u128::from(round_up(rounding, a.sign, &w));
        if magnitude > (1u128 << (bits - 1)) - u128::from(!a.sign) {
            self.flags |= fpsr::IOC;
            return lowest;
        }
        if w.inexact {
            self.flags |= fpsr::IXC;
        }
        self.round_as(f, Exact { sign: a.sign, exponent: 0, mantissa: magnitude }, Rounding::Zero, false)
    }

    /// `FPConvert`: between half, single and double precision.
    pub(crate) fn convert(&mut self, from: Format, to: Format, value: u64, rounding: Rounding) -> u64 {
        let a = self.unpack_as(from, value, true);
        let alternative = to == HALF && self.set(fpcr::AHP);
        if a.is_nan() {
            if a.class == Class::Signaling || alternative {
                self.flags |= fpsr::IOC;
            }
            if alternative {
                to.zero(a.sign)
            } else if self.set(fpcr::DN) {
                to.default_nan()
            } else {
                convert_nan(from, to, value)
            }
        } else if a.is_infinite() {
            if alternative {
                self.flags |= fpsr::IOC;
                (to.sign_bit() * u64::from(a.sign)) | (to.sign_bit() - 1)
            } else {
                to.infinity(a.sign)
            }
        } else if a.is_zero() {
            to.zero(a.sign)
        } else {
            self.round_as(to, a.exact(), rounding, true)
        }
    }

    /// `BFCVT`: single precision to BFloat16.
    pub(crate) fn convert_bfloat(&mut self, value: u64) -> u64 {
        let a = self.unpack(SINGLE, value);
        if a.is_nan() {
            if a.class == Class::Signaling {
                self.flags |= fpsr::IOC;
            }
            if self.set(fpcr::DN) { BFLOAT.default_nan() } else { convert_nan(SINGLE, BFLOAT, value) }
        } else if a.is_infinite() {
            BFLOAT.infinity(a.sign)
        } else if a.is_zero() {
            BFLOAT.zero(a.sign)
        } else {
            self.round(BFLOAT, a.exact())
        }
    }
}

/// `FPConvertNaN`: the sign and the payload's top bits, quiet.
fn convert_nan(from: Format, to: Format, value: u64) -> u64 {
    let sign = value & from.sign_bit() != 0;
    let payload = (value & from.fraction_mask()) << (64 - from.fraction);
    to.infinity(sign) | to.quiet_bit() | (payload >> (64 - to.fraction))
}

/// `BFDOT`'s and `BFMMLA`'s arithmetic (`FEAT_BF16` without `FEAT_EBF16`): single precision,
/// denormals flushed, every NaN the default one, rounded to odd, no flags and no `FPCR`.
pub(crate) mod bfloat {
    use super::{Exact, Format, SINGLE, whole};

    struct Parts {
        nan: bool,
        infinite: bool,
        sign: bool,
        exact: Exact,
    }

    fn parts(value: u64) -> Parts {
        let exponent = (value >> 23) & 0xff;
        let fraction = value & 0x7f_ffff;
        let sign = value & SINGLE.sign_bit() != 0;
        let mantissa = if exponent == 0 || exponent == 0xff { 0 } else { u128::from(fraction | 0x80_0000) };
        Parts {
            nan: exponent == 0xff && fraction != 0,
            infinite: exponent == 0xff && fraction == 0,
            sign,
            exact: Exact { sign, exponent: exponent as i32 - 150, mantissa },
        }
    }

    fn round(x: Exact) -> u64 {
        const F: Format = SINGLE;
        let top = x.exponent + 127 - x.mantissa.leading_zeros() as i32;
        if x.mantissa == 0 || top < -126 {
            return F.zero(x.sign);
        }
        let w = whole(x.mantissa, top - 23 - x.exponent);
        let integer = w.integer as u64 | u64::from(w.inexact);
        let biased = (top + 127) as u64;
        if biased >= 0xff { F.infinity(x.sign) } else { F.pack(x.sign, biased, integer) }
    }

    fn mul(a: u64, b: u64) -> u64 {
        let (a, b) = (parts(a), parts(b));
        let zero = |p: &Parts| !p.infinite && p.exact.mantissa == 0;
        let sign = a.sign != b.sign;
        if a.nan || b.nan || (a.infinite && zero(&b)) || (zero(&a) && b.infinite) {
            SINGLE.default_nan()
        } else if a.infinite || b.infinite {
            SINGLE.infinity(sign)
        } else if zero(&a) || zero(&b) {
            SINGLE.zero(sign)
        } else {
            round(a.exact.times(b.exact))
        }
    }

    fn add(a: u64, b: u64) -> u64 {
        let (a, b) = (parts(a), parts(b));
        let zero = |p: &Parts| !p.infinite && p.exact.mantissa == 0;
        if a.nan || b.nan || (a.infinite && b.infinite && a.sign != b.sign) {
            SINGLE.default_nan()
        } else if a.infinite {
            SINGLE.infinity(a.sign)
        } else if b.infinite {
            SINGLE.infinity(b.sign)
        } else if zero(&a) && zero(&b) && a.sign == b.sign {
            SINGLE.zero(a.sign)
        } else {
            a.exact.plus(b.exact).map_or(0, round)
        }
    }

    /// `addend + (a0 * b0 + a1 * b1)`, each factor a BFloat16.
    pub(crate) fn dot_add(addend: u32, a: [u16; 2], b: [u16; 2]) -> u32 {
        let widen = |v: u16| u64::from(v) << 16;
        let first = mul(widen(a[0]), widen(b[0]));
        let second = mul(widen(a[1]), widen(b[1]));
        add(u64::from(addend), add(first, second)) as u32
    }
}
