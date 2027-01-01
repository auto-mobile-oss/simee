//! The WebGPU device scenes draw on, and why there is none.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use js_sys::{Function, Reflect};
use simee_scene::wgpu;
use wasm_bindgen::prelude::*;

/// Why a recording is shown flat: `FlatReason` in JavaScript.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    NoWebGpu,
    DeviceLost,
    NoBody,
    GpuError,
}

impl Reason {
    fn as_str(self) -> &'static str {
        match self {
            Reason::NoWebGpu => "no-webgpu",
            Reason::DeviceLost => "device-lost",
            Reason::NoBody => "no-body",
            Reason::GpuError => "gpu-error",
        }
    }

    /// A `SceneError` for JavaScript.
    pub fn error(self, message: &str) -> JsValue {
        let e = js_sys::Error::new(message);
        e.set_name("SceneError");
        // Setting a property of a new object can't fail.
        let _ = Reflect::set(&e, &"reason".into(), &self.as_str().into());
        e.into()
    }
}

/// An `Error` with no reason: a call that was wrong, which the scene survives.
pub fn wrong(message: &str) -> JsValue {
    js_sys::Error::new(message).into()
}

thread_local! {
    /// The open devices by number: an uncaptured error's handler must be `Send`, so it holds a number.
    static OPEN: RefCell<(u32, BTreeMap<u32, Weak<Shared>>)> = const { RefCell::new((0, BTreeMap::new())) };
}

/// One device and who hears that it failed.
pub struct Shared {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    number: u32,
    failed: RefCell<Option<(Reason, String)>>,
    listeners: RefCell<Vec<(u32, Function)>>,
    /// The browser refused to copy a video frame to this device by itself: a canvas goes between from then on.
    pub by_canvas: Cell<bool>,
    /// It draws without a graphics card.
    pub software: bool,
}

impl Shared {
    async fn open() -> Result<Rc<Shared>, JsValue> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                force_fallback_adapter: false,
                compatible_surface: None,
                apply_limit_buckets: false,
            })
            .await
            .map_err(|e| Reason::NoWebGpu.error(&format!("This browser gives no WebGPU adapter: {e}")))?;
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("simee scene"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default().using_resolution(adapter.limits()),
                experimental_features: Default::default(),
                memory_hints: wgpu::MemoryHints::Performance,
                trace: Default::default(),
            })
            .await
            .map_err(|e| Reason::GpuError.error(&format!("no WebGPU device: {e}")))?;
        let number = OPEN.with_borrow_mut(|(last, _)| {
            *last = last.wrapping_add(1);
            *last
        });
        let software = adapter.get_info().device_type == wgpu::DeviceType::Cpu;
        let shared = Rc::new(Shared {
            device,
            queue,
            instance,
            adapter,
            number,
            failed: RefCell::default(),
            listeners: RefCell::default(),
            by_canvas: Cell::new(false),
            software,
        });
        OPEN.with_borrow_mut(|(_, open)| open.insert(number, Rc::downgrade(&shared)));
        shared.device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| tell(number, Reason::GpuError, e.to_string())));
        shared.device.set_device_lost_callback(move |reason, message| tell(number, Reason::DeviceLost, format!("{reason:?}: {message}")));
        Ok(shared)
    }

    /// What went wrong first, as an error to throw.
    pub fn failed(&self) -> Option<JsValue> {
        self.failed.borrow().as_ref().map(|(reason, message)| reason.error(message))
    }

    /// Calls `f(error)` when the device fails; the number takes it off again.
    pub fn listen(&self, f: Function) -> u32 {
        let mut all = self.listeners.borrow_mut();
        let number = all.last().map_or(0, |(n, _)| n.wrapping_add(1));
        all.push((number, f));
        number
    }

    pub fn unlisten(&self, number: u32) {
        self.listeners.borrow_mut().retain(|(n, _)| *n != number);
    }
}

/// Tells who draws on device `number` that it failed, once. A device that was closed is in no list, so closing one
/// isn't a loss.
fn tell(number: u32, reason: Reason, message: String) {
    let Some(shared) = OPEN.with_borrow(|(_, open)| open.get(&number).and_then(Weak::upgrade)) else { return };
    if shared.failed.borrow().as_ref().is_some_and(|(r, _)| *r == Reason::DeviceLost || *r == reason) {
        return;
    }
    let error = reason.error(&message);
    *shared.failed.borrow_mut() = Some((reason, message));
    // Each hears of its device once: an error and then a loss are one end. A listener may close its scene, so none is
    // called with the list borrowed.
    let listeners = shared.listeners.take();
    for (_, f) in listeners {
        // What a listener throws is the page's own.
        let _ = f.call1(&JsValue::NULL, &error);
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        OPEN.with_borrow_mut(|(_, open)| open.remove(&self.number));
        self.device.destroy();
    }
}

/// A handle to a WebGPU device. A scene takes one and gives it back when it is freed; the device closes, with all that
/// is on it, when its last handle and scene are freed.
#[wasm_bindgen]
pub struct Gpu(pub(crate) Rc<Shared>);

#[wasm_bindgen]
impl Gpu {
    /// A new device. Rejects with a `SceneError`: `no-webgpu`, or `gpu-error` when there is an adapter but no device.
    pub async fn open() -> Result<Gpu, JsValue> {
        Shared::open().await.map(Gpu)
    }

    /// Another handle to the same device, for another scene of the page.
    pub fn share(&self) -> Gpu {
        Gpu(self.0.clone())
    }

    /// The browser's own device, for a page that draws on it too. Don't destroy it: free the handles.
    #[wasm_bindgen(getter, unchecked_return_type = "GPUDevice")]
    pub fn device(&self) -> JsValue {
        self.0.device.as_js_value().clone()
    }

    /// Why the device can't be used any more.
    #[wasm_bindgen(getter, unchecked_return_type = "SceneError | undefined")]
    pub fn failed(&self) -> JsValue {
        self.0.failed().unwrap_or(JsValue::UNDEFINED)
    }
}
