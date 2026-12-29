//! What needs no Android and no Mac: numbers as text, characters and error numbers.

use crate::errno;
use crate::quad::{self, Spec, parse, text};
use crate::wide::{Read, State, write};

fn shown(value: &str, letter: u8, s: Spec) -> String {
    text(parse(value.as_bytes()).value, letter, s)
}

fn with(precision: usize) -> Spec {
    Spec { precision: Some(precision), ..Spec::default() }
}

#[test]
fn a_long_double_is_written_as_android_does() {
    let s = Spec::default();
    assert_eq!(shown("0.1", b'f', with(40)), "0.1000000000000000000000000000000000048148");
    assert_eq!(shown("1e4932", b'e', with(3)), "1.000e+4932");
    assert_eq!((shown("0", b'f', s), shown("-0", b'e', s), shown("0", b'g', s)), ("0.000000".into(), "-0.000000e+00".into(), "0".into()));
    assert_eq!(
        (shown("0.5", b'f', with(0)), shown("1.5", b'f', with(0)), shown("2.5", b'f', with(0))),
        ("0".into(), "2".into(), "2".into())
    );
    assert_eq!((shown("9.996", b'f', with(2)), shown("999999.5", b'g', s)), ("10.00".into(), "1e+06".into()));
    assert_eq!(
        (shown("0.0001", b'g', s), shown("0.00001", b'g', s), shown("100000", b'g', s)),
        ("0.0001".into(), "1e-05".into(), "100000".into())
    );
    assert_eq!(shown("1", b'g', Spec { alternate: true, ..s }), "1.00000");
    assert_eq!(
        (shown("1", b'a', s), shown("0.5", b'A', s), shown("1.5", b'a', with(0))),
        ("0x1p+0".into(), "0X1P-1".into(), "0x1p+0".into())
    );
    assert_eq!((shown("inf", b'F', s), shown("-nan", b'f', s)), ("INF".into(), "-nan".into()));
    let wide = |s: Spec| Spec { width: 12, precision: Some(1), ..s };
    assert_eq!(shown("-2.25", b'f', wide(s)), "        -2.2");
    assert_eq!(shown("-2.25", b'f', wide(Spec { zero: true, ..s })), "-000000002.2");
    assert_eq!(shown("2.25", b'f', wide(Spec { left: true, plus: true, ..s })), "+2.2        ");
    assert_eq!(shown("inf", b'f', wide(Spec { zero: true, ..s })), "         inf");
}

#[test]
fn a_long_double_is_read() {
    let read = |s: &str| (parse(s.as_bytes()).length, parse(s.as_bytes()).range);
    assert_eq!(parse(b"1").value, 0x3fff << 112);
    assert_eq!(parse(b" -0x1.8p1;"), quad::Parsed { value: 0xc000_8000 << 96, length: 9, range: false });
    assert_eq!((read(""), read("+"), read("."), read("0x"), read("0xg"), read("1e"), read("1e+"), read("1.")), {
        let no = (0, false);
        (no, no, no, (1, false), (1, false), (1, false), (1, false), (2, false))
    });
    assert_eq!((read("infinite"), read("infinity"), read("nan(1_a)x"), read("nan(1")), ((3, false), (8, false), (8, false), (3, false)));
    assert_eq!((read("1e5000").1, read("1e-5000").1, read("1e99999999999999999999").1, read("0e99999").1), (true, true, true, false));
    // The largest, the smallest normal and the smallest.
    assert_eq!(parse(b"1.18973149535723176508575932662800702e4932").value, 0x7ffe_ffff_ffff_ffff_ffff_ffff_ffff_ffff);
    assert_eq!(parse(b"0x1p-16382").value, 1 << 112);
    assert_eq!((parse(b"0x1p-16494").value, parse(b"0x1p-16495").value, parse(b"0x1.1p-16495").value), (1, 0, 1));
    // A digit far behind decides a tie.
    let tie = format!("0x1.{}8", "0".repeat(28));
    assert_eq!(
        (parse(tie.as_bytes()).value, parse(format!("{tie}{}1", "0".repeat(13000)).as_bytes()).value),
        (0x3fff << 112, 0x3fff << 112 | 1)
    );
}

/// Written with 36 digits, every value is read back, and a `double` is written as the host writes it.
#[test]
fn what_is_written_is_read_back() {
    let mut n = 0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835u128;
    for _ in 0..300 {
        n = n.wrapping_mul(0xda94_2042_e4dd_58b5_0000_0000_0000_0001 | 0x1_0000_0001).rotate_left(29);
        if n >> 112 & 0x7fff != 0x7fff {
            for (letter, precision) in [(b'e', Some(35)), (b'a', None)] {
                let shown = text(n, letter, Spec { precision, ..Spec::default() });
                assert_eq!(parse(shown.as_bytes()).value, n, "{shown}");
            }
        }
        let d = (n as u64 as f64) / 4_294_967_296.0;
        assert_eq!(text(quad::of(d), b'f', with(9)), format!("{d:.9}"));
    }
}

#[test]
fn characters_are_read_a_byte_at_a_time() {
    let read = |bytes: &[u8]| State::default().read(|i| bytes.get(i).copied());
    for c in ['a', '\0', 'é', '€', '𝄞', '\u{7ff}', '\u{800}', '\u{ffff}', '\u{10ffff}'] {
        let (bytes, n) = write(u32::from(c)).unwrap();
        assert_eq!(std::str::from_utf8(&bytes[..n]).unwrap().chars().next(), Some(c));
        assert_eq!(read(&bytes[..n]), Read::Is(u32::from(c), n));
        let mut s = State::default();
        for (i, b) in bytes[..n].iter().enumerate() {
            let said = s.read(|k| (k == 0).then_some(*b));
            assert_eq!(said, if i + 1 == n { Read::Is(u32::from(c), 1) } else { Read::More });
        }
        assert!(s.is_start());
    }
    // A lone or missing continuation, too long, half of a pair, too large.
    for wrong in [&b"\x80"[..], b"\xc3a", b"\xc0\x80", b"\xe0\x80\x80", b"\xed\xa0\x80", b"\xf4\x90\x80\x80", b"\xff"] {
        assert_eq!(read(wrong), Read::Wrong, "{wrong:x?}");
    }
    assert_eq!((read(b""), write(0x20_0000)), (Read::More, None));
}

#[test]
fn error_numbers_are_androids() {
    // EAGAIN, EDEADLK, ENAMETOOLONG, ETIMEDOUT, and one that Linux doesn't have.
    assert_eq!(
        [35, 11, 63, 60, 2, 0, 67, -1, 107].map(crate::os::macos::errno::androids),
        [Some(11), Some(35), Some(36), Some(110), Some(2), Some(0), None, None, None]
    );
    assert_eq!(
        (errno::name(2), errno::name(41), errno::name(-5)),
        ("No such file or directory".into(), "Unknown error 41".into(), "Unknown error -5".into())
    );
}

#[test]
fn linux_error_numbers_are_androids_already() {
    use crate::os::linux::errno::androids;
    // EAGAIN, EDEADLK, ENAMETOOLONG, ETIMEDOUT; Android's last, one past it, and a negative one.
    assert_eq!([11, 35, 36, 110, 133, 134, -1].map(androids), [Some(11), Some(35), Some(36), Some(110), Some(133), None, None]);
}
