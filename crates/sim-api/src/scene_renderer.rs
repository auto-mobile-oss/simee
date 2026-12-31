//! The renderer seam of `scene_record` and `scene_render` (#3888). The process that has a GPU
//! registers a [`SceneRenderer`] ([`register_renderer`], once per process, as `scene::on_change`
//! is); `renderer: auto|gpu|software` picks one for a call (`sim_core::renderer` decides) and the
//! answer says which ran. The take's clock, poses, encoders, PNG and ProRes writers, progress and
//! `stop` stay in `scene_record`: a renderer only draws one frame at a time, in order. Software is
//! the other implementation, and it isn't behind this trait (it keeps its parallel batches).
//!
//! No wgpu here: the desktop implements the traits. A `gpu` call in a process with no renderer
//! (the CLI, `simee serve`, `simee mcp`) goes to the desktop's socket when it answers `identity`
//! as [`DESKTOP_APP`], with its output paths made absolute (`hand_off`); `auto` never crosses
//! processes, because the two keep different scenes.

use std::path::Path;
use std::sync::{Arc, OnceLock};

use serde_json::{Value, json};
use sim_body::scene::describe::Ask;
use sim_body::scene::record::Pose;
use sim_core::frame::Frame16;

use crate::forward::DESKTOP_APP;
use crate::scene_fold::Shown;

/// What a take asks of a renderer when it opens one.
pub struct TakeSpec {
    /// The device, its finish, the scene's camera and turn at the start, and the output size.
    pub ask: Ask,
    pub device: String,
    /// The device's saved environment, as the `environment` method reads it, at the take's start.
    pub environment: Value,
}

/// Why a frame wasn't drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderError {
    /// The GPU device went away: the take fails, since another renderer would change the
    /// picture partway through the video.
    DeviceLost(String),
    Failed(String),
}

impl std::fmt::Display for RenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RenderError::DeviceLost(m) => {
                write!(f, "the GPU device was lost ({m}); the take failed rather than finish in another renderer")
            }
            RenderError::Failed(m) => f.write_str(m),
        }
    }
}

/// A GPU renderer one process registers.
pub trait SceneRenderer: Send + Sync {
    /// Whether it can draw a take now; the error says why not (no adapter, device lost).
    fn ready(&self) -> Result<(), String>;
    /// Opens a take of the device.
    fn open(&self, spec: &TakeSpec) -> Result<Box<dyn GpuTake>, String>;
}

/// One take being drawn, a frame at a time and in order.
pub trait GpuTake: Send {
    /// A step the take's script calls at its time besides `scene_set` (`environment`, `device_finish`),
    /// for this take's device: drawn from the next frame on.
    fn change(&mut self, method: &str, params: &Value) -> Result<(), String>;
    /// The picture at `secs` of the take: the pose, and what the screen shows, or both screens of a
    /// recorded fold ([`Shown::glasses`]).
    fn frame(&mut self, pose: &Pose, secs: f64, shown: &Shown) -> Result<Frame16, RenderError>;
}

static REGISTERED: OnceLock<Arc<dyn SceneRenderer>> = OnceLock::new();

/// Registers the process's GPU renderer (once; a later one is ignored).
pub fn register_renderer(renderer: impl SceneRenderer + 'static) {
    let _ = REGISTERED.set(Arc::new(renderer));
}

#[cfg(test)]
pub(crate) static TEST_RENDERER: std::sync::Mutex<Option<Arc<dyn SceneRenderer>>> = std::sync::Mutex::new(None);

/// The registered renderer.
pub(crate) fn current() -> Option<Arc<dyn SceneRenderer>> {
    #[cfg(test)]
    if let Some(r) = TEST_RENDERER.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone() {
        return Some(r);
    }
    REGISTERED.get().cloned()
}

/// What this process has, as `sim_core::renderer::choose` takes it.
pub(crate) fn have() -> sim_core::renderer::Have {
    use sim_core::renderer::Have;
    match current() {
        None => Have::None,
        Some(r) => r.ready().map_or_else(Have::NotReady, |()| Have::Ready),
    }
}

/// `p` with the paths it names (`output.path`, `output.frames_dir`, `path`) made absolute, since
/// the desktop's working directory isn't the caller's.
fn absolute(p: &Value) -> Result<Value, String> {
    fn fix(v: &mut Value, key: &str, what: &str) -> Result<(), String> {
        if let Some(Value::String(s)) = v.get_mut(key) {
            let abs = std::path::absolute(Path::new(s.as_str())).map_err(|e| format!("`{what}` {s}: {e}"))?;
            *s = abs.to_string_lossy().into_owned();
        }
        Ok(())
    }
    let mut p = p.clone();
    fix(&mut p, "path", "path")?;
    if let Some(o) = p.get_mut("output") {
        fix(o, "path", "output.path")?;
        fix(o, "frames_dir", "output.frames_dir")?;
    }
    Ok(p)
}

fn refusal(why: &str) -> String {
    format!("`renderer` \"gpu\" needs the simee desktop's GPU and this process has none ({why}): open the desktop, or use \"software\"")
}

/// Sends `method` to the desktop's process through `call` (its connection), once it names itself
/// [`DESKTOP_APP`] in `identity`.
pub(crate) fn hand_off_through(
    call: &mut dyn FnMut(&str, &Value) -> Result<Value, String>,
    method: &str,
    p: &Value,
) -> Result<Value, String> {
    let identity = call("identity", &Value::Null).map_err(|e| refusal(&e))?;
    if identity["app"] != json!(DESKTOP_APP) {
        return Err(refusal("the process on the desktop's socket isn't the desktop window"));
    }
    let mut answer = call(method, &absolute(p)?)?;
    answer["handed_off"] = json!("desktop");
    Ok(answer)
}

/// A `gpu` call this process can't draw: the desktop's, when it answers.
pub(crate) fn hand_off(method: &str, p: &Value) -> Result<Value, String> {
    if crate::forward::is_desktop() {
        return Err("`renderer` \"gpu\": the desktop window has no GPU renderer registered".into());
    }
    // A test never reaches a desktop that happens to be running.
    #[cfg(test)]
    let socket = std::env::temp_dir().join("simee-test-no-desktop").join("desktop.sock");
    #[cfg(not(test))]
    let socket = crate::desktop_socket();
    if crate::forward::serves_on(&socket) {
        return Err(refusal("this process serves the desktop's socket"));
    }
    let mut client = crate::Client::handshake_peer(&socket, crate::HANDSHAKE_TIMEOUT).map_err(|e| refusal(&e))?;
    hand_off_through(&mut |m, params| client.call(m, params), method, p)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A peer that answers `identity` as `app` and `method` with what it was sent.
    fn peer<'a>(app: Value, sent: &'a mut Vec<(String, Value)>) -> impl FnMut(&str, &Value) -> Result<Value, String> + 'a {
        move |method, params| {
            sent.push((method.to_owned(), params.clone()));
            match method {
                "identity" => Ok(json!({"app": app})),
                _ => Ok(json!({"state": "finished"})),
            }
        }
    }

    #[test]
    fn the_desktop_is_sent_the_call_with_absolute_paths() {
        let mut sent = Vec::new();
        let p = json!({"device": "p", "output": {"path": "out/take.mp4", "frames_dir": "frames", "renderer": "gpu"}, "path": "one.png"});
        let answer = hand_off_through(&mut peer(json!(DESKTOP_APP), &mut sent), "scene_record", &p).expect("handed off");
        assert_eq!((answer["state"].as_str(), answer["handed_off"].as_str()), (Some("finished"), Some("desktop")));
        assert_eq!(sent[0].0, "identity");
        let (method, params) = &sent[1];
        assert_eq!(method, "scene_record");
        let abs = |p: &str| json!(std::path::absolute(p).expect("absolute").to_string_lossy());
        assert_eq!(params["output"]["path"], abs("out/take.mp4"));
        assert_eq!(params["output"]["frames_dir"], abs("frames"));
        assert_eq!(params["path"], abs("one.png"));
        assert_eq!(params["output"]["renderer"], "gpu");
        assert_eq!(params["device"], "p");
    }

    #[test]
    fn another_program_on_the_desktops_socket_or_a_dead_one_is_a_refusal_naming_the_desktop() {
        for app in [Value::Null, json!("simee-other")] {
            let mut sent = Vec::new();
            let e = hand_off_through(&mut peer(app, &mut sent), "scene_record", &json!({})).expect_err("not the desktop");
            assert!(e.contains("open the desktop") && e.contains("isn't the desktop window"), "{e}");
            assert_eq!(sent.len(), 1, "nothing but identity was sent");
        }
        let e = hand_off_through(&mut |_, _| Err("no server".into()), "scene_render", &json!({})).expect_err("no answer");
        assert!(e.contains("open the desktop") && e.contains("no server"), "{e}");
    }

    #[test]
    fn a_failure_of_the_desktops_own_call_is_its_answer() {
        let mut call = |m: &str, _: &Value| if m == "identity" { Ok(json!({"app": DESKTOP_APP})) } else { Err("device lost".to_owned()) };
        assert_eq!(hand_off_through(&mut call, "scene_record", &json!({})), Err("device lost".into()));
    }
}
