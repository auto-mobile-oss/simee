//! For `simee-api`'s tests: recorders of a test's own that the calls its thread dispatches are recorded in.

use super::*;

/// Recorders on a test's directory and encoder, which [`events::begin`] and [`events::end`] use on
/// this thread, instead of the process's, until this is dropped.
pub struct Recording(Arc<Recorders>);

impl Recording {
    /// Recorders writing under `root`, encoding with `media`, whose every device is `target`.
    pub fn new(host: &'static dyn Host, root: std::path::PathBuf, media: Arc<dyn Media>, target: Target) -> Recording {
        let lookup = Arc::new(move |_: &Value, _: bool| Ok(target.clone()));
        let clock = Arc::new(stream::SystemClock);
        let recorders = Recorders::with_limits(host, root, clock, media, Arc::new(Hubs::new()), lookup, Ok(Limits::default()));
        events::REGISTRY.with(|r| *r.borrow_mut() = Some(recorders.clone()));
        Recording(recorders)
    }

    /// Runs one record method on them.
    pub fn call(&self, method: &str, p: &Value) -> Result<Value, String> {
        let lookup = self.0.lookup.clone();
        self.0.call(method, p, &mut |p, screen| lookup(p, screen))
    }

    /// A recording's directory and manifest, as [`open_recording`] gives them.
    pub fn open(&self, id: &str) -> Result<(std::path::PathBuf, sim_recording::recording::Manifest), String> {
        self.0.open(id)
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        events::REGISTRY.with(|r| *r.borrow_mut() = None);
    }
}
