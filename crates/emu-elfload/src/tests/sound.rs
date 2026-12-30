//! AAudio and the camera's list, called by name as a library's code would. The answers are an emulator's (Android 16).

use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Duration;

use crate::audio::playing;

macro_rules! f {
    ($name:literal, fn($($t:ty),*) $(-> $r:ty)?) => {{
        let at = crate::bionic::find($name).unwrap_or_else(|| panic!("{:?} isn't there", $name));
        std::mem::transmute::<*const c_void, unsafe extern "C" fn($($t),*) $(-> $r)?>(at as *const c_void)
    }};
}

type P = *mut c_void;
type Fill = extern "C" fn(P, P, P, c_int) -> c_int;

/// Opens one after `set` has told its builder; the error, or the stream.
fn opened(set: impl Fn(P)) -> Result<P, c_int> {
    let (mut b, mut s) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: AAudio's functions of these types, with places of this function's.
    unsafe {
        assert_eq!(f!(c"AAudio_createStreamBuilder", fn(*mut P) -> c_int)(&mut b), 0);
        set(b);
        let answer = f!(c"AAudioStreamBuilder_openStream", fn(P, *mut P) -> c_int)(b, &mut s);
        assert_eq!(f!(c"AAudioStreamBuilder_delete", fn(P) -> c_int)(b), 0);
        if answer == 0 { Ok(s) } else { Err(answer) }
    }
}

#[test]
fn a_speaker_plays_at_its_rate() {
    const MS: i64 = 1_000_000;
    let mut p = playing(48_000, 0);
    assert_eq!(p.given(480, 0), (480, 0, 0));
    assert_eq!(p.given(480, 5 * MS), (960, 240, 0));
    // Steps shorter than a frame add up.
    for n in 1..=1000 {
        p.given(0, 5 * MS + n * 5_000);
    }
    assert_eq!(p.given(0, 10 * MS), (960, 480, 0));
    assert_eq!(p.given(0, 20 * MS), (960, 960, 0), "all of it, just in time");
    assert_eq!((p.given(0, 30 * MS), p.given(48, 90 * MS)), ((960, 960, 1), (1008, 960, 1)), "one gap, however long");
    assert_eq!(p.given(0, 89 * MS), (1008, 960, 1), "a clock that goes back");
    assert_eq!(p.given(0, i64::MAX), (1008, 1008, 2));
}

#[test]
fn a_stream_has_androids_states() {
    let s = opened(|_| ()).unwrap();
    // SAFETY: AAudio's functions of these types, and a stream that is open.
    unsafe {
        let [state, start, pause, stop, flush, release, close] = [
            f!(c"AAudioStream_getState", fn(P) -> c_int),
            f!(c"AAudioStream_requestStart", fn(P) -> c_int),
            f!(c"AAudioStream_requestPause", fn(P) -> c_int),
            f!(c"AAudioStream_requestStop", fn(P) -> c_int),
            f!(c"AAudioStream_requestFlush", fn(P) -> c_int),
            f!(c"AAudioStream_release", fn(P) -> c_int),
            f!(c"AAudioStream_close", fn(P) -> c_int),
        ];
        let then = |ask: unsafe extern "C" fn(P) -> c_int| (ask(s), state(s));
        assert_eq!(state(s), 2);
        assert_eq!([then(flush), then(pause), then(stop), then(pause), then(flush)], [(0, 8), (0, 6), (0, 10), (0, 6), (0, 8)]);
        assert_eq!([then(flush), then(stop), then(start), then(start), then(flush)], [(0, 8), (-895, 8), (0, 4), (-895, 4), (-895, 4)]);
        let wait = f!(c"AAudioStream_waitForStateChange", fn(P, c_int, *mut c_int, i64) -> c_int);
        let mut now = 77;
        assert_eq!((wait(s, 4, &mut now, 1_000_000), now), (-885, 4));
        let other = s as usize;
        let later = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            f!(c"AAudioStream_requestPause", fn(P) -> c_int)(other as P)
        });
        assert_eq!((wait(s, 4, &mut now, 20_000_000_000), now, later.join().unwrap()), (0, 6, 0));
        assert_eq!([then(pause), then(start), then(stop), then(stop)], [(0, 6), (0, 4), (0, 10), (0, 10)]);
        assert_eq!(
            [then(release), then(start), then(pause), then(stop), then(flush)],
            [(0, 11), (-895, 11), (-895, 11), (-895, 11), (-895, 11)]
        );
        assert_eq!((close(s), close(std::ptr::null_mut())), (0, -886));
    }
}

#[test]
fn sound_is_taken_as_it_is_played() {
    let s = opened(|_| ()).unwrap();
    // SAFETY: AAudio's functions of these types, a stream that is open, and as much sound as is said, two floats a frame.
    unsafe {
        let write = f!(c"AAudioStream_write", fn(P, *const f32, c_int, i64) -> c_int);
        let sound = vec![0f32; 2 * 4800];
        let get = |name: &CStr| {
            let at = crate::bionic::find(name).unwrap() as *const c_void;
            std::mem::transmute::<*const c_void, unsafe extern "C" fn(P) -> c_int>(at)(s)
        };
        let room = get(c"AAudioStream_getBufferSizeInFrames");
        assert_eq!((write(s, sound.as_ptr(), -1, 0), write(s, std::ptr::null(), 5, 0), write(s, sound.as_ptr(), 0, 0)), (-898, -886, 0));
        assert_eq!(f!(c"AAudioStream_read", fn(P, *mut f32, c_int, i64) -> c_int)(s, std::ptr::null_mut(), 10, 0), -890);
        assert_eq!((write(s, sound.as_ptr(), 4800, 0), write(s, sound.as_ptr(), 4800, 1_000_000)), (room, 0), "until it is full");
        assert_eq!(f!(c"AAudioStream_requestStart", fn(P) -> c_int)(s), 0);
        let began = std::time::Instant::now();
        assert_eq!(write(s, sound.as_ptr(), 4800, 20_000_000_000), 4800);
        assert!(began.elapsed() >= Duration::from_millis(98), "a tenth of a second of it, less what the clock rounds");
        let (mut frame, mut at) = (0i64, 0i64);
        assert_eq!(f!(c"AAudioStream_getTimestamp", fn(P, c_int, *mut i64, *mut i64) -> c_int)(s, 1, &mut frame, &mut at), 0);
        assert!(frame >= 4800 && at > 0);
        let size = f!(c"AAudioStream_setBufferSizeInFrames", fn(P, c_int) -> c_int);
        assert_eq!(
            (size(s, -1), size(s, 1 << 28)),
            (get(c"AAudioStream_getFramesPerBurst"), get(c"AAudioStream_getBufferCapacityInFrames"))
        );
        f!(c"AAudioStream_close", fn(P) -> c_int)(s);
    }
}

#[test]
fn a_library_is_asked_for_its_sound() {
    static CALLS: AtomicI32 = AtomicI32::new(0);
    extern "C" fn fill(_stream: P, user: P, sound: P, frames: c_int) -> c_int {
        // SAFETY: room for a frame's bytes as often as is said: mono, of 16 bits.
        unsafe { sound.cast::<i16>().write_bytes(1, frames as usize) };
        assert_eq!((user as usize, frames), (0x77, 256));
        c_int::from(CALLS.fetch_add(1, Ordering::Relaxed) == 4)
    }
    let s = opened(|b| {
        // SAFETY: a builder's functions of these types.
        unsafe {
            f!(c"AAudioStreamBuilder_setDataCallback", fn(P, Fill, P))(b, fill, 0x77 as P);
            f!(c"AAudioStreamBuilder_setFramesPerDataCallback", fn(P, c_int))(b, 256);
            f!(c"AAudioStreamBuilder_setChannelCount", fn(P, c_int))(b, 1);
            f!(c"AAudioStreamBuilder_setFormat", fn(P, c_int))(b, 1);
        }
    })
    .unwrap();
    // SAFETY: AAudio's functions of these types, and a stream that is open.
    unsafe {
        assert_eq!(f!(c"AAudioStream_write", fn(P, *const i16, c_int, i64) -> c_int)(s, [0i16; 4].as_ptr(), 4, 0), -895);
        assert_eq!(f!(c"AAudioStream_requestStart", fn(P) -> c_int)(s), 0);
        let mut now = 0;
        assert_eq!(f!(c"AAudioStream_waitForStateChange", fn(P, c_int, *mut c_int, i64) -> c_int)(s, 4, &mut now, 20_000_000_000), 0);
        assert_eq!((now, CALLS.load(Ordering::Relaxed)), (10, 5), "it said that it has no more");
        assert_eq!(f!(c"AAudioStream_getFramesWritten", fn(P) -> i64)(s), 5 * 256);
        f!(c"AAudioStream_close", fn(P) -> c_int)(s);
    }
}

#[test]
fn a_stream_is_opened_as_android_does() {
    let with = |name: &'static CStr, value: c_int| {
        let made = opened(|b| {
            let at = crate::bionic::find(name).unwrap() as *const c_void;
            // SAFETY: a builder's function that takes a number.
            unsafe { std::mem::transmute::<*const c_void, unsafe extern "C" fn(P, c_int)>(at)(b, value) };
        });
        made.map(|s| {
            let get = |name: &CStr| {
                let at = crate::bionic::find(name).unwrap() as *const c_void;
                // SAFETY: a stream's function that answers a number.
                unsafe { std::mem::transmute::<*const c_void, unsafe extern "C" fn(P) -> c_int>(at)(s) }
            };
            let of =
                [c"AAudioStream_getSampleRate", c"AAudioStream_getChannelCount", c"AAudioStream_getFormat", c"AAudioStream_getChannelMask"]
                    .map(get);
            get(c"AAudioStream_close");
            of
        })
    };
    let (rate, channels, format) =
        (c"AAudioStreamBuilder_setSampleRate", c"AAudioStreamBuilder_setChannelCount", c"AAudioStreamBuilder_setFormat");
    assert_eq!([with(rate, 7999), with(rate, 8000), with(rate, 2_000_000)], [Err(-880), Ok([8000, 2, 2, 3]), Err(-880)]);
    assert_eq!([with(channels, 1), with(channels, 6), with(channels, 40)], [Ok([48_000, 1, 2, 0]), Ok([48_000, 6, 2, 0]), Err(-882)]);
    assert_eq!([with(format, 3), with(format, 9), with(format, -1)], [Ok([48_000, 2, 3, 3]), Err(-898), Err(-883)]);
    assert_eq!(
        [with(c"AAudioStreamBuilder_setDirection", 7), with(c"AAudioStreamBuilder_setDirection", 1)],
        [Err(-898), Err(-889)],
        "no microphone"
    );
    assert_eq!(
        [with(c"AAudioStreamBuilder_setBufferCapacityInFrames", -1), with(c"AAudioStreamBuilder_setPerformanceMode", 99)],
        [Err(-882), Err(-898)]
    );
    assert_eq!(with(c"AAudioStreamBuilder_setFramesPerDataCallback", 20_000), Ok([48_000, 2, 2, 3]));
}

#[test]
fn there_is_no_camera() {
    // SAFETY: the camera manager's functions of these types.
    unsafe {
        let m = f!(c"ACameraManager_create", fn() -> P)();
        let mut list: *mut (c_int, *const c_void) = std::ptr::null_mut();
        let ask = f!(c"ACameraManager_getCameraIdList", fn(P, *mut *mut (c_int, *const c_void)) -> c_int);
        assert_eq!((ask(m, &mut list), (*list).0, ask(std::ptr::null_mut(), &mut list)), (0, 0, -10_001));
        f!(c"ACameraManager_deleteCameraIdList", fn(*mut (c_int, *const c_void)))(list);
        let open = f!(c"ACameraManager_openCamera", fn(P, *const c_char, P, *mut P) -> c_int);
        assert_eq!(open(m, c"0".as_ptr(), std::ptr::null_mut(), &mut std::ptr::null_mut()), -10_001);
        f!(c"ACameraManager_delete", fn(P))(m);
    }
}
