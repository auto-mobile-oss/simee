//! What decodes video for an app on host ART (`host_app`, #5702): this program again, as a process of its own that is
//! confined as the app is (`emu_hostart::codecs`). Only a front end that answers [`COMMAND`] can offer it, and says so
//! with [`offer`]; from any other, an app finds no video decoder.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

/// The program's only argument when it is to decode.
pub const COMMAND: &str = "__decode-video";

static OFFERED: AtomicBool = AtomicBool::new(false);

/// This program answers [`COMMAND`] with [`serve`].
pub fn offer() {
    OFFERED.store(true, Ordering::Relaxed);
}

/// Decodes what comes in on the standard input until it ends.
pub fn serve() -> std::io::Result<()> {
    #[cfg(unix)]
    return sim_camera::codec::serve(&mut std::io::stdin().lock(), &mut std::io::BufWriter::new(std::io::stdout().lock()));
    #[cfg(not(unix))]
    Err(std::io::ErrorKind::Unsupported.into())
}

/// This program, when it decodes.
pub(crate) fn program() -> Option<PathBuf> {
    OFFERED.load(Ordering::Relaxed).then(|| std::env::current_exe().ok()?.canonicalize().ok()).flatten()
}

/// The formats this build decodes.
pub(crate) const FORMATS: &[&str] = {
    #[cfg(unix)]
    {
        sim_camera::codec::FORMATS
    }
    #[cfg(not(unix))]
    {
        &[]
    }
};
