//! What JavaScript calls. Times are nanoseconds from the recording's start, as numbers: exact for the first
//! 104 days. What is asked for each frame is a number or a typed array of its own, which may be sent to
//! another thread; the rest is JSON text.
//!
//! What fails throws an `Error` named `RecordingError` with a `code` (`missing`, `format`, `version`, `limit` or
//! `changed`), a `file` (its path in the recording, or null) and a `message`.
//!
//! Text in an answer may be the recording's: a page shows it as text, never as HTML.

use js_sys::{Reflect, Uint8Array};
use sim_recording::untrusted::{Error, MAX_MANIFEST_BYTES, MAX_TRACK_BYTES};
use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen::{JsCast, JsValue};

use crate::fault::{Fault, within};
use crate::{ns, place, recording, timeline, video};

type Result<T> = std::result::Result<T, JsValue>;

fn thrown(fault: Fault) -> JsValue {
    let error = js_sys::Error::new(&fault.reason);
    error.set_name("RecordingError");
    // Setting a property of a new plain error can't fail.
    let _ = Reflect::set(&error, &"code".into(), &fault.kind.into());
    let _ = Reflect::set(&error, &"file".into(), &fault.file.map_or(JsValue::NULL, JsValue::from));
    error.unchecked_into()
}

/// A copy of `bytes`, of which there may be `max`: measured first, as running out of memory stops the module.
fn copied(bytes: &Uint8Array, max: usize, file: &str) -> Result<Vec<u8>> {
    within(bytes.length().into(), max, file).map_err(thrown)?;
    Ok(bytes.to_vec())
}

/// Where in `file` bytes start.
fn at(start: f64, file: &str) -> Result<u64> {
    place(start).ok_or_else(|| thrown(Fault::new(&Error::Format(format!("{file}: bytes can't start at {start}")), file)))
}

/// Numbers, or undefined for none.
fn some(numbers: Vec<f64>) -> Option<Vec<f64>> {
    (!numbers.is_empty()).then_some(numbers)
}

/// The version of this module, which the package's JavaScript compares with its own.
#[wasm_bindgen]
#[must_use]
pub fn version() -> String {
    crate::version()
}

/// `{roles, displays, postures, screens, metrics}`: what the numbers in a drawing and in `Recording.stateAt` stand
/// for, each a list by number. A role is `{role, track?, client?, tone?, metric?}`; `client` is a number of `Recording.lanes`, whose
/// `color` that lane's dots and bars of the tone `plain` have.
#[wasm_bindgen]
#[must_use]
pub fn names() -> String {
    crate::names()
}

/// A time as the player writes it: `m:ss.cc`.
#[wasm_bindgen]
#[must_use]
pub fn clock(t_ns: f64) -> String {
    sim_recording::playback::clock(ns(t_ns))
}

/// A recording without its video: its rows, how the device was held, and the playhead.
///
/// Fetch the files that `files` names, each from byte `have` on, and give the bytes to `feed`, in as many pieces as
/// they come in; then `end` for each file that is there, and `finish`. While the recording is made, fetch the manifest
/// again now and then, give it to `update`, and do the same again. `finish` then reads all rows again, about a second for
/// a million of them, on the thread it is called on.
///
/// All recordings of a page share 1280 MiB, their files' bytes and 256 for each row: what is more throws `limit`. `free`
/// one that isn't shown any more.
#[wasm_bindgen]
pub struct Recording(recording::Recording);

#[wasm_bindgen]
impl Recording {
    /// `manifest` is the bytes of `manifest.json`.
    #[wasm_bindgen(constructor)]
    pub fn new(manifest: &Uint8Array) -> Result<Recording> {
        let bytes = copied(manifest, MAX_MANIFEST_BYTES, "manifest.json")?;
        recording::Recording::new(&bytes).map(Recording).map_err(thrown)
    }

    /// Takes the manifest as it is now. What is shown stays as it is until `finish`.
    pub fn update(&mut self, manifest: &Uint8Array) -> Result<()> {
        let bytes = copied(manifest, MAX_MANIFEST_BYTES, "manifest.json")?;
        self.0.update(&bytes).map_err(thrown)
    }

    /// `{id, label, device, deviceId, platform, subPlatform, formFactor, runtime, state, live, durationNs, screen: {width,
    /// height, scale}, displays: [{name, width, height}], video: {state, width, height, pictures: [{tNs, display, width, height, rect: [x, y,
    /// width, height]}]}, warnings}`; what isn't known is null.
    pub fn info(&self) -> String {
        self.0.info()
    }

    /// `[{path, count, have, skipped, problem: {code, message}}]`: the files to fetch, each from byte `have` on. A file's
    /// place in the list is its number. `skipped` counts its lines that aren't rows; `problem` is why none is shown.
    pub fn files(&self) -> String {
        self.0.files()
    }

    /// The bytes of file `file` from byte `start` on. After an `update`, a file that comes from 0 takes the place of what
    /// there was of it, once it has ended.
    pub fn feed(&mut self, file: usize, start: f64, bytes: &Uint8Array) -> Result<()> {
        let path = self.0.room(file, bytes.length() as usize).map_err(thrown)?;
        let (start, bytes) = (at(start, path)?, copied(bytes, MAX_TRACK_BYTES, path)?);
        self.0.feed(file, start, &bytes).map_err(thrown)
    }

    /// File `file` has come whole. After an `update`, one that doesn't end keeps the rows it had.
    pub fn end(&mut self, file: usize) -> Result<()> {
        self.0.end(file).map_err(thrown)
    }

    /// Shows the rows of what came. It throws the first error when a file couldn't be read, and shows the others' rows all
    /// the same.
    pub fn finish(&mut self) -> Result<()> {
        self.0.finish().map_err(thrown)
    }

    /// The video goes on to `tNs`, which may be past what the manifest says.
    pub fn reach(&mut self, #[wasm_bindgen(js_name = tNs)] t_ns: f64) {
        self.0.reach(ns(t_ns));
    }

    /// `[{name, label, color, client, count}]`: every lane of rows, `state` and the clients' own (`client:<name>`) too. Those
    /// have a `client`, the number that `names`' roles call them by, and `color` as `#rrggbb` when the track has one; both are
    /// null for the others.
    pub fn lanes(&self) -> String {
        self.0.lanes()
    }

    pub fn count(&self, lane: &str) -> Result<usize> {
        self.0.count(lane).map_err(thrown)
    }

    pub fn time(&self, lane: &str, row: usize) -> Result<Option<f64>> {
        Ok(self.0.time(lane, row).map_err(thrown)?.map(|t| t as f64))
    }

    /// The last row at or before a time.
    #[wasm_bindgen(js_name = rowAt)]
    pub fn row_at(&self, lane: &str, #[wasm_bindgen(js_name = tNs)] t_ns: f64) -> Result<Option<usize>> {
        self.0.row_at(lane, ns(t_ns)).map_err(thrown)
    }

    /// The row nearest to a time.
    pub fn nearest(&self, lane: &str, #[wasm_bindgen(js_name = tNs)] t_ns: f64) -> Result<Option<usize>> {
        self.0.nearest(lane, ns(t_ns)).map_err(thrown)
    }

    /// `{tNs, endNs, summary, row}`: one row, `row` as its file has it; a client's with its secrets masked.
    pub fn row(&self, lane: &str, row: usize) -> Result<Option<String>> {
        self.0.row(lane, row).map_err(thrown)
    }

    /// `[since, angle, moving, display, posture, rotation, screen, unknown]` at a time: NaN for what isn't known, flags as
    /// 0 and 1, `display`, `posture` and `screen` as numbers of `names`. Undefined when the recording doesn't say.
    #[wasm_bindgen(js_name = stateAt)]
    pub fn state_at(&self, #[wasm_bindgen(js_name = tNs)] t_ns: f64) -> Option<Vec<f64>> {
        some(self.0.state_at(ns(t_ns)))
    }

    /// Which of `info`'s pictures the frame at a time shows; undefined when the whole frame is the picture.
    #[wasm_bindgen(js_name = pictureAt)]
    pub fn picture_at(&self, #[wasm_bindgen(js_name = frameTNs)] frame_t_ns: f64) -> Option<usize> {
        self.0.picture_at(ns(frame_t_ns))
    }

    /// The time whose frame a display's glass has at `tNs`: that time while it is the one in use, else the last one before
    /// the picture left it. Undefined when it hasn't shown any.
    #[wasm_bindgen(js_name = glassAt)]
    pub fn glass_at(&self, display: &str, #[wasm_bindgen(js_name = tNs)] t_ns: f64) -> Option<f64> {
        self.0.glass_at(display, ns(t_ns)).map(|t| t as f64)
    }

    /// The touches to draw on the picture at a time, one after another: `[u, v, ru, rv, alpha, n]`, a ring's middle and its two
    /// radii as shares of the picture's width and height, how opaque it is, and `n` points of a swipe's trail, `u` and `v`
    /// each, from where it began. Undefined for none.
    pub fn touches(&self, #[wasm_bindgen(js_name = tNs)] t_ns: f64) -> Option<Vec<f64>> {
        some(self.0.touches(ns(t_ns)))
    }

    // ----- the playhead

    #[wasm_bindgen(getter, js_name = tNs)]
    pub fn t_ns(&self) -> f64 {
        self.0.cursor().t_ns as f64
    }

    #[wasm_bindgen(getter, js_name = durationNs)]
    pub fn duration_ns(&self) -> f64 {
        self.0.cursor().duration_ns() as f64
    }

    #[wasm_bindgen(getter)]
    pub fn playing(&self) -> bool {
        self.0.cursor().playing
    }

    #[wasm_bindgen(getter)]
    pub fn rate(&self) -> f64 {
        self.0.cursor().speed
    }

    #[wasm_bindgen(setter)]
    pub fn set_rate(&mut self, rate: f64) {
        self.0.set_rate(rate);
    }

    /// Whether the selected range plays over and over.
    #[wasm_bindgen(getter)]
    pub fn looping(&self) -> bool {
        self.0.cursor().loop_range
    }

    pub fn play(&mut self) {
        self.0.play();
    }

    pub fn pause(&mut self) {
        self.0.pause();
    }

    pub fn seek(&mut self, #[wasm_bindgen(js_name = tNs)] t_ns: f64) {
        self.0.seek(ns(t_ns));
    }

    /// Moves the playhead by a time of the clock on the wall while it plays; whether it moved.
    pub fn advance(&mut self, #[wasm_bindgen(js_name = wallNs)] wall_ns: f64) -> bool {
        self.0.advance(ns(wall_ns))
    }

    /// `[start, end]` of the selected range.
    pub fn range(&self) -> Option<Vec<f64>> {
        some(self.0.range())
    }

    /// Selects a range; one without length clears it.
    #[wasm_bindgen(js_name = selectRange)]
    pub fn select_range(&mut self, a: f64, b: f64) {
        self.0.select_range(ns(a), ns(b));
    }

    /// Does what a key asks of the playhead, by its DOM name: 0 it isn't the player's, 1 done, 2 and 3 it asks for the
    /// frame before and after.
    pub fn press(&mut self, key: &str, shift: bool) -> u8 {
        self.0.press(key, shift) as u8
    }

    /// `{lane, row}`: the row that a key stepped to, for `row` and `Timeline.placeOf`; of several at one time the one that
    /// it is. Undefined once the playhead has moved otherwise.
    pub fn chosen(&self) -> Option<String> {
        self.0.chosen()
    }
}

/// Where the encoded frames of a recording's video are. The page fetches and decodes them.
///
/// A question that is answered with undefined may need more bytes: feed what `need` names and ask again. When `need` is
/// empty there is no such frame. A frame is `[chunk, frame, tNs, keyframe, offset, length, config]`, its bytes `length` from
/// `offset` on in `file(chunk)`.
#[wasm_bindgen]
pub struct Video(video::Video);

#[wasm_bindgen]
impl Video {
    /// The video in the form that the manifest names, or in `form`: `webm` or `segments`.
    #[wasm_bindgen(constructor)]
    pub fn new(recording: &Recording, form: Option<String>) -> Result<Video> {
        video::Video::new(&recording.0, form.as_deref()).map(Video).map_err(thrown)
    }

    /// Where the frames of its sound are, by the same questions; each is a keyframe. Undefined when it has none. A frame of
    /// PCM is a whole file: 16 bits a sample, interleaved.
    pub fn sound(recording: &Recording) -> Result<Option<Video>> {
        Ok(video::Video::sound(&recording.0).map_err(thrown)?.map(Video))
    }

    #[wasm_bindgen(getter)]
    pub fn form(&self) -> String {
        self.0.form().to_owned()
    }

    /// Whether frames can be asked for; when not, feed what `need` names and call it again.
    pub fn open(&mut self) -> Result<bool> {
        self.0.open().map_err(thrown)
    }

    /// `[{file, start, end}]`: what the last question needs. `end` is exclusive and may be past the file's; null is all of it.
    pub fn need(&self) -> String {
        self.0.need()
    }

    /// The same, for what there is more of while the recording is made. Frames that were found keep their numbers.
    #[wasm_bindgen(js_name = needMore)]
    pub fn need_more(&self) -> String {
        self.0.need_more()
    }

    /// The bytes that a need asked for, from `start` on; `total` is the file's length. From a host that sends the whole
    /// file whatever is asked, give the part.
    pub fn feed(&mut self, file: &str, start: f64, bytes: &Uint8Array, total: f64) -> Result<()> {
        let bytes = copied(bytes, video::MAX_PIECE_BYTES, file)?;
        self.0.feed(file, at(start, file)?, &bytes, at(total, file)?).map_err(thrown)
    }

    /// The frame on screen at a time.
    #[wasm_bindgen(js_name = frameAt)]
    pub fn frame_at(&mut self, #[wasm_bindgen(js_name = tNs)] t_ns: f64) -> Option<Vec<f64>> {
        some(self.0.frame_at(ns(t_ns)))
    }

    /// The keyframe that decoding a frame starts from.
    #[wasm_bindgen(js_name = keyframeOf)]
    pub fn keyframe_of(&mut self, chunk: usize, frame: usize) -> Option<Vec<f64>> {
        some(self.0.keyframe_of(chunk, frame))
    }

    /// The frame after one.
    pub fn next(&mut self, chunk: usize, frame: usize) -> Option<Vec<f64>> {
        some(self.0.next(chunk, frame))
    }

    pub fn file(&self, chunk: usize) -> Option<String> {
        self.0.file(chunk)
    }

    /// `{codec, width, height}` for a decoder; for sound `{codec, sampleRate, channels, delayNs}`, which is played `delayNs`
    /// earlier than its frames' times.
    pub fn config(&self, config: usize) -> Option<String> {
        self.0.config(config)
    }

    /// The decoder's `description`: H.264's `avcC`, Opus's `OpusHead`, and undefined for VP9 and PCM.
    pub fn description(&self, config: usize) -> Option<Vec<u8>> {
        self.0.description(config).filter(|d| !d.is_empty()).map(<[u8]>::to_vec)
    }
}

/// A recording's timeline: the span on screen, what to paint and what is under the pointer. Places are in points (CSS
/// pixels) from the ruler's top left.
///
/// A drawing is one array of numbers, eight to a shape in painting order: `[0, role, x, y, width, height, –, –]` a rectangle,
/// `[1, role, x1, y1, x2, y2, width, –]` a line with square ends, `[2, …]` the same with round ends (a dot where both are one
/// place), `[3, role, n, –, –, –, width, –]` a line through the `n` points that follow it, two numbers each, and `[4, role, x, y,
/// width, height, –, i]` line `i` of `texts`, cut to its box. `names` says what a role is.
#[wasm_bindgen]
pub struct Timeline(timeline::Timeline);

#[wasm_bindgen]
impl Timeline {
    /// All of the recording across `width` points.
    #[wasm_bindgen(constructor)]
    pub fn new(recording: &Recording, width: f32) -> Timeline {
        Timeline(timeline::Timeline::new(&recording.0, width))
    }

    /// Sizes in points, as JSON: `{ruler, tick, labelRoom, gap, dot, dotMany, bar, inset, names}`, each optional.
    #[wasm_bindgen(js_name = setTheme)]
    pub fn set_theme(&mut self, sizes: &str) -> Result<()> {
        self.0.set_theme(sizes).map_err(thrown)
    }

    /// The lanes not to show, by name; the ones hidden before are shown again. A client's (`client:<name>`) stays hidden when
    /// its track comes later.
    pub fn hide(&mut self, lanes: Vec<String>) -> Result<()> {
        self.0.hide(&lanes).map_err(thrown)
    }

    /// `[{name, label, y, height}]`: the lanes that are shown.
    pub fn lanes(&self, recording: &Recording) -> String {
        self.0.lanes(&recording.0)
    }

    pub fn height(&self, recording: &Recording) -> f32 {
        self.0.height(&recording.0)
    }

    /// Takes the recording's length once it has grown.
    pub fn resize(&mut self, recording: &Recording) {
        self.0.resize(&recording.0);
    }

    #[wasm_bindgen(js_name = setWidth)]
    pub fn set_width(&mut self, width: f32) {
        self.0.view_mut().set_width(width);
    }

    /// The first time on screen.
    #[wasm_bindgen(getter, js_name = startNs)]
    pub fn start_ns(&self) -> f64 {
        self.0.view().t0() as f64
    }

    #[wasm_bindgen(getter, js_name = endNs)]
    pub fn end_ns(&self) -> f64 {
        self.0.view().t1() as f64
    }

    /// Whether all of the recording is on screen.
    #[wasm_bindgen(getter)]
    pub fn whole(&self) -> bool {
        self.0.view().is_whole()
    }

    #[wasm_bindgen(js_name = xOf)]
    pub fn x_of(&self, #[wasm_bindgen(js_name = tNs)] t_ns: f64) -> f32 {
        self.0.view().x_of(ns(t_ns))
    }

    #[wasm_bindgen(js_name = tAt)]
    pub fn t_at(&self, x: f32) -> f64 {
        self.0.view().t_at(x) as f64
    }

    /// A wheel event at `x`: `dy` zooms, `dx` pans; whether the view moved.
    pub fn wheel(&mut self, dx: f32, dy: f32, x: f32) -> bool {
        self.0.view_mut().wheel(dx, dy, x)
    }

    /// Zooms by `factor`, over 1 in, about `x`.
    pub fn zoom(&mut self, factor: f64, x: f32) {
        self.0.view_mut().zoom(factor, x);
    }

    /// Back to the whole recording.
    pub fn fit(&mut self) {
        self.0.view_mut().fit();
    }

    /// Shows a range, and no more than it.
    pub fn show(&mut self, a: f64, b: f64) {
        self.0.view_mut().show_range(ns(a), ns(b));
    }

    /// Brings a time on screen; whether the view moved.
    pub fn reveal(&mut self, #[wasm_bindgen(js_name = tNs)] t_ns: f64) -> bool {
        self.0.reveal(ns(t_ns))
    }

    /// What a press from `fromX` now at `x` does: one time to seek to, or the two of a range to select. On the ruler
    /// (`scrub`) it always seeks.
    pub fn press(&self, #[wasm_bindgen(js_name = fromX)] from_x: f32, x: f32, scrub: bool) -> Vec<f64> {
        self.0.press(from_x, x, scrub)
    }

    /// Draws what lies still: draw it again when the view, the lanes or the rows change.
    pub fn draw(&mut self, recording: &Recording) -> Vec<f32> {
        self.0.draw(&recording.0)
    }

    /// The texts of the last `draw`, a line each.
    pub fn texts(&self) -> String {
        self.0.texts().to_owned()
    }

    /// Draws what moves over it: the selected range, the line under the pointer and the playhead.
    #[wasm_bindgen(js_name = drawOver)]
    pub fn draw_over(&mut self, recording: &Recording, pointer: Option<f32>) -> Vec<f32> {
        self.0.draw_over(&recording.0, pointer)
    }

    /// `[x0, x1, y, height]`: where a row is drawn, from its start to its end (outside `0..width` when its time is off
    /// screen) and the part of its lane that it has. Undefined when it isn't: its lane is hidden or none of the timeline's,
    /// or there is no such row.
    #[wasm_bindgen(js_name = placeOf)]
    pub fn place_of(&self, recording: &Recording, lane: &str, row: usize) -> Result<Option<Vec<f32>>> {
        self.0.place_of(&recording.0, lane, row).map(|p| (!p.is_empty()).then_some(p)).map_err(thrown)
    }

    /// `{lane, tNs, text, row}`: what is at a point; undefined outside the lanes. `row` is a number for `Recording.row`, or null.
    pub fn hit(&self, recording: &Recording, x: f32, y: f32) -> Option<String> {
        self.0.hit(&recording.0, x, y)
    }
}
