//! What the browser test needs and the package leaves out.

use sim_body::body::{Detail, Display};
use sim_body::scene::glasses::Glasses;
use sim_core::frame::Frame;
use simee_scene::gpu::offscreen::{Offscreen, Take};
use wasm_bindgen::prelude::*;

use crate::bindings::{Drawn, Scene};
use crate::gpu::{Reason, wrong};

#[wasm_bindgen]
impl Scene {
    /// The last drawing as `simee-scene`'s offscreen renderer takes it, on a device of its own, with these RGBA
    /// pictures on the two glasses: the picture's RGBA bytes.
    pub async fn take(&self, inner: Vec<u8>, inner_width: u32, outer: Vec<u8>, outer_width: u32) -> Result<Vec<u8>, JsValue> {
        let Drawn { look, size, .. } = self.last.ok_or_else(|| wrong("nothing is drawn yet"))?;
        let body = self.view()?.body().clone();
        let frame = |rgba: Vec<u8>, width: u32| Frame { width, height: (rgba.len() / 4) as u32 / width.max(1), rgba };
        let (inner, outer) = (frame(inner, inner_width), frame(outer, outer_width));
        let (first, second) = if look.live == Display::Outer { (&outer, &inner) } else { (&inner, &outer) };
        let of = |f: &Frame| (f.width, f.height);
        let glasses =
            Glasses::new(&body, (look.live, of(first)), Some(of(second)), look.hinge, look.on).ok_or_else(|| wrong("no glasses"))?;
        let mut gpu = Offscreen::request().await.map_err(|e| Reason::GpuError.error(&e))?;
        let take = Take {
            body,
            pose: &look.pose,
            size,
            detail: Detail::High,
            quality: None,
            frame: Some(first),
            glasses: Some((&glasses, Some(second))),
            env: None,
            bg: self.background,
        };
        Ok(gpu.draw_async(&take).await.map_err(|e| Reason::GpuError.error(&e))?.srgb)
    }
}
