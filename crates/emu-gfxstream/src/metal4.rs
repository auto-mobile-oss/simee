//! Keeps the Vulkan driver away from shared events a Metal 4 queue can't signal (#5215,
//! docs/research/metal4-events.md).
//!
//! macOS keeps the values of every process's `MTLSharedEvent`s in shared 16 KB pages, 2,048 to a page, and
//! gives out the lowest free slot. A Metal 4 queue's signal never arrives for the events of one of those
//! pages (the second, on the Mac this was found on). Everything else about them works, and Metal 3's
//! signals do arrive. KosmicKrisp makes a shared event for each fence and semaphore and signals it from a
//! Metal 4 queue, so once 2,048 events were alive on the Mac its next fence never signaled and the
//! device's screen froze.
//!
//! `install` (macOS) replaces the device's `newSharedEvent` in this process. The first event of each page is tried
//! on a Metal 4 queue; the events of a page that failed are kept, unused, so the next one comes from
//! elsewhere. [`Pages`] has that logic over a [`Source`], tested with a fake; `imp` is Metal's.

/// Where events come from.
pub trait Source {
    type Event;
    /// A new event; `None` when the device makes no more.
    fn make(&mut self) -> Option<Self::Event>;
    /// The page the event's value is in, by its address in this process.
    fn page(&self, event: &Self::Event) -> usize;
    /// Whether a Metal 4 queue's signal of `event` arrives. The event can't be handed out afterwards: its
    /// value has moved.
    fn signals(&mut self, event: &Self::Event) -> bool;
}

/// Events to a page.
pub const PER_PAGE: usize = 2048;
/// Events made for one that works: past this the Mac is in a state this can't help with, and the driver
/// gets the event it would have had.
const TRIES: usize = 3 * PER_PAGE;

/// What is known of each page.
pub struct Pages<E> {
    /// A page, whether it works, and the event it was tried with. That event stays: it keeps the page mapped,
    /// so its address goes on naming it.
    tried: Vec<(usize, bool, E)>,
    /// Events of the pages that don't work, kept so that nothing here is given their slots again.
    parked: Vec<E>,
}

impl<E> Pages<E> {
    pub const fn new() -> Self {
        Pages { tried: Vec::new(), parked: Vec::new() }
    }

    /// A new event a Metal 4 queue can signal.
    pub fn event(&mut self, from: &mut impl Source<Event = E>) -> Option<E> {
        for _ in 0..TRIES {
            let event = from.make()?;
            let page = from.page(&event);
            match self.tried.iter().find(|(p, ..)| *p == page) {
                Some((_, true, _)) => return Some(event),
                Some((_, false, _)) => self.parked.push(event),
                None => {
                    let works = from.signals(&event);
                    self.tried.push((page, works, event));
                }
            }
        }
        from.make()
    }

    /// Events kept from use.
    pub fn parked(&self) -> usize {
        self.parked.len()
    }
}

impl<E> Default for Pages<E> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_os = "macos")]
pub use imp::install;

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::Cell;
    use std::ffi::{c_char, c_void};
    use std::sync::{Mutex, OnceLock, PoisonError};

    use super::{Pages, Source};
    use crate::metal::imp::{Id, Sel, default_device, release, responds, sel, send};

    type Make = unsafe extern "C" fn(Id, Sel) -> Id;

    #[link(name = "objc")]
    unsafe extern "C" {
        fn object_getClass(obj: Id) -> Id;
        fn object_getInstanceVariable(obj: Id, name: *const c_char, value: *mut *mut c_void) -> *const c_void;
        fn class_getInstanceMethod(class: Id, name: Sel) -> *mut c_void;
        fn method_getImplementation(method: *mut c_void) -> Option<Make>;
        fn method_setImplementation(method: *mut c_void, imp: Make) -> Option<Make>;
    }

    /// The pages are the size of the Mac's own.
    const PAGE: usize = 16 * 1024;
    /// How long a page's signal may take. One takes well under a millisecond, and 150 ms on a very busy Mac.
    const PATIENCE_MS: u64 = 1_000;

    /// A +1 `MTLSharedEvent`, given up only by being handed out.
    struct Shared(Id);

    // SAFETY: a shared event may be used from any thread; Metal documents it for sharing across threads and
    // processes. These are only kept.
    unsafe impl Send for Shared {}

    /// The address of the event's value; `None` where macOS keeps it another way.
    fn value_address(event: Id) -> Option<usize> {
        let mut at: *mut c_void = std::ptr::null_mut();
        // SAFETY: a live object, a NUL-terminated name, and room for the pointer the variable holds; null is
        // returned, with nothing written, when the class has no such variable.
        let found = unsafe { object_getInstanceVariable(event, c"_signaledValue".as_ptr(), &mut at) };
        (!found.is_null() && !at.is_null()).then_some(at as usize)
    }

    struct Device {
        device: Id,
        cmd: Sel,
        real: Make,
    }

    impl Source for Device {
        type Event = Shared;

        fn make(&mut self) -> Option<Shared> {
            // SAFETY: the implementation the replacement stands in for, with the arguments it was called with.
            let event = unsafe { (self.real)(self.device, self.cmd) };
            (!event.is_null()).then_some(Shared(event))
        }

        fn page(&self, event: &Shared) -> usize {
            value_address(event.0).unwrap_or(0) / PAGE
        }

        fn signals(&mut self, event: &Shared) -> bool {
            // A queue of its own: the driver's may be waiting for something. Making it can make an event.
            let queue = send!(self.device, "newMTL4CommandQueue"; Id).unwrap_or(std::ptr::null_mut());
            let told = send!(queue, "signalEvent:value:", event.0 => Id, 1 => u64; ()).is_some();
            let arrived = send!(event.0, "waitUntilSignaledValue:timeoutMS:", 1 => u64, PATIENCE_MS => u64; bool);
            release(queue);
            !told || arrived.unwrap_or(true)
        }
    }

    static PAGES: Mutex<Pages<Shared>> = Mutex::new(Pages::new());
    static REAL: OnceLock<Make> = OnceLock::new();

    thread_local! {
        /// Whether this thread is in [`new_shared_event`], which Metal can call from inside itself.
        static INSIDE: Cell<bool> = const { Cell::new(false) };
    }

    unsafe extern "C" fn new_shared_event(device: Id, cmd: Sel) -> Id {
        let Some(&real) = REAL.get() else { return std::ptr::null_mut() };
        if INSIDE.replace(true) {
            // SAFETY: the implementation this one replaced, with the arguments it was called with.
            return unsafe { real(device, cmd) };
        }
        let mut pages = PAGES.lock().unwrap_or_else(PoisonError::into_inner);
        let before = pages.parked();
        let event = pages.event(&mut Device { device, cmd, real });
        INSIDE.set(false);
        if before == 0 && pages.parked() > 0 {
            eprintln!("emu: this Mac is out of the events Metal 4 can signal; skipped {} it can't (#5215)", pages.parked());
        }
        event.map_or(std::ptr::null_mut(), |e| e.0)
    }

    /// Replaces `newSharedEvent` for this process, once. False, with nothing changed, where the Mac has no
    /// Metal 4 (before macOS 26) or keeps its events another way.
    pub fn install() -> bool {
        static DONE: OnceLock<bool> = OnceLock::new();
        *DONE.get_or_init(|| {
            let device = default_device();
            let done = responds(device, sel("newMTL4CommandQueue")) && replace(device);
            release(device);
            done
        })
    }

    fn replace(device: Id) -> bool {
        let event = send!(device, "newSharedEvent"; Id).unwrap_or(std::ptr::null_mut());
        let known = !event.is_null() && value_address(event).is_some();
        release(event);
        if !known {
            return false;
        }
        // SAFETY: a live object; its class outlives the process's use of it.
        let class = unsafe { object_getClass(device) };
        // SAFETY: a class and an interned selector; null when no class up the chain has the method.
        let method = unsafe { class_getInstanceMethod(class, sel("newSharedEvent")) };
        if method.is_null() {
            return false;
        }
        // SAFETY: a live method, `() -> id<MTLSharedEvent>` (+1) in MTLDevice.h.
        let Some(real) = (unsafe { method_getImplementation(method) }) else { return false };
        // Set before the replacement can run.
        if REAL.set(real).is_err() {
            return false;
        }
        // SAFETY: a replacement with the method's own signature that calls the original.
        unsafe { method_setImplementation(method, new_shared_event) };
        true
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Whatever the Mac's other processes hold, an event made here can be signaled by a Metal 4 queue.
        #[test]
        fn events_made_after_the_install_can_be_signaled() {
            // On GitHub's virtual Macs (`macos-26-arm64`) a Metal 4 queue's signal didn't arrive in 10 s.
            if crate::metal::imp::hypervisor_present() || !install() {
                return; // no Metal 4 that works here
            }
            assert!(install(), "a second install changes nothing");
            let device = default_device();
            let queue = send!(device, "newMTL4CommandQueue"; Id).expect("a Metal 4 device makes it");
            let event = send!(device, "newSharedEvent"; Id).expect("a device makes it");
            assert_eq!(send!(event, "signaledValue"; u64), Some(0), "one handed out hasn't been tried");
            send!(queue, "signalEvent:value:", event => Id, 7 => u64; ());
            assert_eq!(send!(event, "waitUntilSignaledValue:timeoutMS:", 7 => u64, 10_000 => u64; bool), Some(true));
            for obj in [event, queue, device] {
                release(obj);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Slots given out in order from `next`, in pages of which `bad` lose signals.
    struct Fake {
        next: usize,
        left: usize,
        bad: Vec<usize>,
        tried: Vec<usize>,
    }

    impl Fake {
        fn new(next: usize, bad: &[usize]) -> Fake {
            Fake { next, left: usize::MAX, bad: bad.to_vec(), tried: Vec::new() }
        }
    }

    impl Source for Fake {
        type Event = usize;
        fn make(&mut self) -> Option<usize> {
            self.left = self.left.checked_sub(1)?;
            self.next += 1;
            Some(self.next - 1)
        }
        fn page(&self, event: &usize) -> usize {
            event / PER_PAGE
        }
        fn signals(&mut self, event: &usize) -> bool {
            self.tried.push(*event);
            !self.bad.contains(&self.page(event))
        }
    }

    #[test]
    fn a_page_is_tried_once() {
        let (mut pages, mut from) = (Pages::new(), Fake::new(100, &[1]));
        assert_eq!(pages.event(&mut from), Some(101), "the event it was tried with isn't handed out");
        assert_eq!(pages.event(&mut from), Some(102));
        assert_eq!((from.tried, pages.parked()), (vec![100], 0));
    }

    #[test]
    fn a_page_that_loses_signals_is_passed_over() {
        let (mut pages, mut from) = (Pages::new(), Fake::new(PER_PAGE - 1, &[1]));
        // 2047 tries page 0, 2048 page 1, whose other events are kept, and 4096 tries page 2.
        assert_eq!(pages.event(&mut from), Some(2 * PER_PAGE + 1));
        assert_eq!((from.tried.clone(), pages.parked()), (vec![PER_PAGE - 1, PER_PAGE, 2 * PER_PAGE], PER_PAGE - 1));
        // A slot of the bad page that another process freed.
        from.next = PER_PAGE + 5;
        from.left = 1;
        assert_eq!(pages.event(&mut from), None, "kept too, and the device has no more");
        assert_eq!(pages.parked(), PER_PAGE);
    }

    /// Metal 4 not working at all isn't a reason to go on for ever.
    #[test]
    fn with_no_page_that_works_the_driver_gets_an_event_anyway() {
        let (mut pages, mut from) = (Pages::new(), Fake::new(0, &[0, 1, 2, 3, 4]));
        assert_eq!(pages.event(&mut from), Some(TRIES));
        assert_eq!(from.tried.len(), 3);
    }
}
