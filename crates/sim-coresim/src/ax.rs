//! A device's accessibility tree, read the way idb's `ui describe-all` does (#671): no agent in the
//! device or the app.
//!
//! `AXPTranslator` (AccessibilityPlatformTranslation, a framework of the host) turns the
//! accessibility answers of a simulated device into `AXPMacPlatformElement`s. Its requests go out
//! through a bridge-token delegate: the translator asks the delegate for a callback block per
//! token, and the block forwards each `AXPTranslatorRequest` to
//! `-[SimDevice sendAccessibilityRequestAsync:completionQueue:completionHandler:]` and waits for
//! the response. The delegate is a class built at runtime (the framework's protocol has no
//! header here), once per process; each read registers its device under a token.
//!
//! Everything is looked up by name and checked with `respondsToSelector:` first, so a host
//! without the framework or a selector answers [`Error::Unavailable`]. The first call in a process
//! loads the framework and the accessibility service (about 3 s); later ones answer in about 10 ms.
//!
//! The element tree is read into [`AxElement`] (points, the device's own order) and converted by
//! `sim_core::a11y::ax`.

use std::collections::HashMap;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, AnyProtocol, Bool, ClassBuilder, Sel};
use objc2::{class, msg_send, sel};
use sim_core::a11y::ax::{AxElement, AxFrame, mark_hidden};

use crate::error::{Error, Result};
use crate::rt::{self, CGPoint, CGRect, Obj, SendObj};

const FRAMEWORK: &str = "/System/Library/PrivateFrameworks/AccessibilityPlatformTranslation.framework/AccessibilityPlatformTranslation";
/// How long the device gets to answer one accessibility request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// The most elements one read walks, and the deepest nesting; past either the walk stops (a screen
/// with more is a web view or a very long list; the API trims what it returns anyway).
const MAX_ELEMENTS: usize = 20_000;
const MAX_DEPTH: usize = 80;

/// Devices with a read in flight, by bridge token. The translator names the token on every
/// callback, and one process-wide delegate serves them all.
fn registry() -> &'static Mutex<HashMap<String, Arc<SendObj>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<String, Arc<SendObj>>>> = OnceLock::new();
    REGISTRY.get_or_init(Mutex::default)
}

/// Removes a token from the registry when the read ends.
struct Registered(String);

impl Drop for Registered {
    fn drop(&mut self) {
        registry().lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&self.0);
    }
}

/// `AXPTranslatorResponse *(^)(AXPTranslatorRequest *)`, the block the translator calls per request.
struct RequestBlock;

// SAFETY: a block returning an object and taking one: `@`, a 16-byte frame, the block at 0 and the
// request at 8 (what clang emits for `^id(id request) {}`).
unsafe impl block2::ManualBlockEncoding for RequestBlock {
    type Arguments = (*mut AnyObject,);
    type Return = *mut AnyObject;
    const ENCODING_CSTR: &'static std::ffi::CStr = c"@16@?0@8";
}

/// Sends the request to the device and waits for its response; nil when it doesn't answer in time.
fn forward(device: &AnyObject, request: *mut AnyObject) -> *mut AnyObject {
    let sel = sel!(sendAccessibilityRequestAsync:completionQueue:completionHandler:);
    if request.is_null() || !rt::responds(device, sel) {
        return std::ptr::null_mut();
    }
    let (tx, rx) = mpsc::channel::<SendObj>();
    let done = RcBlock::with_encoding::<_, _, _, rt::ObjBlock>(move |response: *mut AnyObject| {
        // SAFETY: the service passes nil or a live response for the duration of the call.
        if let Some(response) = unsafe { Retained::retain(response) } {
            let _ = tx.send(SendObj(response));
        }
    });
    type SendFn =
        unsafe extern "C" fn(*const AnyObject, Sel, *const AnyObject, *const AnyObject, *const block2::Block<dyn Fn(*mut AnyObject)>);
    // SAFETY: the method's signature is (AXPTranslatorRequest, dispatch_queue_t, void (^)(id)).
    let send: SendFn = unsafe { std::mem::transmute(objc2::ffi::objc_msgSend as unsafe extern "C-unwind" fn()) };
    // SAFETY: `device` responds (checked); the request is live for the call and the block is
    // copied by the service.
    unsafe { send(device, sel, request, rt::global_queue(), &*done) };
    match rx.recv_timeout(REQUEST_TIMEOUT) {
        Ok(response) => Retained::autorelease_ptr(response.0),
        Err(_) => std::ptr::null_mut(),
    }
}

/// `accessibilityTranslationDelegateBridgeCallbackWithToken:`: the block that carries this token's requests.
unsafe extern "C-unwind" fn bridge_callback(_this: *mut AnyObject, _cmd: Sel, token: *const AnyObject) -> *mut AnyObject {
    // SAFETY: the translator passes its token string (or nil) for the duration of the call.
    let token =
        unsafe { token.as_ref() }.and_then(|t| t.downcast_ref::<objc2_foundation::NSString>()).map(ToString::to_string).unwrap_or_default();
    let device = registry().lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&token).cloned();
    let Some(device) = device else { return std::ptr::null_mut() };
    let block = RcBlock::with_encoding::<_, _, _, RequestBlock>(move |request: *mut AnyObject| forward(&device.0, request));
    // A +0 result: the translator copies the block if it keeps it.
    let raw = RcBlock::into_raw(block);
    // SAFETY: `raw` is a retained heap block; autoreleasing balances that retain.
    unsafe { objc2::ffi::objc_autorelease(raw.cast::<AnyObject>()) }.cast()
}

/// `accessibilityTranslationConvertPlatformFrameToSystem:withToken:`: the device reports frames in
/// its own points already, so they pass through.
unsafe extern "C-unwind" fn convert_frame(_this: *mut AnyObject, _cmd: Sel, frame: CGRect, _token: *const AnyObject) -> CGRect {
    frame
}

/// `accessibilityTranslationRootParentWithToken:`: there is no host element above the device's.
unsafe extern "C-unwind" fn root_parent(_this: *mut AnyObject, _cmd: Sel, _token: *const AnyObject) -> *mut AnyObject {
    std::ptr::null_mut()
}

/// The process-wide delegate instance.
fn delegate() -> Result<&'static AnyObject> {
    struct Shared(Obj);
    // SAFETY: the delegate holds no state and is only messaged.
    unsafe impl Send for Shared {}
    // SAFETY: as above; shared references only message it.
    unsafe impl Sync for Shared {}
    static DELEGATE: OnceLock<std::result::Result<Shared, String>> = OnceLock::new();
    let made = DELEGATE.get_or_init(|| {
        let mut builder =
            ClassBuilder::new(c"SimeeAccessibilityTokenDelegate", class!(NSObject)).ok_or("the delegate class is already registered")?;
        if let Some(protocol) = AnyProtocol::get(c"AXPTranslationTokenDelegateHelper") {
            builder.add_protocol(protocol);
        }
        // SAFETY: each function's signature is the protocol method's: (self, _cmd, args...) with
        // the object, CGRect and object return types its selector names.
        unsafe {
            builder.add_method(
                sel!(accessibilityTranslationDelegateBridgeCallbackWithToken:),
                bridge_callback as unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *const AnyObject) -> *mut AnyObject,
            );
            builder.add_method(
                sel!(accessibilityTranslationConvertPlatformFrameToSystem:withToken:),
                convert_frame as unsafe extern "C-unwind" fn(*mut AnyObject, Sel, CGRect, *const AnyObject) -> CGRect,
            );
            builder.add_method(
                sel!(accessibilityTranslationRootParentWithToken:),
                root_parent as unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *const AnyObject) -> *mut AnyObject,
            );
        }
        let class: &AnyClass = builder.register();
        // SAFETY: `+new` on a registered NSObject subclass returns a new instance.
        let object: Obj = unsafe { msg_send![class, new] };
        Ok(Shared(object))
    });
    match made {
        Ok(shared) => Ok(&shared.0),
        Err(why) => Err(Error::Unavailable(why.clone())),
    }
}

/// Sends a message taking `(unsigned int, NSString *)` and returning an object, through
/// `objc_msgSend` with that signature (the translator's selectors aren't ours to declare to
/// `msg_send!`'s encoding check).
fn send_display_token(obj: &AnyObject, sel: Sel, display: u32, token: &AnyObject) -> Result<Option<Obj>> {
    rt::require(obj, sel)?;
    type F = unsafe extern "C" fn(*const AnyObject, Sel, u32, *const AnyObject) -> *mut AnyObject;
    // SAFETY: the signature is (unsigned int displayId, id bridgeDelegateToken) -> id.
    let send: F = unsafe { std::mem::transmute(objc2::ffi::objc_msgSend as unsafe extern "C-unwind" fn()) };
    // SAFETY: `obj` responds (checked) and both arguments are live for the call.
    let raw = unsafe { send(obj, sel, display, token) };
    // SAFETY: the result is nil or an object the translator returned.
    Ok(unsafe { Retained::retain(raw) })
}

/// Sets `obj.bridgeDelegateToken` where the object has that setter.
fn set_token(obj: &AnyObject, token: &AnyObject) {
    let sel = sel!(setBridgeDelegateToken:);
    if rt::responds(obj, sel) {
        // SAFETY: `setBridgeDelegateToken:` takes one object.
        let _: () = unsafe { msg_send![obj, setBridgeDelegateToken: token] };
    }
}

/// `value` as text: a string as is, a number or anything else as its description.
fn text_of(value: Obj) -> Option<String> {
    let value = match value.downcast::<objc2_foundation::NSString>() {
        Ok(s) => return Some(s.to_string()),
        Err(other) => other,
    };
    let text = rt::string_prop(&value, sel!(description));
    (!text.is_empty()).then_some(text)
}

fn bool_prop(obj: &AnyObject, sel: Sel) -> Option<bool> {
    // SAFETY: the getters this is called for take no arguments and return BOOL.
    unsafe { rt::send_scalar::<Bool>(obj, sel) }.map(Bool::as_bool)
}

fn frame_of(obj: &AnyObject) -> Option<AxFrame> {
    let sel = sel!(accessibilityFrame);
    if !rt::responds(obj, sel) {
        return None;
    }
    // SAFETY: `accessibilityFrame` returns a CGRect.
    let rect: CGRect = unsafe { msg_send![obj, accessibilityFrame] };
    Some(AxFrame { x: rect.origin.x, y: rect.origin.y, width: rect.size.width, height: rect.size.height })
}

fn optional_text(obj: &AnyObject, sel: Sel) -> Option<String> {
    rt::optional_prop(obj, sel).and_then(text_of).filter(|s| !s.is_empty())
}

/// The translator's number for an element (`translation.objectID`); `None` where it has none.
fn object_id(element: &AnyObject) -> Option<u64> {
    let translation = rt::optional_prop(element, sel!(translation))?;
    // SAFETY: `objectID` takes no arguments and returns NSUInteger (`send_scalar` checks it exists).
    unsafe { rt::send_scalar::<usize>(&translation, sel!(objectID)) }.map(|id| id as u64)
}

/// The number of the element drawn at a point (`-objectAtPoint:displayId:bridgeDelegateToken:`),
/// in the portrait screen's points; `None` where there is none, or no such method.
fn object_at(translator: &AnyObject, x: f64, y: f64, display: u32, token: &AnyObject) -> Option<u64> {
    let sel = sel!(objectAtPoint:displayId:bridgeDelegateToken:);
    if !rt::responds(translator, sel) {
        return None;
    }
    type F = unsafe extern "C" fn(*const AnyObject, Sel, CGPoint, u32, *const AnyObject) -> *mut AnyObject;
    // SAFETY: the signature is (CGPoint, unsigned int displayId, id bridgeDelegateToken) -> id.
    let send: F = unsafe { std::mem::transmute(objc2::ffi::objc_msgSend as unsafe extern "C-unwind" fn()) };
    // SAFETY: the translator responds (checked) and the arguments are live for the call.
    let raw = unsafe { send(translator, sel, CGPoint { x, y }, display, token) };
    // SAFETY: the result is nil or an `AXPTranslationObject`.
    let translation: Obj = unsafe { Retained::retain(raw) }?;
    // SAFETY: as in `object_id`.
    unsafe { rt::send_scalar::<usize>(&translation, sel!(objectID)) }.map(|id| id as u64)
}

/// Reads `element` and what is under it.
fn read_element(element: &AnyObject, token: &AnyObject, depth: usize, budget: &mut usize) -> AxElement {
    *budget = budget.saturating_sub(1);
    if let Some(translation) = rt::optional_prop(element, sel!(translation)) {
        set_token(&translation, token);
    }
    let actions = rt::optional_prop(element, sel!(accessibilityActionNames))
        .map(|names| rt::array_items(&names).into_iter().filter_map(text_of).collect())
        .unwrap_or_default();
    let mut out = AxElement {
        role: rt::string_prop(element, sel!(accessibilityRole)),
        subrole: optional_text(element, sel!(accessibilitySubrole)),
        label: optional_text(element, sel!(accessibilityLabel)),
        value: optional_text(element, sel!(accessibilityValue)),
        help: optional_text(element, sel!(accessibilityHelp)),
        identifier: optional_text(element, sel!(accessibilityIdentifier)),
        frame: frame_of(element),
        enabled: bool_prop(element, sel!(isAccessibilityEnabled)),
        focused: bool_prop(element, sel!(isAccessibilityFocused)),
        selected: bool_prop(element, sel!(isAccessibilitySelected)),
        actions,
        object: object_id(element),
        hidden: false,
        children: Vec::new(),
    };
    let children = if depth < MAX_DEPTH { rt::optional_prop(element, sel!(accessibilityChildren)) } else { None };
    for child in children.iter().flat_map(|c| rt::array_items(c)) {
        if *budget == 0 {
            break;
        }
        out.children.push(read_element(&child, token, depth + 1, budget));
    }
    out
}

/// The frontmost application's accessibility tree on `device` (a `SimDevice`), `udid` naming it to
/// the translator, with what isn't drawn marked `hidden` ([`mark_hidden`]).
pub(crate) fn read_tree(device: &Obj, udid: &str, display: u32) -> Result<AxElement> {
    rt::Library::open(FRAMEWORK)?;
    let translator_class = rt::class(c"AXPTranslator")?;
    rt::require_class_method(translator_class, sel!(sharedInstance))?;
    // SAFETY: `+sharedInstance` takes no arguments and returns the singleton.
    let translator: Obj = unsafe { msg_send![translator_class, sharedInstance] };
    for (sel, name) in [
        (sel!(setBridgeTokenDelegate:), "setBridgeTokenDelegate:"),
        (sel!(frontmostApplicationWithDisplayId:bridgeDelegateToken:), "frontmostApplicationWithDisplayId:bridgeDelegateToken:"),
        (sel!(macPlatformElementFromTranslation:), "macPlatformElementFromTranslation:"),
    ] {
        if !rt::responds(&translator, sel) {
            return Err(Error::Unavailable(format!("method {name}")));
        }
    }
    let delegate = delegate()?;
    let token = rt::nsstring(udid);
    registry().lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(token.to_string(), Arc::new(SendObj(device.clone())));
    let _registered = Registered(token.to_string());
    // SAFETY: both setters take one object (or BOOL), and the delegate outlives the process' use.
    unsafe {
        let _: () = msg_send![&*translator, setBridgeTokenDelegate: delegate];
        if rt::responds(&translator, sel!(setSupportsDelegateTokens:)) {
            let _: () = msg_send![&*translator, setSupportsDelegateTokens: Bool::YES];
        }
        if rt::responds(&translator, sel!(setAccessibilityEnabled:)) {
            let _: () = msg_send![&*translator, setAccessibilityEnabled: Bool::YES];
        }
    }
    let translation = send_display_token(&translator, sel!(frontmostApplicationWithDisplayId:bridgeDelegateToken:), display, &token)?
        .ok_or_else(|| Error::Service {
            op: "read the accessibility tree",
            message: "the device answered no frontmost application (is it booted, and not still starting?)".into(),
        })?;
    set_token(&translation, &token);
    // SAFETY: `-macPlatformElementFromTranslation:` takes the translation and returns an element or nil.
    let element: Option<Obj> = unsafe { msg_send![&*translator, macPlatformElementFromTranslation: &*translation] };
    let element = element.ok_or_else(|| Error::Service {
        op: "read the accessibility tree",
        message: "the translator built no element from the device's answer".into(),
    })?;
    let mut budget = MAX_ELEMENTS;
    let mut tree = read_element(&element, &token, 0, &mut budget);
    mark_hidden(&mut tree, &mut |x, y| object_at(&translator, x, y, display, &token));
    Ok(tree)
}
