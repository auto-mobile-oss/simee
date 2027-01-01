//! A recording's device in a Rune window (#6297): unlike a live device, whose screen is sampled from the window's own
//! picture of it, it comes with a picture for each glass, and with the moment they are of.
//!
//! [`Played`] is plain data, made by the window for one drawing. What it takes on the GPU is a `Screen`: a texture for
//! each display, filled only when its picture is another one, so a camera moved over a paused recording uploads nothing.

use std::sync::Arc;

use sim_body::body::{Body, Display, Mesh};
use sim_body::scene::frame::{self, Shot as Solved, Subject};
use sim_body::scene::glasses::Glasses;
use sim_body::scene::pick::{Pick, Solid, Target};
use sim_body::scene::record::Pose;
use sim_core::frame::Frame;

use super::super::wgpu;
use super::{COLOR, Gpu, Job, Other, Shot, Stage};
use wgpu::mipmap::MipmapChain;

/// The effect mark of the slot a recording's device is drawn in.
pub const MARK: u32 = 6297;

/// A recording's device at one time, as it is drawn.
#[derive(Clone)]
pub struct Played {
    pub body: Arc<Body>,
    pub mesh: Arc<Mesh>,
    /// Where both pictures lie, and the hinge's angle.
    pub glasses: Glasses,
    /// The camera, the device's turn and the light. Its hinge isn't read.
    pub pose: Pose,
    /// The live display's picture and the other's last one; none is dark glass.
    pub live: Option<Arc<Frame>>,
    pub other: Option<Arc<Frame>>,
}

impl Played {
    /// The live picture's aspect ratio as the body has it, whatever it is scaled to.
    fn aspect(&self) -> f32 {
        let (w, h) = self.glasses.shown(&self.body).unwrap_or((1, 1));
        w as f32 / h.max(1) as f32
    }

    fn subject(&self) -> Subject<'_> {
        Subject { body: &self.body, mesh: &self.mesh, placement: self.glasses.live, hinge: self.glasses.hinge }
    }

    /// The camera solved for a slot of `size`, in any unit.
    fn solve(&self, size: (f32, f32)) -> Solved {
        frame::solve_staged(&self.subject(), &self.pose.camera, self.pose.turn, size, self.aspect())
    }

    /// Both glasses as they are drawn in a slot of `size`, for going from a place on one to the slot and back: the live
    /// one is [`Target::Device`].
    pub fn pick(&self, size: (f32, f32)) -> Option<Pick> {
        let solved = self.solve(size);
        let solid = |target, display, quarters| {
            let s = self.body.screen(display)?;
            Some(Solid::new(target, self.mesh.clone(), solved.models, s.display, s.rect(), s.face, quarters))
        };
        let Glasses { live, other, .. } = self.glasses;
        let second = other.and_then(|o| solid(Target::Companion, o.display, o.quarters));
        let solids = [solid(Target::Device, live.display, live.quarters), second].into_iter().flatten().collect();
        Pick::new(&solved.view_proj, size, solids)
    }

    fn job(&self) -> Job {
        Job::new(Shot {
            body: self.body.clone(),
            mesh: self.mesh.clone(),
            placement: self.glasses.live,
            hinge: Some(self.glasses.hinge),
            device: String::new(),
            camera: self.pose.camera,
            turn: self.pose.turn,
            studio: self.pose.studio,
            mate: None,
            hold: Default::default(),
            quality: None,
        })
    }
}

/// The picture on one display's glass.
struct Picture {
    display: Display,
    /// What the texture was filled from.
    of: Arc<Frame>,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    chain: MipmapChain,
}

/// What a [`Played`] has on the GPU. Dropped, all of it goes.
pub(super) struct Screen {
    pub gpu: Gpu,
    pictures: Vec<Picture>,
    dark: wgpu::TextureView,
    mips: wgpu::MipmapGenerator,
    /// How many pictures were uploaded.
    #[cfg(test)]
    uploads: usize,
}

impl Screen {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Screen {
        let dark = texture(device, (1, 1), 1);
        write(queue, &dark, (1, 1), &[0, 0, 0, 255]);
        Screen {
            gpu: Gpu::new(device, COLOR, false),
            pictures: Vec::new(),
            dark: dark.create_view(&Default::default()),
            mips: wgpu::MipmapGenerator::new(device),
            #[cfg(test)]
            uploads: 0,
        }
    }

    /// Puts `frame` on `display`'s glass, unless it is there already. One the GPU can't take leaves the glass dark.
    fn fill(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        display: Display,
        frame: &Arc<Frame>,
    ) {
        let at = self.pictures.iter().position(|p| p.display == display);
        if at.is_some_and(|i| Arc::ptr_eq(&self.pictures[i].of, frame)) {
            return;
        }
        let old = at.map(|i| self.pictures.swap_remove(i));
        let size = (frame.width, frame.height);
        let whole = frame.rgba.len() == size.0 as usize * size.1 as usize * 4;
        if !whole || super::offscreen::check_size(size, device.limits().max_texture_dimension_2d).is_err() {
            return;
        }
        let kept = old.filter(|p| (p.of.width, p.of.height) == size);
        let (texture, view, mut chain) = kept.map(|p| (p.texture, p.view, p.chain)).unwrap_or_else(|| {
            let t = texture(device, size, size.0.max(size.1).ilog2() + 1);
            let view = t.create_view(&Default::default());
            (t, view, MipmapChain::default())
        });
        write(queue, &texture, size, &frame.rgba);
        if self.mips.generate_cached(encoder, &texture, &mut chain).is_err() {
            return;
        }
        #[cfg(test)]
        {
            self.uploads += 1;
        }
        self.pictures.push(Picture { display, of: frame.clone(), texture, view, chain });
    }

    /// Draws `p` into the scene's own targets for a slot of `size` pixels on a stage of color `bg`, linear; [`Gpu::blit`]
    /// then puts it in the window.
    pub fn draw(
        &mut self,
        (device, queue): (&wgpu::Device, &wgpu::Queue),
        encoder: &mut wgpu::CommandEncoder,
        size: (u32, u32),
        p: &Played,
        bg: [f32; 3],
    ) {
        let live = p.glasses.live.display;
        if let Some(f) = &p.live {
            self.fill(device, queue, encoder, live, f);
        }
        if let (Some(f), Some(o)) = (&p.other, &p.glasses.other) {
            self.fill(device, queue, encoder, o.display, f);
        }
        // A picture that isn't this moment's isn't shown: the glass is dark.
        let picture = |display: Display, frame: &Option<Arc<Frame>>| {
            let has = |q: &&Picture| q.display == display && frame.as_ref().is_some_and(|f| Arc::ptr_eq(f, &q.of));
            self.pictures.iter().find(has).map_or((&self.dark, (1, 1)), |q| (&q.view, (q.of.width, q.of.height)))
        };
        let (screen, (w, h)) = picture(live, &p.live);
        let job = p.job();
        let flat = frame::stage(&p.subject(), (size.0 as f32, size.1 as f32), p.aspect());
        let stage = Stage {
            size,
            screen,
            rect: [0.0, 0.0, w as f32, h as f32],
            mate_rect: None,
            flat: super::offscreen::flat_center(flat, size),
            srgb: false,
            bg,
            other: p.glasses.other.map(|glass| Other { screen: picture(glass.display, &p.other).0, glass }),
        };
        self.gpu.draw(device, queue, encoder, &stage, &job, (None, false));
    }

    /// [`Screen::draw`] for a window's slot.
    #[cfg(feature = "compose")]
    pub fn draw_slot(
        &mut self,
        gpu: (&wgpu::Device, &wgpu::Queue),
        encoder: &mut wgpu::CommandEncoder,
        slot: &super::Slot,
        p: &Played,
        bg: [f32; 3],
    ) {
        let side = |v: f32| (v.round() as u32).max(1);
        self.draw(gpu, encoder, (side(slot.rect[2]), side(slot.rect[3])), p, bg);
    }
}

/// A display's texture, with room for `levels` mips. Its format decodes when sampled, so filtering is in linear light.
fn texture(device: &wgpu::Device, (width, height): (u32, u32), levels: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("simee recorded display"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: levels,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        // The mips are drawn.
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    })
}

fn write(queue: &wgpu::Queue, texture: &wgpu::Texture, (width, height): (u32, u32), rgba: &[u8]) {
    queue.write_texture(
        texture.as_image_copy(),
        rgba,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(width * 4), rows_per_image: Some(height) },
        wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
    );
}

#[cfg(test)]
mod tests {
    use sim_body::body::{self, Detail};
    use sim_body::scene::camera::{Camera, Turn};

    use super::*;

    const SLOT: (f32, f32) = (800.0, 600.0);

    fn plain((width, height): (u32, u32), c: [u8; 4]) -> Arc<Frame> {
        Arc::new(Frame { width, height, rgba: c.repeat((width * height) as usize) })
    }

    /// The Duo half open, its inner screen live, seen from `yaw` degrees.
    pub(crate) fn duo(yaw: f32) -> Played {
        let body = body::get("iPhone-Duo").expect("a body");
        let (inner, outer) = ((480, 336), (328, 480));
        let glasses = Glasses::new(&body, (Display::Inner, inner), Some(outer), Some(100.0), true).expect("two glasses");
        let camera = Camera { yaw: yaw.to_radians(), pitch: 0.17, ..Camera::default() };
        let pose = Pose { camera, turn: Turn::default(), hinge: None, studio: Default::default() };
        let mesh = body::cached_mesh_at(&body, Detail::Low);
        Played { body, mesh, glasses, pose, live: Some(plain(inner, [30, 60, 220, 255])), other: Some(plain(outer, [220, 30, 30, 255])) }
    }

    /// The pointer's way and the renderer's are the same one: the camera is solved alike by both.
    #[test]
    fn a_pick_looks_where_the_gpu_draws() {
        for yaw in [-60.0, 0.0, 35.0] {
            let p = duo(yaw);
            let (size, job) = ((800, 600), p.job());
            let flat = super::super::offscreen::flat_center(frame::stage(&p.subject(), SLOT, p.aspect()), size);
            let (drawn, picked) = (job.solve(size, flat), p.solve(SLOT));
            let apart = |a: &[[f32; 4]; 4], b: &[[f32; 4]; 4]| {
                a.iter().flatten().zip(b.iter().flatten()).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max)
            };
            assert!(apart(&drawn.view_proj, &picked.view_proj) < 1e-4, "{yaw}");
            let models = job.models(&drawn, false).expect("a body");
            assert!(models.iter().zip(&picked.models).all(|(a, b)| apart(a, b) < 1e-3), "{yaw}");
        }
    }

    #[test]
    fn each_glass_is_found_from_its_side() {
        let middle = |p: &Played, t| p.pick(SLOT).expect("a pick").places(t, &[[0.3, 0.5]])[0];
        let (inside, cover) = (duo(20.0), duo(180.0));
        assert!(middle(&inside, Target::Device).is_some() && middle(&inside, Target::Companion).is_none());
        assert!(middle(&cover, Target::Device).is_none() && middle(&cover, Target::Companion).is_some());
    }

    #[test]
    fn a_picture_is_uploaded_once_and_the_scene_shows_it() {
        let Some((device, queue)) = super::super::offscreen::test_device() else { return };
        let mut screen = Screen::new(&device, &queue);
        let draw = |screen: &mut Screen, p: &Played| {
            let mut encoder = device.create_command_encoder(&Default::default());
            screen.draw((&device, &queue), &mut encoder, (320, 240), p, [0.0; 3]);
            queue.submit([encoder.finish()]);
        };
        let p = duo(20.0);
        for _ in 0..3 {
            draw(&mut screen, &p);
        }
        assert_eq!(screen.uploads, 2, "one a glass");
        // The camera moves and the pictures don't.
        draw(&mut screen, &Played { pose: duo(-40.0).pose, ..p.clone() });
        assert_eq!(screen.uploads, 2);
        let next = Played { live: Some(plain((480, 336), [1, 2, 3, 255])), ..p.clone() };
        draw(&mut screen, &next);
        assert_eq!((screen.uploads, screen.pictures.len()), (3, 2));
        // What a glass no longer shows is not drawn from what it had.
        draw(&mut screen, &Played { live: None, other: None, ..p });
        assert_eq!(screen.uploads, 3);
        assert!(screen.gpu.ready);
    }
}
