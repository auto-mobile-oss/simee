//! What SimulatorKit's screen callbacks tell a consumer (#1242), decoded without the service.
//!
//! A display registers three callbacks: a frame was presented, the surface pair changed
//! (`framebufferSurface`, `maskedFramebufferSurface`), and the screen's properties changed. The
//! callbacks run on a service queue and must do almost nothing, so they only record into a
//! [`ScreenEvents`]; the consumer (the desktop's capture thread, the encoder, `wait_idle`) drains
//! it with [`ScreenEvents::take`] when it wakes and re-reads what changed: the surface only after
//! a surface change (a read is an XPC round trip), the orientation only after a property change.
//!
//! Measured on iOS 27.2: rotation is a property change with no surface change, a CarPlay attach is
//! a property change then a surface change, a detach is a property change then a `(nil, nil)`
//! surface pair, and frames are silent on a still screen.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};

/// Whether the surface pair the last surfaces-changed callback carried held a surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presence {
    /// No surfaces callback yet.
    Unknown,
    /// A surface is attached: wrap it (again).
    Attached,
    /// `(nil, nil)`: the screen went away (CarPlay detached).
    Detached,
}

/// What happened since the last [`ScreenEvents::take`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pending {
    /// Frames presented.
    pub frames: u64,
    /// The properties changed: read the orientation and screen ID again.
    pub properties: bool,
    /// The surface pair changed: fetch the surface again. `Some` carries what it said.
    pub surfaces: Option<Presence>,
}

impl Pending {
    /// Whether anything happened.
    pub fn any(&self) -> bool {
        self.frames > 0 || self.properties || self.surfaces.is_some()
    }
}

/// The callbacks' record: flags and a counter, so recording never blocks or allocates.
#[derive(Debug, Default)]
pub struct ScreenEvents {
    frames: AtomicU64,
    properties: AtomicBool,
    /// 0 none, 1 attached, 2 detached.
    surfaces: AtomicU8,
}

const NONE: u8 = 0;
const ATTACHED: u8 = 1;
const DETACHED: u8 = 2;

impl ScreenEvents {
    /// A new, empty record.
    pub fn new() -> Self {
        Self::default()
    }

    /// The frame callback fired.
    pub fn frame(&self) {
        self.frames.fetch_add(1, Ordering::Relaxed);
    }

    /// The properties-changed callback fired.
    pub fn properties_changed(&self) {
        self.properties.store(true, Ordering::Release);
    }

    /// The surfaces-changed callback fired; `surface` and `masked` say whether each argument was
    /// non-nil. Both nil is a detach; either present is an attach (the masked one is nil on a
    /// CarPlay screen).
    pub fn surfaces_changed(&self, surface: bool, masked: bool) {
        let state = if surface || masked { ATTACHED } else { DETACHED };
        self.surfaces.store(state, Ordering::Release);
    }

    /// Drains what happened since the last call.
    pub fn take(&self) -> Pending {
        let surfaces = match self.surfaces.swap(NONE, Ordering::AcqRel) {
            ATTACHED => Some(Presence::Attached),
            DETACHED => Some(Presence::Detached),
            _ => None,
        };
        Pending { frames: self.frames.swap(0, Ordering::AcqRel), properties: self.properties.swap(false, Ordering::AcqRel), surfaces }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_still_screen_records_nothing() {
        let e = ScreenEvents::new();
        assert!(!e.take().any());
    }

    #[test]
    fn frames_are_counted_and_drained() {
        let e = ScreenEvents::new();
        (0..3).for_each(|_| e.frame());
        assert_eq!(e.take().frames, 3);
        assert_eq!(e.take().frames, 0);
    }

    #[test]
    fn rotation_is_a_property_change_without_a_surface_change() {
        let e = ScreenEvents::new();
        e.properties_changed();
        e.properties_changed();
        let p = e.take();
        assert!(p.properties);
        assert_eq!(p.surfaces, None);
        assert!(!e.take().properties);
    }

    #[test]
    fn carplay_attach_then_detach() {
        let e = ScreenEvents::new();
        e.properties_changed();
        e.surfaces_changed(true, false);
        assert_eq!(e.take(), Pending { frames: 0, properties: true, surfaces: Some(Presence::Attached) });
        e.properties_changed();
        e.surfaces_changed(false, false);
        assert_eq!(e.take(), Pending { frames: 0, properties: true, surfaces: Some(Presence::Detached) });
    }

    #[test]
    fn the_last_surface_pair_wins() {
        let e = ScreenEvents::new();
        e.surfaces_changed(false, false);
        e.surfaces_changed(true, true);
        assert_eq!(e.take().surfaces, Some(Presence::Attached));
    }

    #[test]
    fn a_masked_surface_alone_is_attached() {
        let e = ScreenEvents::new();
        e.surfaces_changed(false, true);
        assert_eq!(e.take().surfaces, Some(Presence::Attached));
    }
}
