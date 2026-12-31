//! A [`Renderer`] with no library behind it, for tests of the device that drives one: it only keeps
//! the books gfxstream's `VirtioGpuFrontend` does, of contexts, resources and the render threads of
//! address-space graphics rings. The books are the calling thread's own, so a test makes its calls
//! from one thread and tests don't see each other's.
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use super::*;

const CONTEXT_CREATE: u32 = 0x1001;
const CONTEXT_PING: u32 = 0x1002;
const EINVAL: c_int = -22;

struct Resource {
    /// Tells apart the memory of two resources that had one id.
    memory: u32,
    size: u64,
    contexts: BTreeSet<u32>,
    backed: bool,
}

#[derive(Default)]
struct Books {
    last: u32,
    /// Each context's rings: resource to render thread.
    contexts: BTreeMap<u32, BTreeMap<u32, u32>>,
    resources: BTreeMap<u32, Resource>,
    /// Render threads that run, and the ring memory each uses.
    threads: BTreeMap<u32, u32>,
    strays: usize,
    /// The (context, resource) of each `GFXSTREAM_CONTEXT_PING`.
    pings: Vec<(u32, u32)>,
}

impl Books {
    fn next(&mut self) -> u32 {
        self.last += 1;
        self.last
    }

    fn add(&mut self, id: u32, size: u64, backed: bool) -> c_int {
        let memory = self.next();
        self.resources.insert(id, Resource { memory, size, contexts: BTreeSet::new(), backed });
        0
    }

    fn detach(&mut self, ctx: u32, res: u32) {
        let (Some(rings), Some(r)) = (self.contexts.get_mut(&ctx), self.resources.get_mut(&res)) else { return };
        if let Some(thread) = rings.remove(&res) {
            self.threads.remove(&thread);
        }
        r.contexts.remove(&ctx);
    }
}

thread_local! {
    static BOOKS: RefCell<Books> = RefCell::default();
}

fn books<T>(f: impl FnOnce(&mut Books) -> T) -> T {
    BOOKS.with_borrow_mut(f)
}

/// Render threads that run.
pub fn render_threads() -> usize {
    books(|b| b.threads.len())
}

/// Render threads that still ran when the resource whose memory they use went, so far.
pub fn stray_render_threads() -> usize {
    books(|b| b.strays)
}

/// The (context, resource) of each `GFXSTREAM_CONTEXT_PING` so far, in order.
pub fn pings() -> Vec<(u32, u32)> {
    books(|b| b.pings.clone())
}

/// Live contexts, in order.
pub fn contexts() -> Vec<u32> {
    books(|b| b.contexts.keys().copied().collect())
}

/// Live resources, in order.
pub fn resources() -> Vec<u32> {
    books(|b| b.resources.keys().copied().collect())
}

/// Live resources with guest memory attached, in order.
pub fn backed() -> Vec<u32> {
    books(|b| b.resources.iter().filter(|(_, r)| r.backed).map(|(&id, _)| id).collect())
}

/// [`Renderer::set_dma_translator`] with no library to tell. The translator is the process's.
pub fn set_dma_translator(translate: Option<DmaTranslator>) {
    replace_dma_translator(translate);
}

/// The calling thread asks for the memory at `gpa`, as a render thread does before a copy.
pub fn dma_host_addr(gpa: u64) -> *mut u8 {
    dma_get_host_addr(gpa).cast()
}

/// The calling thread is done with the memory it asked for.
pub fn dma_done(gpa: u64) {
    dma_unlock(gpa);
}

/// The fake renderer. It has no capability sets, and signals no fence.
pub fn renderer() -> Renderer {
    Renderer {
        api: Api {
            init,
            get_cap_set,
            fill_caps,
            context_create,
            context_destroy,
            resource_create,
            resource_unref,
            attach_iov,
            detach_iov,
            ctx_attach_resource,
            ctx_detach_resource,
            submit_cmd,
            transfer_read_iov,
            transfer_write_iov,
            create_blob,
            resource_map,
            resource_unmap,
            resource_map_info,
            export_blob,
            create_fence,
            suspend: nothing,
            snapshot: no_file,
            restore: no_file,
            resume: nothing,
        },
        handle: std::ptr::null_mut(),
        backend: PathBuf::new(),
        fb: OnceLock::new(),
        vk: OnceLock::new(),
        vk_trust: AtomicU8::new(VkTrust::Unchecked as u8),
        gl: AtomicBool::new(false),
        gl_composed: AtomicBool::new(false),
        exports_blobs: AtomicBool::new(false),
        iovs: Mutex::new(IovStore::default()),
        #[cfg(target_os = "macos")]
        metal: OnceLock::new(),
        post: metal::LastPost::default(),
        revision: None,
        fork_release: None,
    }
}

/// A second create of a live id takes the first's place, as gfxstream's does.
extern "C" fn context_create(ctx: u32, _: u32, _: *const c_char, _: u32) -> c_int {
    books(|b| b.contexts.insert(ctx, BTreeMap::new()));
    0
}

extern "C" fn context_destroy(ctx: u32) {
    books(|b| {
        for thread in b.contexts.remove(&ctx).unwrap_or_default().into_values() {
            b.threads.remove(&thread);
        }
    });
}

unsafe extern "C" fn resource_create(args: *mut ResourceCreateArgs, _: *mut Iov, n: u32) -> c_int {
    // SAFETY: `Renderer::resource_create` passes its live arguments.
    let id = unsafe { (*args).handle };
    books(|b| b.add(id, 0, n > 0))
}

unsafe extern "C" fn create_blob(_: u32, res: u32, blob: *const CreateBlob, _: *const Iov, _: u32, _: *const c_void) -> c_int {
    // SAFETY: `Renderer::create_blob` passes its live descriptor.
    let size = unsafe { (*blob).size };
    books(|b| b.add(res, size, false))
}

/// Detaches the resource from the contexts it is attached to, and from no other.
extern "C" fn resource_unref(res: u32) {
    books(|b| {
        for ctx in b.resources.get(&res).map(|r| r.contexts.clone()).unwrap_or_default() {
            b.detach(ctx, res);
        }
        if let Some(gone) = b.resources.remove(&res) {
            b.strays += b.threads.values().filter(|&&memory| memory == gone.memory).count();
        }
    });
}

extern "C" fn attach_iov(res: c_int, _: *mut Iov, n: c_int) -> c_int {
    books(|b| {
        let Some(r) = b.resources.get_mut(&(res as u32)) else { return EINVAL };
        r.backed = n > 0;
        0
    })
}

extern "C" fn detach_iov(res: c_int, _: *mut *mut Iov, _: *mut c_int) {
    books(|b| {
        if let Some(r) = b.resources.get_mut(&(res as u32)) {
            r.backed = false;
        }
    });
}

extern "C" fn ctx_attach_resource(ctx: c_int, res: c_int) {
    books(|b| {
        if let (true, Some(r)) = (b.contexts.contains_key(&(ctx as u32)), b.resources.get_mut(&(res as u32))) {
            r.contexts.insert(ctx as u32);
        }
    });
}

extern "C" fn ctx_detach_resource(ctx: c_int, res: c_int) {
    books(|b| b.detach(ctx as u32, res as u32));
}

/// `GFXSTREAM_CONTEXT_CREATE {resource}` starts a render thread and `GFXSTREAM_CONTEXT_PING` is
/// kept; the rest does nothing.
unsafe extern "C" fn submit_cmd(cmd: *mut Command) -> c_int {
    // SAFETY: `Renderer::submit` passes a live command whose pointer and length are one buffer's.
    let (ctx, bytes) = unsafe { ((*cmd).ctx_id, std::slice::from_raw_parts((*cmd).cmd, (*cmd).cmd_size as usize)) };
    let word = |i: usize| bytes.get(i * 4..i * 4 + 4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]));
    let Some(op) = word(0) else { return EINVAL };
    if op == CONTEXT_PING {
        books(|b| b.pings.extend(word(1).map(|res| (ctx, res))));
    }
    if op != CONTEXT_CREATE {
        return 0;
    }
    books(|b| {
        let thread = b.next();
        let ring = word(1).and_then(|res| Some((res, b.resources.get(&res)?.memory)));
        let (Some((res, memory)), Some(rings)) = (ring, b.contexts.get_mut(&ctx)) else { return EINVAL };
        rings.insert(res, thread);
        b.threads.insert(thread, memory);
        0
    })
}

/// The blob's size at an address nothing may read.
unsafe extern "C" fn resource_map(res: u32, at: *mut *mut c_void, size: *mut u64) -> c_int {
    let Some(len) = books(|b| b.resources.get(&res).map(|r| r.size)) else { return EINVAL };
    // SAFETY: `Renderer::map` passes its live locals.
    unsafe { (*at, *size) = (std::ptr::without_provenance_mut(0x1_0000), len) };
    0
}

extern "C" fn init(_: *mut Param, _: u64) -> c_int {
    0
}

extern "C" fn get_cap_set(_: u32, _: *mut u32, _: *mut u32) {}

extern "C" fn fill_caps(_: u32, _: u32, _: *mut c_void) {}

extern "C" fn transfer_read_iov(_: u32, _: u32, _: u32, _: u32, _: u32, _: *mut Box3, _: u64, _: *mut Iov, _: c_int) -> c_int {
    0
}

extern "C" fn transfer_write_iov(_: u32, _: u32, _: c_int, _: u32, _: u32, _: *mut Box3, _: u64, _: *mut Iov, _: u32) -> c_int {
    0
}

extern "C" fn resource_unmap(_: u32) -> c_int {
    0
}

extern "C" fn resource_map_info(_: u32, _: *mut u32) -> c_int {
    0
}

extern "C" fn export_blob(_: u32, _: *mut Handle) -> c_int {
    EINVAL
}

extern "C" fn create_fence(_: *const Fence) -> c_int {
    0
}

extern "C" fn nothing() -> c_int {
    0
}

extern "C" fn no_file(_: *const c_char) -> c_int {
    EINVAL
}
