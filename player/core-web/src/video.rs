//! Where the encoded frames of a [`Recording`]'s video, or of its sound, are ([`Demux`]), for a page that fetches and decodes.
//!
//! A question is answered with a frame, or with nothing: then [`Video::need`] says what to fetch and feed
//! before asking again, and when that is empty there is no such frame.

use serde::Serialize;
use sim_recording::demux::{At, Demux, Form, Found, MAX_CHUNK_BYTES, Need};
use sim_recording::recording::VideoState;
use sim_recording::untrusted::Error;

use crate::fault::Fault;
use crate::json;
use crate::recording::Recording;

type Result<T> = std::result::Result<T, Fault>;

/// The most bytes fed at once: the largest chunk, and what is read past its end.
pub const MAX_PIECE_BYTES: usize = MAX_CHUNK_BYTES as usize + 4096;

#[derive(Serialize)]
struct ConfigInfo<'a> {
    codec: &'a str,
    width: u32,
    height: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SoundInfo<'a> {
    codec: &'a str,
    sample_rate: u32,
    channels: u32,
    delay_ns: u64,
}

/// See the module's comment.
#[derive(Debug)]
pub struct Video {
    demux: Demux,
    form: Form,
    need: Vec<Need>,
}

impl Video {
    /// The video of `recording` in the form its manifest names, or in `form`: `webm` or `segments`.
    pub fn new(recording: &Recording, form: Option<&str>) -> Result<Video> {
        let fault = |e: Error| Fault::new(&e, "manifest.json");
        let m = recording.manifest();
        let form = match form {
            Some("webm") => Form::Webm,
            Some("segments") => Form::Segments,
            Some(other) => return Err(Fault::plain(&Error::Missing(format!("a video has no form {other:?}")))),
            None => Form::of(m).unwrap_or(Form::Segments),
        };
        Ok(Video { demux: Demux::new(m, form).map_err(fault)?, form, need: Vec::new() })
    }

    /// The sound of `recording`, `None` when it has none. Its frames are found and fed like the video's, and each is a
    /// keyframe.
    pub fn sound(recording: &Recording) -> Result<Option<Video>> {
        let demux = Demux::sound(recording.manifest()).map_err(|e| Fault::new(&e, "manifest.json"))?;
        let webm = recording.manifest().audio.as_ref().is_some_and(|a| a.state == VideoState::Webm);
        Ok(demux.map(|demux| Video { demux, form: if webm { Form::Webm } else { Form::Segments }, need: Vec::new() }))
    }

    pub fn form(&self) -> &'static str {
        match self.form {
            Form::Webm => "webm",
            Form::Segments => "segments",
        }
    }

    /// Whether the video can be asked for frames. When not, [`Video::need`] has what opening it takes.
    pub fn open(&mut self) -> Result<bool> {
        self.need = self.demux.need_open().map_err(|e| Fault::plain(&e))?;
        Ok(self.need.is_empty())
    }

    /// `[{file, start, end}]`: what the last question still needs. `end` is exclusive and may be past the file's;
    /// null is all of it.
    pub fn need(&self) -> String {
        json(&self.need)
    }

    /// The same for what there is more of a video that is still being recorded: once it is fed, the frames that
    /// were found keep their numbers, and later times have theirs.
    pub fn need_more(&self) -> String {
        json(&self.demux.need_more())
    }

    /// The bytes of `file` from `start` on, as they were needed; `total` is the file's length.
    pub fn feed(&mut self, file: &str, start: u64, bytes: &[u8], total: u64) -> Result<()> {
        self.demux.feed(file, start, bytes, total).map_err(|e| Fault::new(&e, file))
    }

    fn answer(&mut self, found: Found) -> Vec<f64> {
        self.need.clear();
        match found {
            Found::Frame(at) => self.numbers(at),
            Found::Need(need) => {
                self.need = need;
                Vec::new()
            }
            Found::None => Vec::new(),
        }
    }

    /// `[chunk, frame, tNs, keyframe, offset, length, config]`.
    fn numbers(&self, at: At) -> Vec<f64> {
        let Some(f) = self.demux.frame(at) else { return Vec::new() };
        let keyframe = f64::from(u8::from(f.keyframe));
        vec![at.chunk as f64, at.frame as f64, f.t_ns as f64, keyframe, f.offset as f64, f.len as f64, f.config as f64]
    }

    /// The frame on screen at `t_ns`: `[chunk, frame, tNs, keyframe, offset, length, config]`. Its bytes are `length`
    /// from `offset` on in [`Video::file`] of its chunk. Empty when it isn't known yet, or there is none.
    pub fn frame_at(&mut self, t_ns: u64) -> Vec<f64> {
        let found = self.demux.frame_at(t_ns);
        self.answer(found)
    }

    /// The keyframe that decoding a frame starts from.
    pub fn keyframe_of(&mut self, chunk: usize, frame: usize) -> Vec<f64> {
        let found = self.demux.keyframe_of(At { chunk, frame });
        self.answer(found)
    }

    /// The frame after one.
    pub fn next(&mut self, chunk: usize, frame: usize) -> Vec<f64> {
        let found = self.demux.next(At { chunk, frame });
        self.answer(found)
    }

    /// The file a chunk's frames are in.
    pub fn file(&self, chunk: usize) -> Option<String> {
        self.demux.frame(At { chunk, frame: 0 }).map(|f| f.file)
    }

    /// `{codec, width, height}` that a decoder is set up with; for sound `{codec, sampleRate, channels, delayNs}`, which is
    /// played `delayNs` earlier than its frames' times.
    pub fn config(&self, config: usize) -> Option<String> {
        let c = self.demux.config(config)?;
        let codec = &c.codec;
        if c.channels > 0 {
            return Some(json(&SoundInfo { codec, sample_rate: c.sample_rate, channels: c.channels, delay_ns: self.demux.delay_ns() }));
        }
        Some(json(&ConfigInfo { codec, width: c.width, height: c.height }))
    }

    /// The decoder's `description`: H.264's `avcC`, Opus's `OpusHead`; empty for VP9 and PCM, which have none.
    pub fn description(&self, config: usize) -> Option<&[u8]> {
        self.demux.config(config).map(|c| c.description.as_slice())
    }
}

#[cfg(test)]
mod tests;
