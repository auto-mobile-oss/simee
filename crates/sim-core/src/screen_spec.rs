//! The screen of a device, as plain data in millimeters: which display and face it is, its pixel
//! size and density, its outline and its cutout. The device model ([`crate::overlay`],
//! [`crate::safe_area`], [`crate::ios_display`]) reads it, and `simee-body`'s `body` builds each body's
//! screens from it, so nothing here may name `body` (`tests/sim_core_layers.rs` scans for it).

use crate::form_factor::Shape;

/// Millimeters per inch.
pub const MM_PER_INCH: f32 = 25.4;

/// Which of a device's screens this is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Display {
    /// The only screen.
    Main,
    /// A foldable's unfolded screen.
    Inner,
    /// A foldable's cover screen, in use folded.
    Outer,
}

/// Which face of the body a screen is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Face {
    Front,
    Back,
}

/// What cuts into the top of a screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CutoutKind {
    /// A notch from the top edge.
    Notch,
    /// A pill below the top edge (the Dynamic Island).
    Island,
    /// A round camera hole.
    PunchHole,
}

/// A cutout: its kind, its center relative to the screen's center and its size, mm.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cutout {
    pub kind: CutoutKind,
    pub center: [f32; 2],
    pub size: [f32; 2],
}

/// A size the maker publishes for a screen, kept to check the drawn screen against.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Published {
    /// The diagonal, inches (phones, tablets, foldables).
    Diagonal(f32),
    /// The display area, square millimeters (Apple Watch).
    Area(f32),
}

/// One screen on the body.
///
/// The face is drawn upright in the body's natural orientation and the mesh's UVs (`Role::Screen`)
/// follow it: (0, 0) is the face's top-left, u grows to the right, v grows down. [`px`](Self::px)
/// is that face's pixel size, so a frame whose size is `px` goes on the face as is.
///
/// A screen whose panel is stored on its side is the exception: the iPhone Duo's inner screen
/// (`iPhone-Duo`, [`Display::Inner`]) is a landscape panel the simulator holds a quarter turn from
/// upright, so its frame arrives 2007x2853 (portrait) while the face, and `px`, are 2853x2007.
/// The scene turns the frame a quarter turn clockwise onto the face: the frame's top edge runs
/// down the face's right side, its left edge along the face's top, and its right edge (where
/// `simee swipe --edge right` goes home) is the face's bottom. A face UV (u, v) samples the frame
/// at (v, 1 - u); the frame's (u, v) lands on the face at (1 - v, u). The `docs/ios-versions.md`
/// iPhone Duo section has the framebuffer side of this.
#[derive(Clone, Debug, PartialEq)]
pub struct Screen {
    pub display: Display,
    pub face: Face,
    /// The screen in pixels as simee reports it, in the body's natural orientation.
    pub px: (u32, u32),
    /// The panel's pixels per inch: the size of the screen on the body.
    pub ppi: f32,
    /// The screen's center, body coordinates (as seen from the front for a back-face screen).
    pub center: [f32; 2],
    /// simee's screen outline for the type.
    pub shape: Shape,
    /// The corner radius of a [`Shape::Rounded`] screen, mm.
    pub corner_radius: f32,
    pub cutout: Option<Cutout>,
    pub published: Option<Published>,
}

impl Screen {
    /// Width and height, mm.
    pub fn size(&self) -> [f32; 2] {
        [self.px.0 as f32 * MM_PER_INCH / self.ppi, self.px.1 as f32 * MM_PER_INCH / self.ppi]
    }

    /// Left, right, bottom and top edges, body coordinates.
    pub fn rect(&self) -> [f32; 4] {
        let [w, h] = self.size();
        [self.center[0] - w / 2.0, self.center[0] + w / 2.0, self.center[1] - h / 2.0, self.center[1] + h / 2.0]
    }

    /// The diagonal, inches.
    pub fn diagonal_inches(&self) -> f32 {
        let [w, h] = self.size();
        w.hypot(h) / MM_PER_INCH
    }
}
