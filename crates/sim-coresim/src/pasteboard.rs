//! A device's pasteboard without `simctl` (#2535): CoreSimulator's own `SimPasteboardInterface`,
//! the class `simctl pbcopy` and `pbpaste` use, syncs the device's general pasteboard with a host
//! `NSPasteboard`. Here that is a uniquely named one, so the host's clipboard is never touched.
//!
//! The device's end is a Mach service in its bootstrap namespace. `pull` puts the device's items on
//! the host pasteboard about 2 ms later, which its change count shows (an empty device pasteboard
//! counts too). After `push` the device still fetches the items from the host: a host pasteboard
//! gone too soon, or a pull sent meanwhile, leaves the device's pasteboard service without an answer
//! for seconds. The delegate's `simPasteboardDidBecomeActive:` tells when that is over: it comes once
//! when the connection is up and again when the device has everything (0 of 1,300 writes, up to 2 MB,
//! failed a read right after it on iOS 27.2; without the wait 496 of 500 did).

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send, sel};
use objc2_foundation::NSString;

use crate::error::{Error, Result};
use crate::rt::{self, Library, Obj};
use crate::service::Device;

const FRAMEWORK: &str =
    "/Library/Developer/PrivateFrameworks/CoreSimulator.framework/Versions/A/Frameworks/SimPasteboardPlus.framework/SimPasteboardPlus";
/// What `+[SimPasteboardInterfaceListener machServiceName]` answers.
const SERVICE: &str = "com.apple.CoreSimulator.SimPasteboardInterface";
/// `NSPasteboardTypeString`.
const TEXT: &str = "public.utf8-plain-text";
/// `NSPasteboardTypeURL`: what an app's "Copy link" leaves, often with no text beside it (#5321).
const LINK: &str = "public.url";
/// How long the device has to answer a pull, or to show what was pushed.
const WITHIN: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(1);

/// What the device's pasteboard holds.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Contents {
    /// Its plain text: empty when it holds none, as `simctl pbpaste` prints.
    pub text: String,
    /// Its first link, when it holds one.
    pub url: Option<String>,
    /// Each item's types, in the order the item lists them.
    pub items: Vec<Vec<String>>,
}

/// A booted device's pasteboard ([`Device::pasteboard`]).
pub struct Pasteboard<'a>(&'a Device);

/// What a [`Watcher`] counts: `simPasteboardDidBecomeActive:` calls.
type Actives = Arc<AtomicU32>;

/// The calls that say a push is done: the connection's own, then the push's.
const PUSHED: u32 = 2;

define_class!(
    /// The interface's delegate during a push. Every delegate method is optional.
    // SAFETY: NSObject has no subclassing requirements, and the class has no `Drop`.
    #[unsafe(super(NSObject))]
    #[ivars = Actives]
    struct Watcher;

    impl Watcher {
        #[unsafe(method(simPasteboardDidBecomeActive:))]
        fn did_become_active(&self, _interface: &AnyObject) {
            self.ivars().fetch_add(1, Ordering::Release);
        }
    }
);

impl Watcher {
    fn new(actives: Actives) -> Retained<Watcher> {
        let this = Watcher::alloc().set_ivars(actives);
        // SAFETY: NSObject's `init` takes nothing and returns the object.
        unsafe { msg_send![super(this), init] }
    }
}

/// A host pasteboard of our own, removed from the pasteboard server when dropped.
struct Board(Obj);

impl Board {
    fn new() -> Result<Board> {
        let class = rt::class(c"NSPasteboard")?;
        rt::require_class_method(class, sel!(pasteboardWithUniqueName))?;
        // SAFETY: a class method (checked) with no arguments, returning an autoreleased NSPasteboard.
        let board: Obj = unsafe { msg_send![class, pasteboardWithUniqueName] };
        Ok(Board(board))
    }

    fn changes(&self) -> isize {
        // SAFETY: NSPasteboard's `changeCount` takes nothing and returns an NSInteger.
        unsafe { msg_send![&*self.0, changeCount] }
    }

    fn set_text(&self, text: &str) -> Result<()> {
        // SAFETY: NSPasteboard's `clearContents` takes nothing and returns an NSInteger.
        let _: isize = unsafe { msg_send![&*self.0, clearContents] };
        // SAFETY: `setString:forType:` takes two NSStrings and returns BOOL.
        let set: bool = unsafe { msg_send![&*self.0, setString: &*rt::nsstring(text), forType: &*rt::nsstring(TEXT)] };
        if set { Ok(()) } else { Err(Error::Invalid("the host pasteboard refused the text".into())) }
    }

    fn contents(&self) -> Contents {
        // SAFETY: `stringForType:` takes an NSString and returns an NSString or nil.
        let text: Option<Retained<NSString>> = unsafe { msg_send![&*self.0, stringForType: &*rt::nsstring(TEXT)] };
        // Not `stringForType:`: a device's link is a property list (`sim_core::pasteboard::link`).
        // SAFETY: `dataForType:` takes an NSString and returns an NSData or nil.
        let link: Option<Obj> = unsafe { msg_send![&*self.0, dataForType: &*rt::nsstring(LINK)] };
        // SAFETY: `pasteboardItems` takes nothing and returns an NSArray of NSPasteboardItem or nil.
        let items: Option<Obj> = unsafe { msg_send![&*self.0, pasteboardItems] };
        let types = |item: &Obj| -> Vec<String> {
            // SAFETY: NSPasteboardItem's `types` takes nothing and returns an NSArray of NSString.
            let types: Obj = unsafe { msg_send![&**item, types] };
            rt::array_items(&types).iter().map(|t| rt::string_prop(t, sel!(description))).collect()
        };
        Contents {
            text: text.map(|t| t.to_string()).unwrap_or_default(),
            url: link.and_then(|data| sim_core::pasteboard::link(&bytes_of(&data))),
            items: items.map(|items| rt::array_items(&items).iter().map(types).collect()).unwrap_or_default(),
        }
    }
}

/// A copy of an NSData's bytes.
fn bytes_of(data: &Obj) -> Vec<u8> {
    // SAFETY: `length` returns NSUInteger and `bytes` a pointer to that many bytes, alive while
    // `data` is (null only for none).
    unsafe {
        let len: usize = msg_send![&**data, length];
        let ptr: *const std::ffi::c_void = msg_send![&**data, bytes];
        if ptr.is_null() { Vec::new() } else { std::slice::from_raw_parts(ptr.cast::<u8>(), len).to_vec() }
    }
}

impl Drop for Board {
    fn drop(&mut self) {
        // SAFETY: NSPasteboard's `releaseGlobally` takes and returns nothing; this board's name is ours alone.
        let _: () = unsafe { msg_send![&*self.0, releaseGlobally] };
    }
}

impl Device {
    /// The device's pasteboard, once CoreSimulator is found to have the class and the device the
    /// service. Reads nothing from it yet.
    pub fn pasteboard(&self) -> Result<Pasteboard<'_>> {
        Library::open(FRAMEWORK)?;
        let class = rt::class(c"SimPasteboardPlus.SimPasteboardInterface")?;
        for sel in [sel!(initWithConnectingToPort:managingPasteboard:delegate:delegateQueue:), sel!(pull), sel!(push)] {
            if !class.responds_to(sel) {
                return Err(Error::Unavailable(format!("SimPasteboardInterface's {}", sel.name().to_string_lossy())));
            }
        }
        self.look_up_port(SERVICE)?;
        Ok(Pasteboard(self))
    }
}

impl Pasteboard<'_> {
    /// Starts a pull into `board`, or with `watcher` a push of it. The interface is returned: the
    /// sync goes on only while it lives.
    fn sync(&self, board: &Board, watcher: Option<&Watcher>) -> Result<Obj> {
        // Its send right goes to the interface, which releases it.
        let port = self.0.look_up_port(SERVICE)?;
        let class = rt::class(c"SimPasteboardPlus.SimPasteboardInterface")?;
        // SAFETY: `alloc` on the class, handed at once to its initializer below.
        let alloc: objc2::rc::Allocated<AnyObject> = unsafe { msg_send![class, alloc] };
        // SAFETY: the initializer exists (checked in `pasteboard`) and takes a mach_port_t, an
        // NSPasteboard, and an optional delegate and the queue it is called on (a dispatch queue is
        // an object; the global one is never freed).
        let interface: Option<Obj> = unsafe {
            msg_send![alloc, initWithConnectingToPort: port, managingPasteboard: &*board.0, delegate: watcher, delegateQueue: rt::global_queue()]
        };
        let interface = interface.ok_or_else(|| Error::Unavailable("a connection to the device's pasteboard".into()))?;
        if watcher.is_some() {
            // SAFETY: `push` takes and returns nothing (checked in `pasteboard`).
            let _: () = unsafe { msg_send![&*interface, push] };
        } else {
            // SAFETY: `pull` takes and returns nothing (checked in `pasteboard`).
            let _: () = unsafe { msg_send![&*interface, pull] };
        }
        Ok(interface)
    }

    /// What the device's pasteboard holds now.
    pub fn read(&self) -> Result<Contents> {
        objc2::rc::autoreleasepool(|_| {
            let board = Board::new()?;
            let before = board.changes();
            let _live = self.sync(&board, None)?;
            let deadline = Instant::now() + WITHIN;
            while board.changes() == before {
                if Instant::now() >= deadline {
                    return Err(Error::Invalid(format!("the device's pasteboard didn't answer within {} s", WITHIN.as_secs())));
                }
                std::thread::sleep(POLL);
            }
            Ok(board.contents())
        })
    }

    /// Replaces what the device's pasteboard holds with `text`, returning once the device has all of
    /// it. Whether it kept it is for a read to say.
    pub fn write_text(&self, text: &str) -> Result<()> {
        objc2::rc::autoreleasepool(|_| {
            let board = Board::new()?;
            board.set_text(text)?;
            let actives = Actives::default();
            let watcher = Watcher::new(actives.clone());
            let _live = self.sync(&board, Some(&watcher))?;
            let deadline = Instant::now() + WITHIN;
            while actives.load(Ordering::Acquire) < PUSHED {
                if Instant::now() >= deadline {
                    // Not the text: a password would otherwise reach a log.
                    return Err(Error::Invalid(format!("the device's pasteboard didn't take the text within {} s", WITHIN.as_secs())));
                }
                std::thread::sleep(POLL);
            }
            Ok(())
        })
    }
}
