//! What gl.rs works out by itself; `apps/simee/tests/e2e_host_app.rs` draws with it.

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use super::super::bionic::{
    sockets::old_address,
    text::{ilogb, ilogbf},
};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use super::super::gl::bytes;
use super::super::gl::{configuration, find, turned, visual};

#[test]
fn a_window_is_asked_for_off_screen() {
    const TYPE: i32 = 0x3033;
    // None is asked for: a window's is meant.
    assert_eq!(configuration(&[(0x3024, 8)]), [(0x3024, 8), (TYPE, 1)]);
    // A window that also is recordable; a window or a pbuffer; only a pbuffer; any.
    assert_eq!(configuration(&[(TYPE, 4), (0x3142, 1), (0x3147, 1)]), [(TYPE, 1)]);
    assert_eq!(configuration(&[(TYPE, 5)]), [(TYPE, 1)]);
    assert_eq!(configuration(&[(TYPE, 1), (0x3021, 8)]), [(0x3021, 8), (TYPE, 1)]);
    assert_eq!(configuration(&[(TYPE, -1)]), [(TYPE, -1)]);
}

#[test]
fn a_configuration_has_androids_number_for_its_pixels() {
    assert_eq!([[8, 8, 8, 8], [8, 8, 8, 0], [5, 6, 5, 0], [10, 10, 10, 2]].map(visual), [1, 2, 4, 43]);
}

#[test]
fn a_picture_is_turned_upside_down() {
    let mut odd = *b"aabbcc";
    turned(&mut odd, 2);
    assert_eq!(&odd, b"ccbbaa");
    let mut even = *b"abcd";
    turned(&mut even, 2);
    assert_eq!(&even, b"cdab");
    turned(&mut [], 4);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn a_byte_is_extended_in_the_register_it_comes_in() {
    assert_eq!(bytes(b"glColorMask"), [0, 1, 2, 3]);
    assert_eq!(bytes(b"glUniformMatrix4x3fv"), [2]);
    assert_eq!(bytes(b"glProgramUniformMatrix4fvEXT"), [3]);
    assert_eq!(bytes(b"glTexStorage2DMultisample"), [5]);
    assert_eq!(bytes(b"glTexStorage3DMultisampleOES"), [6]);
    assert!(bytes(b"glTexImage2D").is_empty() && bytes(b"glClear").is_empty());
}

#[test]
fn without_the_renderer_there_is_no_function() {
    for name in [c"glClear", c"eglGetDisplay", c"glob", c"e", c"gl", c"egl", c"", c"eglfs"] {
        assert_eq!(find(name), None, "{name:?}");
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
/// As bionic's: `FP_ILOGB0` is `-INT_MAX`, and `FP_ILOGBNAN` `INT_MAX`.
#[test]
fn what_has_no_exponent_gets_androids_numbers() {
    assert_eq!([1.0, 0.75, -1024.0, f64::MIN_POSITIVE / 2.0].map(|a| ilogb(a)), [0, -1, 10, -1023]);
    assert_eq!([0.0, -0.0, f64::INFINITY, f64::NAN].map(|a| ilogb(a)), [-i32::MAX, -i32::MAX, i32::MAX, i32::MAX]);
    assert_eq!([8.0, f32::MIN_POSITIVE / 2.0, 0.0].map(|a| ilogbf(a)), [3, -127, -i32::MAX]);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn an_address_may_be_written_in_the_forms_of_old() {
    for (text, address) in [
        ("127.0.0.1", Some([127, 0, 0, 1])),
        ("127.1", Some([127, 0, 0, 1])),
        ("10.1.258", Some([10, 1, 1, 2])),
        ("0x7f.0.0.010", Some([127, 0, 0, 8])),
        ("4294967295", Some([255; 4])),
        ("1.2.3.4 rest", Some([1, 2, 3, 4])),
        ("4294967296", None),
        ("1.2.3.256", None),
        ("256.1", None),
        ("1.2.3.4.5", None),
        ("08.1", None),
        ("+1.2", None),
        ("1..2", None),
        ("", None),
        ("host", None),
    ] {
        assert_eq!(old_address(text), address, "{text:?}");
    }
}

#[test]
fn a_picture_for_a_texture_has_its_rows_together_and_covers_when_it_is_opaque() {
    use crate::film::{covering, rows};
    assert_eq!(rows(vec![1, 2, 0, 3, 4, 0, 5, 6, 0], 3, 2, 3), [1, 2, 3, 4, 5, 6]);
    assert_eq!(rows(vec![1, 2, 3, 4], 2, 2, 2), [1, 2, 3, 4]);
    assert_eq!(rows(Vec::new(), 4, 4, 0), []);
    let mut pixels = [1, 2, 3, 0, 4, 5, 6, 128];
    covering(&mut pixels);
    assert_eq!(pixels, [1, 2, 3, 255, 4, 5, 6, 255]);
}
