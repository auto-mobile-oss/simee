//! The scene for a player: a [`View`] keeps one texture for each display of a body, which the caller fills with
//! pictures as they are decoded, and draws the body into any target. A browser canvas is one (`player/scene-web`);
//! the tests draw into a texture and compare it with [`super::offscreen`]'s take of the same pose.
//!
//! What it carries between draws is the picture on each glass and the stage's color, nothing else: it makes no
//! kept copies of its own (`Stage::other` is always given), so the same pictures and the same [`Look`] draw the
//! same pixels whatever was drawn before.

use std::sync::Arc;

use sim_body::body::{self, Body, Detail, Display, Mesh};
use sim_body::scene::frame::{self, Subject};
use sim_body::scene::glasses::Glasses;
use sim_body::scene::pick::{Pick, Solid, Target};
use sim_body::scene::record::Pose;

use super::super::wgpu;
use super::{COLOR, Gpu, Job, Other, Shot, Slot, Stage};
use wgpu::mipmap::MipmapChain;

/// How the device is drawn: what a recording says of it at one time, and the camera.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    /// The display in use. A body without it uses its first.
    pub live: Display,
    /// The hinge's angle, within the body's range (`glasses::Held::hinge`); none rests it as the live display has it.
    pub hinge: Option<f32>,
    /// Whether the screen is on: off, both glasses are dark.
    pub on: bool,
    /// The camera, the device's turn and the light. Its hinge isn't read.
    pub pose: Pose,
}

/// The picture on one display's glass.
struct Picture {
    display: Display,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    size: (u32, u32),
    chain: MipmapChain,
}

/// See the module's documentation.
pub struct View {
    device: wgpu::Device,
    queue: wgpu::Queue,
    gpu: Gpu,
    body: Arc<Body>,
    mesh: Arc<Mesh>,
    pictures: Vec<Picture>,
    /// Black: a glass without a picture, or with the screen off.
    dark: (wgpu::Texture, wgpu::TextureView),
    mips: wgpu::MipmapGenerator,
    /// What the last drawing showed, at which size: where a pick looks.
    drawn: Option<(Look, Glasses, (u32, u32))>,
    /// The stage's color, linear.
    pub background: [f32; 3],
}

impl View {
    /// A view of `body` meshed at `detail`, every glass dark. The caller watches the device's errors: what the GPU
    /// refuses shows up only there.
    pub fn new(device: wgpu::Device, queue: wgpu::Queue, body: Arc<Body>, detail: Detail) -> View {
        let dark = texture(&device, (1, 1), 1);
        queue.write_texture(
            dark.as_image_copy(),
            &[0, 0, 0, 255],
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: Some(1) },
            wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        );
        View {
            gpu: Gpu::new(&device, COLOR, false),
            mesh: body::cached_mesh_at(&body, detail),
            mips: wgpu::MipmapGenerator::new(&device),
            dark: (dark.clone(), dark.create_view(&Default::default())),
            pictures: Vec::new(),
            drawn: None,
            background: [0.0; 3],
            device,
            queue,
            body,
        }
    }

    pub fn body(&self) -> &Arc<Body> {
        &self.body
    }

    pub fn mesh(&self) -> &Arc<Mesh> {
        &self.mesh
    }

    /// Puts a picture of `size` pixels on `display`: `upload` fills the texture's first level, before this returns, and
    /// the GPU makes the smaller ones. An error leaves the glass dark.
    pub fn write(
        &mut self,
        display: Display,
        size: (u32, u32),
        upload: impl FnOnce(&wgpu::Queue, &wgpu::Texture) -> Result<(), String>,
    ) -> Result<(), String> {
        let fits = super::offscreen::check_size(size, self.device.limits().max_texture_dimension_2d);
        if let Err(e) = fits {
            self.darken(display);
            return Err(format!("the picture: {e}"));
        }
        if self.body.screen(display).is_none() {
            return Err(format!("{} has no such display", self.body.name));
        }
        // Out of the list until it is whole, so a failure can't leave half a picture.
        let kept = self.take(display).filter(|p| {
            let fits = p.size == size;
            if !fits {
                p.texture.destroy();
            }
            fits
        });
        let mut picture = kept.unwrap_or_else(|| {
            let texture = texture(&self.device, size, size.0.max(size.1).ilog2() + 1);
            Picture { display, view: texture.create_view(&Default::default()), texture, size, chain: MipmapChain::default() }
        });
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("simee scene mips") });
        let written = upload(&self.queue, &picture.texture).and_then(|()| {
            self.mips.generate_cached(&mut encoder, &picture.texture, &mut picture.chain).map_err(|e| format!("the picture's mips: {e:?}"))
        });
        if let Err(e) = written {
            picture.texture.destroy();
            return Err(e);
        }
        self.queue.submit([encoder.finish()]);
        self.pictures.push(picture);
        Ok(())
    }

    fn take(&mut self, display: Display) -> Option<Picture> {
        let at = self.pictures.iter().position(|p| p.display == display)?;
        Some(self.pictures.swap_remove(at))
    }

    /// Takes the picture off `display`: dark glass.
    pub fn darken(&mut self, display: Display) {
        if let Some(p) = self.take(display) {
            p.texture.destroy();
        }
    }

    /// The live display and how both glasses lie at `look`; none for a body with no screen.
    fn glasses(&self, look: &Look) -> Option<Glasses> {
        let live = self.body.screen(look.live).or(self.body.screens.first())?;
        let size = |d: Display| self.pictures.iter().find(|p| p.display == d).map(|p| p.size);
        let other = self.body.screens.iter().find(|s| s.display != live.display).and_then(|s| size(s.display));
        Glasses::new(&self.body, (live.display, size(live.display).unwrap_or(live.px)), other, look.hinge, look.on)
    }

    /// How the live display's picture lies on the body: what the camera frames.
    pub fn placed(&self, live: Display, hinge: Option<f32>) -> Option<frame::Placement> {
        let look = Look {
            live,
            hinge,
            on: true,
            pose: Pose { camera: Default::default(), turn: Default::default(), hinge: None, studio: Default::default() },
        };
        self.glasses(&look).map(|g| g.live)
    }

    /// The job for `look` and where the flat screen lies in a target of `size`, as a take has them.
    fn job(&self, look: &Look, glasses: &Glasses, size: (u32, u32)) -> Option<(Job, [f32; 3])> {
        let job = Job::new(Shot {
            body: self.body.clone(),
            mesh: self.mesh.clone(),
            placement: glasses.live,
            hinge: Some(glasses.hinge),
            device: String::new(),
            camera: look.pose.camera,
            turn: look.pose.turn,
            studio: look.pose.studio,
            mate: None,
            hold: Default::default(),
            quality: None,
        });
        let shown = glasses.shown(&self.body)?;
        let subject = Subject { body: &self.body, mesh: &self.mesh, placement: glasses.live, hinge: glasses.hinge };
        let flat = frame::stage(&subject, (size.0 as f32, size.1 as f32), shown.0 as f32 / shown.1.max(1) as f32);
        Some((job, super::offscreen::flat_center(flat, size)))
    }

    /// Draws `look` over all of `target`, a texture of `size` pixels in `format`, and submits it.
    pub fn draw(&mut self, target: &wgpu::TextureView, format: wgpu::TextureFormat, size: (u32, u32), look: &Look) -> Result<(), String> {
        super::offscreen::check_size(size, self.device.limits().max_texture_dimension_2d)?;
        if self.drawn.is_none_or(|(.., drawn)| drawn != size) {
            // Freed now: a browser would keep them until its next garbage collection.
            self.gpu.free_targets();
        }
        let none = || format!("{} has no screen", self.body.name);
        let glasses = self.glasses(look).ok_or_else(none)?;
        let (job, flat) = self.job(look, &glasses, size).ok_or_else(none)?;
        let picture = |d: Display| {
            let p = self.pictures.iter().find(|p| p.display == d && look.on);
            p.map_or((&self.dark.1, (1, 1)), |p| (&p.view, p.size))
        };
        let (screen, (w, h)) = picture(glasses.live.display);
        let stage = Stage {
            size,
            screen,
            rect: [0.0, 0.0, w as f32, h as f32],
            mate_rect: None,
            flat,
            srgb: false,
            bg: self.background,
            other: glasses.other.map(|glass| Other { screen: picture(glass.display).0, glass }),
        };
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("simee scene view") });
        self.gpu.draw(&self.device, &self.queue, &mut encoder, &stage, &job, (None, false));
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("simee scene view"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        let slot = Slot {
            rect: [0.0, 0.0, size.0 as f32, size.1 as f32],
            scale: 1.0,
            data: [0.0; 4],
            origin: [0.0; 2],
            // A target that doesn't encode by itself gets encoded values.
            srgb: !format.is_srgb(),
        };
        self.gpu.blit(&self.device, &self.queue, &mut pass, &slot, ([size.0, size.1], format));
        drop(pass);
        self.queue.submit([encoder.finish()]);
        self.drawn = Some((*look, glasses, size));
        Ok(())
    }

    /// The display at pixel `at` of the last drawing, and where on its upright picture: (0, 0) its top left,
    /// (1, 1) its bottom right. None beside the screens, on their backs and where another part hides them. A picture
    /// written since changes nothing until it is drawn.
    pub fn pick(&self, at: [f32; 2]) -> Option<(Display, [f32; 2])> {
        let (pick, glasses) = self.picker()?;
        let hit = pick.at(at)?;
        let display = if hit.target == Target::Device { glasses.live.display } else { glasses.other?.display };
        Some((display, hit.uv))
    }

    /// The way back: the pixels of the last drawing at which `display` shows these places of its upright picture; none
    /// for those that aren't in sight.
    pub fn places(&self, display: Display, uvs: &[[f32; 2]]) -> Vec<Option<[f32; 2]>> {
        let Some((pick, glasses)) = self.picker() else { return vec![None; uvs.len()] };
        let target = if glasses.live.display == display { Target::Device } else { Target::Companion };
        uvs.iter().map(|uv| pick.place(target, *uv)).collect()
    }

    /// The screens as the last drawing has them.
    fn picker(&self) -> Option<(Pick, &Glasses)> {
        let (look, glasses, size) = self.drawn.as_ref()?;
        let size = *size;
        let (job, flat) = self.job(look, glasses, size)?;
        let solved = job.solve(size, flat);
        let models = job.models(&solved, false)?;
        // One solid for each display, both of the one body.
        let solid = |target, display, quarters| {
            let s = self.body.screen(display)?;
            Some(Solid::new(target, self.mesh.clone(), models, s.display, s.rect(), s.face, quarters))
        };
        let live = glasses.live;
        let second = glasses.other.and_then(|o| solid(Target::Companion, o.display, o.quarters));
        let solids = [solid(Target::Device, live.display, live.quarters), second].into_iter().flatten().collect();
        Some((Pick::new(&solved.view_proj, (size.0 as f32, size.1 as f32), solids)?, glasses))
    }

    /// What its textures and buffers take on the GPU, bytes, reckoned from their sizes.
    pub fn gpu_bytes(&self) -> u64 {
        // The smaller levels add a third.
        let pictures: u64 = self.pictures.iter().map(|p| u64::from(p.size.0) * u64::from(p.size.1) * 16 / 3).sum();
        pictures + self.gpu.bytes()
    }

    /// Frees its textures and buffers on the GPU now, for a device others still use. Dropped without it, they go when
    /// the device or its owner lets go of them, in a browser at a garbage collection.
    pub fn destroy(mut self) {
        for p in &self.pictures {
            p.texture.destroy();
        }
        self.dark.0.destroy();
        self.gpu.destroy();
    }
}

/// A display's texture, with room for `levels` mips. Its format decodes when sampled, so filtering is in linear light.
fn texture(device: &wgpu::Device, size: (u32, u32), levels: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("simee scene display"),
        size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: levels,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        // A browser copies a video frame in by drawing it, and the mips are drawn too.
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    })
}
