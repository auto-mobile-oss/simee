//! The Android Auto head unit on an Android phone's canvas (#1960), as CarPlay shows the car
//! display in an iPhone's place. The toolbar's car button starts the head unit through the API's
//! `car_start` (and `car_stop` to end it); while it runs, a poller reads its screen as the DHU's
//! PNG into a [`Pixels`] the view draws in the phone's place, and a press and release on the canvas
//! is a `tap` or `swipe` on the head unit's console, in the head unit's pixels. The poller ends
//! the view when the head unit does (its record is gone, or its screenshots keep failing), and
//! the phone comes back.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune::Pixels;
use sim_android::dhu::Command;
use sim_core::gesture::Phase;

use crate::android::Lookup;

/// A press that moves no farther than this many head unit pixels is a tap, else a swipe.
const TAP_SLOP: f32 = 12.0;

/// Pause between two screenshots of the head unit.
const POLL: Duration = Duration::from_millis(120);

/// Consecutive failed screenshots after which the head unit counts as gone.
const MISSES: u32 = 5;

/// The head unit's size before its first frame: the DHU's default resolution.
pub const DEFAULT_SIZE: (u32, u32) = (1280, 720);

/// What the slot holds: the head unit shown, the device a start in flight is for, and a count that
/// ends a start no longer wanted.
#[derive(Default)]
struct Inner {
    car: Option<Car>,
    wanted: Option<String>,
    generation: u64,
}

/// The head unit shown in a phone's place, shared between the window and the job that starts it.
#[derive(Clone, Default)]
pub struct Slot(Arc<Mutex<Inner>>);

impl Slot {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Shows `car` now (a headless scene's), ending the one shown before.
    pub fn show(&self, car: Car) {
        let mut inner = self.lock();
        inner.generation += 1;
        inner.car = Some(car);
    }

    /// A start for `udid` begins: the generation its job shows its head unit under.
    pub fn begin(&self, udid: &str) -> u64 {
        let mut inner = self.lock();
        inner.generation += 1;
        inner.wanted = Some(udid.to_owned());
        inner.generation
    }

    /// Shows `car` for the start of `generation`; `false` (and `car` dropped, its poller ended)
    /// when the window left that device or turned the head unit off meanwhile.
    pub fn show_started(&self, generation: u64, car: Car) -> bool {
        let mut inner = self.lock();
        if inner.generation != generation {
            return false;
        }
        inner.wanted = None;
        inner.car = Some(car);
        true
    }

    /// The start of `generation` failed: it is no longer wanted, so the next press starts again
    /// (#1984). A newer press or clear (another generation) is left alone.
    pub fn start_failed(&self, generation: u64) {
        let mut inner = self.lock();
        if inner.generation == generation {
            inner.wanted = None;
        }
    }

    /// Back to the phone; a start still in flight is no longer wanted.
    pub fn clear(&self) {
        let mut inner = self.lock();
        inner.generation += 1;
        inner.wanted = None;
        inner.car = None;
    }

    /// The window is on device `udid`: a head unit shown or being started for another goes.
    pub fn keep_for(&self, udid: &str) {
        let other = {
            let inner = self.lock();
            inner.car.as_ref().is_some_and(|c| c.udid != udid) || inner.wanted.as_deref().is_some_and(|w| w != udid)
        };
        if other {
            self.clear();
        }
    }

    /// The head unit shown for device `udid`: its pixels (a handle on them) and size.
    pub fn view(&self, udid: &str) -> Option<(Pixels, (u32, u32))> {
        self.lock().car.as_ref().filter(|c| c.udid == udid).map(|c| (c.pixels.clone(), c.size()))
    }

    /// Whether the head unit of `udid` is shown.
    pub fn shows(&self, udid: &str) -> bool {
        self.lock().car.as_ref().is_some_and(|c| c.udid == udid)
    }

    /// Whether a start for `udid` is in flight (begun, not yet shown or cleared).
    pub fn starting(&self, udid: &str) -> bool {
        self.lock().wanted.as_deref() == Some(udid)
    }

    /// The device the head unit is shown for.
    pub fn udid(&self) -> Option<String> {
        self.lock().car.as_ref().map(|c| c.udid.clone())
    }

    /// The command a press then release makes, when `phase` completes one.
    pub fn touch(&self, x: f32, y: f32, phase: Phase) -> Option<Command> {
        let inner = self.lock();
        let car = inner.car.as_ref()?;
        let mut down = car.down.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match phase {
            Phase::Down => {
                *down = Some((x, y));
                None
            }
            Phase::Move => None,
            Phase::Up => down.take().map(|from| gesture(from, (x, y), car.size())),
        }
    }

    /// Marks the head unit shown as exited, as its poller does.
    #[cfg(test)]
    pub fn end_for_test(&self) {
        if let Some(c) = self.lock().car.as_ref() {
            c.ended.store(true, Ordering::Relaxed);
        }
    }

    /// Ends the view when the head unit exited; the status line's words, once.
    pub fn take_ended(&self) -> Option<&'static str> {
        let mut inner = self.lock();
        inner.car.as_ref().is_some_and(|c| c.ended.load(Ordering::Relaxed)).then(|| {
            inner.generation += 1;
            inner.car = None;
            "The Android Auto head unit exited"
        })
    }
}

pub struct Car {
    udid: String,
    pixels: Pixels,
    size: Arc<(AtomicU32, AtomicU32)>,
    /// Where the press now held began.
    down: Mutex<Option<(f32, f32)>>,
    /// The poller's: the head unit is gone.
    ended: Arc<AtomicBool>,
    /// Ends the poller.
    stop: Arc<AtomicBool>,
}

impl Car {
    /// A head unit with no poller: a headless scene's synthetic screen of `size`.
    pub fn synthetic(udid: &str, size: (u32, u32), rgba: Vec<u8>) -> Car {
        let pixels = Pixels::new();
        pixels.set(size.0, size.1, rgba);
        Car {
            udid: udid.to_owned(),
            pixels,
            size: Arc::new((AtomicU32::new(size.0), AtomicU32::new(size.1))),
            down: Mutex::new(None),
            ended: Arc::new(AtomicBool::new(false)),
            stop: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Starts reading the head unit of `udid` (looked up through `find` for every read, as the
    /// console worker does).
    pub fn poll(udid: &str, find: Lookup, waker: Option<rune::Waker>) -> Result<Car, String> {
        let car = Car::synthetic(udid, (0, 0), Vec::new());
        let (pixels, ended, stop, shared) = (car.pixels.clone(), car.ended.clone(), car.stop.clone(), car.size.clone());
        std::thread::Builder::new()
            .name("simee-android-car".into())
            .spawn(move || {
                let mut misses = 0;
                while !stop.load(Ordering::Relaxed) {
                    let shot = find().and_then(|d| {
                        d.head_unit()?.ok_or("the head unit is not running")?;
                        d.car_screenshot()
                    });
                    match shot.and_then(|(_, _, png)| sim_core::frame::decode_png(&png)) {
                        Ok(frame) => {
                            misses = 0;
                            shared.0.store(frame.width, Ordering::Relaxed);
                            shared.1.store(frame.height, Ordering::Relaxed);
                            pixels.replace(frame.width, frame.height, frame.rgba);
                            if let Some(w) = &waker {
                                w();
                            }
                        }
                        Err(_) => {
                            misses += 1;
                            if misses >= MISSES {
                                ended.store(true, Ordering::Relaxed);
                                if let Some(w) = &waker {
                                    w();
                                }
                                return;
                            }
                        }
                    }
                    std::thread::sleep(POLL);
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(car)
    }

    fn size(&self) -> (u32, u32) {
        let (w, h) = (self.size.0.load(Ordering::Relaxed), self.size.1.load(Ordering::Relaxed));
        if w > 0 && h > 0 { (w, h) } else { DEFAULT_SIZE }
    }
}

impl Drop for Car {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// A press at `from` released at `to` on a head unit of `size`: a tap, or a swipe when it moved.
/// Both stay on the head unit's screen.
pub fn gesture(from: (f32, f32), to: (f32, f32), size: (u32, u32)) -> Command {
    let at = |(x, y): (f32, f32)| {
        (x.round().clamp(0.0, size.0.saturating_sub(1) as f32) as u32, y.round().clamp(0.0, size.1.saturating_sub(1) as f32) as u32)
    };
    if (to.0 - from.0).hypot(to.1 - from.1) <= TAP_SLOP {
        let (x, y) = at(from);
        Command::Tap { x, y }
    } else {
        Command::Swipe { from: at(from), to: at(to) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_press_that_stays_is_a_tap_and_one_that_moves_is_a_swipe() {
        let size = (1280, 720);
        assert!(matches!(gesture((400.4, 300.0), (404.0, 301.0), size), Command::Tap { x: 400, y: 300 }));
        assert!(matches!(gesture((10.0, 20.0), (700.0, 20.0), size), Command::Swipe { from: (10, 20), to: (700, 20) }));
    }

    #[test]
    fn a_gesture_stays_on_the_screen() {
        assert!(matches!(gesture((-5.0, 9999.0), (-5.0, 9999.0), (800, 480)), Command::Tap { x: 0, y: 479 }));
    }

    #[test]
    fn touches_complete_on_release_and_only_for_the_shown_device() {
        let slot = Slot::default();
        assert!(slot.touch(1.0, 1.0, Phase::Down).is_none(), "nothing shown");
        slot.show(Car::synthetic("pixel_9", (800, 480), vec![0; 800 * 480 * 4]));
        assert!(slot.shows("pixel_9") && !slot.shows("other"));
        assert!(slot.view("other").is_none());
        assert_eq!(slot.view("pixel_9").map(|(_, s)| s), Some((800, 480)));
        assert!(slot.touch(100.0, 100.0, Phase::Down).is_none());
        assert!(slot.touch(300.0, 100.0, Phase::Move).is_none());
        assert!(matches!(slot.touch(300.0, 100.0, Phase::Up), Some(Command::Swipe { .. })));
        assert!(slot.touch(300.0, 100.0, Phase::Up).is_none(), "a release without a press");
        slot.clear();
        assert!(!slot.shows("pixel_9"));
    }

    #[test]
    fn a_failed_start_clears_only_its_own_generation() {
        let slot = Slot::default();
        let old = slot.begin("pixel_9");
        let new = slot.begin("pixel_9");
        slot.start_failed(old);
        assert!(slot.starting("pixel_9"), "a newer press's start stays wanted");
        slot.start_failed(new);
        assert!(!slot.starting("pixel_9"));
    }

    #[test]
    fn an_ended_head_unit_returns_to_the_phone_once() {
        let slot = Slot::default();
        let car = Car::synthetic("pixel_9", (800, 480), vec![0; 800 * 480 * 4]);
        car.ended.store(true, Ordering::Relaxed);
        slot.show(car);
        assert_eq!(slot.take_ended(), Some("The Android Auto head unit exited"));
        assert!(!slot.shows("pixel_9"));
        assert_eq!(slot.take_ended(), None);
    }
}
