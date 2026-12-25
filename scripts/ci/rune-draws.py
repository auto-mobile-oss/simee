# Scratch (#5227): makes the Rune checkout given name every pipeline it draws with, and draw only with those in RUNE_ONLY.
import sys, pathlib
g = pathlib.Path(sys.argv[1]) / "crates/rune-gpu/src/dx12"
def ed(p, prs):
    s = (g / p).read_text(encoding="utf-8")
    for a, b, n in prs:
        assert s.count(a) == n, (p, a, s.count(a))
        s = s.replace(a, b)
    (g / p).write_text(s, encoding="utf-8")
(g / "dbg5227.rs").write_text('''
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
static NAMES: Mutex<Option<HashMap<usize, (String, bool)>>> = Mutex::new(None);
static CUR: AtomicUsize = AtomicUsize::new(0);
pub(crate) fn created(key: usize, label: Option<&str>, entry: Option<&str>, ps: Option<&[u8]>) {
    let ps: &[u8] = ps.unwrap_or(&[]);
    let hash = ps.iter().fold(0x811c_9dc5u32, |h, b| (h ^ u32::from(*b)).wrapping_mul(0x0100_0193));
    let name = format!("{hash:08x} {} bytes, {}, {}", ps.len(), entry.unwrap_or("-"), label.unwrap_or("-"));
    if let Ok(dir) = std::env::var("RUNE_DBG_DIR") {
        let _ = std::fs::write(std::path::Path::new(&dir).join(format!("{hash:08x}.dxbc")), ps);
    }
    NAMES.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, (name, false));
}
pub(crate) fn set(key: usize) {
    CUR.store(key, Ordering::Relaxed);
}
pub(crate) fn skip() -> bool {
    let mut names = NAMES.lock().unwrap();
    let Some((name, seen)) = names.as_mut().and_then(|n| n.get_mut(&CUR.load(Ordering::Relaxed))) else { return false };
    if !*seen {
        *seen = true;
        eprintln!("DRAWN {name}");
    }
    std::env::var("RUNE_ONLY").is_ok_and(|only| !only.is_empty() && !only.split(',').any(|h| name.starts_with(h)))
}
''', encoding="utf-8")
m = (g / "mod.rs").read_text(encoding="utf-8")
i = m.index("mod command;")
i = m.rindex("\n", 0, i) + 1
(g / "mod.rs").write_text(m[:i] + "pub(crate) mod dbg5227;\n" + m[i:], encoding="utf-8")
ed("pipeline/pso.rs", [('''        set_debug_name(&raw, desc.label);

        // `vs_bytes` and `fs_bytes` drop immediately here — zero retained shader IR!
        Ok(Self {
            raw,
            layout: Arc::new(desc.layout.clone()),
''', '''        set_debug_name(&raw, desc.label);
        let layout = Arc::new(desc.layout.clone());
        crate::dx12::dbg5227::created(
            Arc::as_ptr(&layout) as usize,
            desc.label,
            desc.fragment.as_ref().map(|f| f.entry_point),
            fs_bytes.as_deref(),
        );
        Ok(Self {
            raw,
            layout,
''', 1)])
ed("command/pass.rs", [
    ("        self.encoder.graphics_state.set_pipeline(pipeline);\n", "        crate::dx12::dbg5227::set(std::sync::Arc::as_ptr(&pipeline.layout) as usize);\n        self.encoder.graphics_state.set_pipeline(pipeline);\n", 1),
    ("    pub fn draw(&mut self, vertices: Range<u32>, instances: Range<u32>) {\n", "    pub fn draw(&mut self, vertices: Range<u32>, instances: Range<u32>) {\n        if crate::dx12::dbg5227::skip() { return; }\n", 1),
    ("    pub fn draw_indexed(&mut self, indices: Range<u32>, base_vertex: i32, instances: Range<u32>) {\n", "    pub fn draw_indexed(&mut self, indices: Range<u32>, base_vertex: i32, instances: Range<u32>) {\n        if crate::dx12::dbg5227::skip() { return; }\n", 1),
    ("        validate_indirect_range(buffer, offset, CommandSignatures::DRAW_STRIDE)?;\n", "        if crate::dx12::dbg5227::skip() { return Ok(()); }\n        validate_indirect_range(buffer, offset, CommandSignatures::DRAW_STRIDE)?;\n", 1),
    ("        validate_indirect_range(buffer, offset, CommandSignatures::DRAW_INDEXED_STRIDE)?;\n", "        if crate::dx12::dbg5227::skip() { return Ok(()); }\n        validate_indirect_range(buffer, offset, CommandSignatures::DRAW_INDEXED_STRIDE)?;\n", 1),
])
print("patched", g)
