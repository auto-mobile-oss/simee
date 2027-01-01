# Desktop window

One window for iOS and Android devices.

![The desktop window with iOS and Android devices](desktop.png)

```bash
cd desktop
cargo run --release                     # SIMEE_DEVICE=<udid|name|serial|booted> preselects a device
cargo run -- --snap shot.png --scene demo   # headless render (add --settle so the tab bar is laid out)
cargo run --release --features tooling -- --snap shot.png --scene demo   # the same, optimized
cargo run -- --list-scenes                  # every scene: one per form factor, each pane, menus, sheets
SIMEE_VIEW=3d cargo run -- --snap shot.png --scene foldable-half   # a scene in the 3D view
```

`scripts/desktop-app.sh` builds the window as `simee.app`, a macOS bundle with simee's icon, so
the Dock and Finder show the mark. It also builds the iOS camera shim (`shims/ios-camera/build.sh`,
which needs Xcode's iOS simulator SDK) into `Contents/MacOS/ios-camera/`, beside the executable,
where the Camera pane finds it as the CLI does (`SIMEE_CAMERA_SHIM` still overrides), and signs the
bundle ad hoc with it inside; a shim that doesn't build fails the bundle. It builds in its own
target directory (`desktop/target/app`, the bundle at `desktop/target/app/release/simee.app`), so
a `--features tooling` build in `desktop/target/release` survives it. The mark in the window ([brand.md](design/brand.md)) is the
activity indicator: it turns beside a running job and on the empty stage while a device boots, and
each device in the list shows its state with it.

The window, the 3D device view included, draws with Rune's native Metal backend, the only one on
macOS: Rune retired wgpu, which `SIMEE_GPU_BACKEND=wgpu` used to choose and which now only logs
that it is gone. What it cost against Metal is in
[benchmarks.md](benchmarks.md#desktop-runes-native-metal-backend-against-wgpu).

## Install the desktop

With a release installed (`brew install kaeawc/tap/simee`, or `scoop install simee` on Windows),
`simee ui` opens the desktop of the same version: the package manager installs it alongside the
CLI. On macOS an app in `/Applications` or `~/Applications` also runs (with a note when its
version differs). With cargo or a tarball and no desktop, the release's build is downloaded once,
after you agree, into simee's state directory ([cli.md](cli.md#desktop)).

## 3D device view

⌘3, or the stage toolbar's cube, switches the screen to a 3D view: the device's body (`sim_body::body`: phones, tablets,
foldables, watches, TVs, car head units and XR headsets and glasses) in perspective, with its live
screen on the screen face. It is drawn with a depth buffer and 4x MSAA. `SIMEE_VIEW=3d` starts the
window with it on. Under live Rust editing (the `hot` feature) there is no compositor, so ⌘3 says it is unavailable there. With the 3D view off, the window is exactly the flat one:
screenshots are byte-identical to the build without it.

The [demos page](https://simee.dev/demos/) shows every body in the 3D view, open, half-open
and folded for the foldables; `scripts/media/demos.sh` renders those figures from headless scenes.

The scene the view draws belongs to the API (#156): `scene_get` and `scene_set` read and move the
camera and each device's turn, and the window follows them. The camera, the body's placement and
the stage layout are `sim_body::scene` (`camera`, `frame`), so `scene_describe` reports the same
projection with no window open, and `scene_render` (`simee scene render <device> out.png`) draws a
software preview of the scene with no window and no GPU. That preview has no environment effects
and is not the window's GPU pixels. A press on the drawn screen is cast through
`sim_body::scene::pick`, as `scene_locate` and `scene_tap` cast a point of the render. See
[api.md](api.md#the-3d-views-scene-scene_get-scene_set-scene_describe-scene_render-scene_tap-scene_play).

### What a body looks like

A body is drawn as the hardware is built (#590). Each row of the body table carries the maker's
published size, display diagonal and density, so the bezel is whatever those leave: 2.65 mm from
the edge of an iPhone 17 Pro to its screen, 3.5 mm on a Pixel 9, of which the band's rounded edge
takes 1.4 to 1.5 mm and the rest is black under the cover glass. Corners are continuous (a
superellipse that reaches 1.42 times a circular corner's radius and reads as that circle), not
arcs. The table has rows for the iPhone 17 and 16 lines, the iPhone Air, 16e and SE; the Pixel 9,
9 Pro, 9 Pro XL, 8 and 8 Pro (an AVD made for one of those hardware definitions gets its row);
the iPads and the Pixel Tablet; the Pixel Fold, Surface Duo and iPhone Duo; Apple Watch Series 10
and 11, Ultra 2 and 3, and SE; and the SDK's Wear OS, TV, automotive and XR profiles. A device
with no row gets a generic body round its own screen, built the same way. What nobody publishes
(corner radii, the band's edge, camera housings and lens sizes, key positions) is estimated, and
each row's source note says so. No row carries a logo or a vendor asset.

| Part | Drawn as |
| --- | --- |
| Front | One sheet of cover glass over the screen and the black border round it, flat on a phone and curving down to the band on a watch |
| Band | Anodized aluminum, polished metal or brushed titanium, per row, with its edges rounded over |
| Back | Glossy glass, matte glass, aluminum or ceramic, per row, in a color close to one the maker sells. A row's colors are a table (`body::colorways`, #1469, #1470): its finish is the first, and a front end offers the rest |
| Keys | Pills of the band's metal standing 0.35 to 0.4 mm proud of a dark recess cut where the band's outline is; the iPhone's Camera Control lies flush |
| Cameras | The Pixel's bar under one cover glass, the iPhone 17 Pro's plateau (the iPhone Duo's too), the islands and pills of the others, each with its lenses, flash and sensor windows; an iPad's lens in a dark machined ring, the Pro's LiDAR scanner and Smart Connector; the Dynamic Island and a Pixel's punch hole on the screen |
| Watch | Crown on a recessed collar, side button, lugs and a band that drapes behind the case; the Ultra's flat crystal, crown guard and Action button. The back is the case's metal round a dark sensor crystal: the photodiodes and LEDs in a polished ring, an Apple Watch's two band-release buttons, a Wear OS watch's polished collar and four charging pins; the speaker's slots in the left side and the microphone's hole between crown and button (#1470) |
| TV | A 55 inch set with a gunmetal frame and a molded housing on its back; beside it the Apple TV 4K (glossy top, status light, ports) and the Siri Remote (aluminum, black clickpad, its keys) for tvOS, the Google TV Streamer and its voice remote (Porcelain) for Android TV (#1470). Scenes `apple-tv-remote` and `tv-remote` are close on them |
| XR | The Android XR headset after the Galaxy XR: a glossy black visor carrying the passthrough and tracking cameras and the depth sensor, a forehead rest, keys on the top edge and a halo band with its fit dial; the AI glasses' raised rims, hinges, camera and privacy light (#1470) |

Shading is metallic/roughness against an analytic studio fixed to the camera: a key box up and to
the left, a strip behind and to the right that rims the far edges, a panel overhead, a slanted
card low on each side and a small window behind the camera, over a room that darkens toward the
floor. Every surface mirrors that studio by its roughness and Fresnel term, and a matte one also
gathers it diffusely; highlights roll off instead of clipping. The body stands on a floor that
shows only its contact shadow. Shading is in linear light into an sRGB target.

The screen's pixels are never lit: the shader writes the device's own color and adds what the
cover glass mirrors, at 45% of what the black border beside it shows and never more than 9% of
full white. Face on (⌘0) that reflection is off, so the screen is the flat view's, pixel for
pixel.

It starts in a 3/4 view from the right and above. `SIMEE_SCENE_CAMERA` starts it in another
saved view: `front`, `side` (edge on: thickness, keys, camera bump), `back` or `face`.

`SIMEE_MEDIA=1` leaves the stage's overlays out (a foldable's hinge controls, the framerate HUD) for
media captures; they're pinned over the stage, so the body stays where it was (#944).

You move the camera with the pointer (#155):

| Input | Does |
|---|---|
| Drag beside the device (anywhere the pointer is an open hand) | Orbit: the body turns with the pointer; the tilt stops 80° above or below |
| ⇧-drag, or a two-finger trackpad drag | Pan: the body follows the fingers, up to half the stage off center |
| Mouse wheel, ⌘-scroll, or pinch | Zoom, up to 4x in or out, though never so close that the camera enters the body |
| Two-finger trackpad rotation | Spins the device with the fingers (from the front or from behind), settling on the nearest quarter turn |
| ⌘0, or the toolbar's Face on | Face on: the screen at 1:1, exactly where the flat view draws it, with the device turned back upright and to the front |
| ⌘1, ⌘2, ⌘4, ⌘5 | Saved views: 3/4, front, side, back (⌘3 is the toggle) |
| ⌘F, or the toolbar's Flip | Turns the device over to its back, and again to its front |
| ⌘[ / ⌘] | Turns the device a quarter counter-clockwise / clockwise as seen on screen, from any side. This is the body only: the toolbar's Rotate still turns the guest |

A press that lands on the drawn screen belongs to the device, from the press to the release: taps,
long presses, swipes and drags reach it at the pixel the point is drawn over (#1220). The pointer
is a ray from the eye through the point, cast at the triangles the scene draws, so a tilted,
spun, half-folded or turned-by-the-guest device maps as it looks, with perspective: the hit
triangle's UVs give the point on the screen face, which the roll the shader applies turns into
the upright frame, which times the screen's size is the pixel (`scene/pick.rs`, a pure module
with its own tests). A screen seen from behind or edge on, or under another part of the body
(the other panel of a half-folded foldable), isn't pressed, so a drag there orbits. A drag that
leaves the screen goes on in the plane of the face it began on, clamped to its edges, the way
the flat view's bezel pulls a press onto the edge; a foldable's panels each have their own
plane and hinge angle. On a pair the head unit's taps go to the iPhone's CarPlay display, at its
own 800x480 pixels. With the stylus on, the pen hovers where the pointer is over the screen, and
the ruler and the magnifier take the pointer from the device as they do flat. A Vision Pro and an
Android XR headset take no touch, so a press there (flat or 3D) is what each takes instead
(`sim_core::pointing`): on the Vision Pro a gaze and a pinch (`vision pinch` down, move, up, held
in the window's process), on Android XR the hand ray (`xr hand` pressed from down to the last move,
aiming again at the up). The XR guest must be in hand input mode (`xr input hand`); the window
doesn't change it, and the AI glasses take the same events. Live drag checks on both are still to
do (#1220). Hold ⌥ (or ⇧, which
pans) to move the camera from the screen anyway. The pointer shows which is which: an open hand
where a drag moves the camera (a closed one while it does), the arrow over the screen. Keys still
go to the device: the view keys above are ⌘ shortcuts the device doesn't use. Scroll and pinch
stay camera controls.

Face on is the "2D" view of #253. The fitted views frame the whole body. Face on frames the
live screen at one backdrop pixel per window pixel instead: its screen is pixel-identical to
the flat screen laid out under the 3D view. While 3D is on, the stage's margin around the screen
is the 24-point band or the body's bezel past the screen, whichever is wider, so the whole body
fits at 1:1 at any window size (#625). Where the bezel fits the band (a portrait phone in the
default or a fitted window), the screen keeps the flat view's size. Where it doesn't (a landscape
phone, a tablet or a foldable whose screen fills the pane), the screen is a little smaller while
3D is on, and still 1:1, unless the window is the fitted one: turning 3D on refits it (turning it
off refits it back) with the body's margin budgeted, so the screen keeps its flat size (a landscape
tablet's window stays within a laptop's display, so its screen is about 3% narrower). With 3D off the flat view is unchanged. The camera backs off from 1:1
only where the body can't fit the slot around the screen (a body spun a quarter turn while
face on), and only until its farthest corner touches the slot's edge. Every change (a key, a button, the end of
a rotation) moves through one eased, interruptible transition of about 250 ms (`scene::Motion`,
read at the window's clock). The camera, the flip and the spin are separate tracks, so a spin
during a flip leaves the flip to land. A new change sets off from wherever the last one on its
track had reached, and a drag stops the camera there; scroll momentum carries on only a scroll
nothing has taken over from. Scripted timelines (#254) reuse it, with `Motion::go_with` to pick
each step's easing. Nothing redraws while nothing moves: `poll` asks for frames only while a transition runs,
plus one to land it. This view moves one device; arranging several in one scene is #155's part 3, of which a pair (below) is the first case.

### The head unit and its cabin (#1376)

A car head unit (Android Automotive's profiles, an iPhone's CarPlay display) is drawn as a landscape
display set in a thin, even bezel of glass, in a retro-futurist cockpit of simee's own (#1450), a
real cockpit with depth rather than a wall of parts: a deep dash that wraps round at its ends into
door cards running back on both sides, a console running back from under the display between two
bucket seats at the front of the scene, a yoke on its column, the footwells and the windshield's
base above the dash. Its form language is chunky and faceted, 1980s-concept-car blocks with
chamfered edges and visible panel breaks, with modules bolted on brackets. Its palette is three
materials: matte black leather (a suede pad, ribbed padding on the seats' bolsters, the door cards'
inserts, the glovebox and the knee pads), gunmetal (frames, brackets, the binnacle's visor, the
vents' slats) and burnt-orange paint worn through to the steel (the floor, the sills, the doors'
outer skins, a fire bottle). The light comes from the instruments: amber segmented readouts and
rows of small lit square keys, a few red ones, knobs ringed in amber, one thin yellow line along
the pad's edge, and a little teal only in the binnacle's hologram.

A suede wedge of a pad crosses the dash, its nose jutting furthest over the driver as the brow of a
boxy binnacle: a faceted matte module standing proud of the dash, a gunmetal visor over the cluster
glass, a row of square lamps along its lip and a gunmetal cheek carrying a knurled knob ringed in
amber. The driver holds an open-topped yoke of a chunky faceted section: perforated grips, a carbon
bottom bar, gunmetal spokes with gloss button pads and knurled rollers, a boxy gunmetal hub with a
gloss face of dark keys (no mark on it), carbon paddles, a gunmetal column. Beside the driver a
computer unit on a gunmetal arm, bolted to the dash's end, turns an amber readout, a grid of lit
keys and a knob to the driver; a switch panel of lit keys sits inboard of the column, and a cable
run (one sleeved in orange) drops down the fascia to the floor and back along the tunnel in steel
clips. The display sits in a gunmetal frame trimmed in steel and braced at its corners; under it,
guarded toggle switches with amber and red tell-tales, the keys, an amber readout and the knob in
its lit ring. The passenger side is a gunmetal panel with a long slatted vent over a ribbed
glovebox with a steel pull and a small readout; the dash's ends are leather pods turned in toward
the cabin, each with a slatted vent. The console is a leather tunnel with a gunmetal rail along
each flank, a carbon deck carrying a boxy shift lever in a steel gate, a guarded red start key, lit
keys and a knurled controller, a ribbed armrest box at its back, and a fire bottle in orange paint
clipped to its side on bolted brackets. The door cards have a map pocket with a speaker grille, an
armrest shelf with a steel pull, a ribbed insert on an upper panel that leans out, a leather roll
and a gunmetal belt line; under them run painted sills with steel scuff plates. The seats'
cushions are padded leather rolls between ribbed bolsters that rise toward the knees, on gunmetal
pans and steel rails; the footwells have dark mats, stiffening beads and steel pedals. Gunmetal
A-pillars, a header, a suede headliner and an angular mirror frame the windshield onto a city at
night. It is a genre, not a copy: original shapes, with no marks, lettering or replicas of any
maker's or game's design, and no wood. The data is `sim_body::body` (`car.rs` the housing,
`interior.rs` the cabin, `sculpt.rs` the shapes beyond rounded boxes: rounded boxes in any
orientation, surfaces of revolution with knurling, and lofts through sections, crisp-edged where a
point repeats, each closed and facing out); the scene only shades it (`layout.rs` and
`scene.wgsl` in `player/scene/src/`). The headless cabin scenes (`carplay-3d`, `android-auto-3d-angle` and the square ones)
look from a little above so the depth shows: a three-quarter view 24° round and 24° up, or square to
the screen 12° up; the app's own presets are unchanged.

- **Materials and light are drawn in the shader**, from the body's own frame in millimeters:
  leather's pebbled grain bends the normal and wears a little paler and smoother in patches, ribbed
  padding puffs 11 mm channels between sunken seams, worn paint is chalky and uneven, chipped through
  to bare steel in patches and along fine scratches and grimier in its creases, perforations punch
  the grips, a 2x2 twill of 1.4 mm tows with a shimmer along each tow's fibers sits under carbon's
  clear coat, grilles are punched metal, and brushed metal stretches its reflection across its
  streaks. Each vertex carries an ambient occlusion term the sculpt authors (`Mesh::ao`). The cabin
  is lit at night by a soft key over the camera's shoulder, so its shapes read, with the night's
  cool light through the windshield (shaded under the pad's nose), an amber fill off the
  instruments, and gloss mirroring the yellow line and the amber dash; a filmic curve. The lights
  roll their hue off toward white instead of clipping. The cluster is drawn from its UVs (no
  lettering): three amber bar strips, a dot-matrix bar graph in yellow-green, square lamps (two
  red) and a long strip across its foot, with a VFD's dot mesh and faintly lit unlit cells, round a
  teal hologram of a segmented ring. At medium and high quality the lamps' faces burn a little
  whiter, the yellow line and the instruments spill their light onto the surfaces near them (the
  fake bloom), edges catch a cool rim, the hologram gets scanlines and the readouts a glow, the city
  lit windows, the paint its chips and scratches, and carbon a sharp clear-coat reflection; at high
  quality the hologram's colors split a hair apart (chromatic aberration). Those, the grain and rib
  bumps and the brushed metal's stretched reflection (3 samples at medium, 5 at high) are off at
  low quality, which the low mesh always gets (the paint is its flat color there); patterns finer
  than a pixel fade to their average. Only the patterned materials (carbon, the leathers, grilles,
  worn paint) take the pixel's derivatives and pick a pattern plane, and only a cabin turns the
  normal into the body's frame, so a phone's fragments pay for neither (#1532): `dr` is a uniform,
  so the branch keeps the derivatives in uniform control flow.

- **The opening is the display.** The housing's glass opening is the screen's rect exactly (a test
  holds the screen part of the mesh to it for each CarPlay size, each Android unit and the
  generic ones), the bezel is 4.5 mm on all four sides, and the housing's corner is the
  display's radius plus the bezel. The screen is never stretched: the scene picks the head unit
  for the CarPlay display's own size (`body::for_carplay`: 800x480, iOS 27's 720x480, or a unit
  built for any other size, such as a wide or a portrait one, at CarPlay's nominal 124.4 ppi).
- **A vignette, not a car at 1:1.** The stage makes room for the whole body, so a cabin at real
  size would shrink the screen to a thumbnail. The cabin reaches 0.85 units to each side of the
  housing (a unit is the mean of its width and height; the door cards and sills a little further),
  0.22 above it for the pad (the windshield's frame and headliner rise further behind it), 0.45
  below it to the floor and 1.1 toward the driver to the seats' backs, and the binnacle, the yoke
  and the seats are drawn smaller than a real cabin's. Tests hold the reach.
- **Detail levels.** `body::Detail::High` is every part with smooth corners (about 140k triangles
  for the CarPlay row and its cabin of some 1,100 sculpts, 181k for the ultrawide unit, between
  100k and 500k triangles held by a test; built once and cached); `Detail::Low` has coarser corners
  and edges, knurled rings without their ridges, lofts with every other section and point, and
  none of the `Role::Detail` blocks or minor sculpts
  (stitches, dark keys and readout cells, bolts, switches), under a quarter of the triangles (about
  33k). The scene uses Low for a body with small parts (a head unit's cabin) when the compositor is on a CPU adapter
  (lavapipe, WARP), and High for every other body and on a GPU (#1441); `SIMEE_SCENE_DETAIL=low|high` overrides it.
  The low mesh draws its materials at low quality (no leather grain, rim light, spill or clear coat),
  and so does a body with small parts on a CPU adapter even when `SIMEE_SCENE_DETAIL=high` asks for
  the High mesh (#1532): the mesh is what was asked for, the effects are not. `SIMEE_SCENE_QUALITY=low|medium|high`
  forces the materials' quality on any adapter. A take (a frame-exact clip: any headless `--scene-script` run, or `SIMEE_SCENE_TAKE=1`) never steps down for a CPU adapter: it renders at its scripted detail and quality (#3658). Both variables are the process's: a headless scene
  that sets its own 3D view still draws at them, unless the scene names its own detail
  (`carplay-3d-low`). Whether the adapter is a CPU is read before the first frame builds its mesh,
  so that frame is meshed and shaded like every later one (#1551). Every sculpt of a role is one
  part, so the cabin is 30 draws at High (28 at Low), fewer than the first pass's 67. Bounds are walked once per mesh and transform and remembered (`Item::bounds`), so a view
  build does not pass over the High mesh again. The stage's margin (`gpu::bleed`) is measured on the
  mesh at the detail the body is drawn at, so a head unit drawn Low on a CPU adapter doesn't build
  its High mesh just to be measured (#1441). One case still does: a process that starts in 3D
  (`SIMEE_VIEW=3d`, the `carplay-3d` scenes) lays out its first frame before the compositor's first
  render notes the adapter, and Rune exposes no adapter before that, so that one view build measures
  the High mesh (#1587). Frame times on an M1 are not measured yet;
  `docs/benchmarks.md` lists them under "Not yet measured".
- **The flat view has the bezel too** (#1441): a head unit's 2D screen is set in the same even
  glass border (`Body::head_unit_bezel`, a share of the display), scenes `auto` and `carplay`.
- **Headless scenes** (`SIMEE_SCENE_DETAIL=high` on Linux, where lavapipe would otherwise pick
  Low): `carplay-3d`, `carplay-3d-face`, `carplay-3d-low`, `carplay-27-3d`, `carplay-wide-3d`,
  `android-auto-3d`, `android-auto-3d-angle`. Their PNGs are in `docs/images/head-unit/`.

### An iPhone and its CarPlay head unit (#506)

The headless `carplay-pair` scene (`SIMEE_VIEW=3d cargo run --features tooling -- --snap x.png
--scene carplay-pair`) draws an iPhone 17 and the `CarPlay-800x480` head unit in one 3D scene, each
showing its own live screen. CarPlay is a projection on the phone, not a second device
(`docs/design/device-links.md`: it is outside the link store), so the head unit is the phone's
`scene::Companion`, not a linked member. Rows: the head unit is the car module's CarPlay row
(`sim_body::body`, source note there: Apple's 800×480 minimum display at a nominal 7.5 inch panel,
housing, keys, knob and dash estimated).

- **Layout.** `sim_body::body::beside` stands the head unit to the right of the phone, level with
  it. The `PAIR_GAP` (30 mm, an estimate) is measured from the head unit's housing: the pair uses
  the row without its cabin (`CarPlay-800x480-unit`, `body::PAIR_UNIT`), since a dash 135 mm wider
  each side would make the phone a speck. "Front faces in one plane" is the plane of the unit's
  glass, level with the phone's glass. Bodies are drawn at their real size and are never scaled to match each other.
- **Camera.** The camera fits the box both fill. Face on is anchored on the phone: its screen is
  1:1 with its own flat element, as for any single body. The head unit is not scaled to match it:
  its screen is drawn at the real-size ratio to the phone's, 163 mm against 68 mm, so about 2.4
  times the phone's width (within 3%). Its pixels land at
  whatever that makes them, not 1:1: two bodies at real size can't both be 1:1 on one camera.
- **Margins.** A body alone has the same margin on both sides, its widest reach. A pair has one
  per side (`scene::reach`, `scene::shares`): the left is the phone's own bezel, and the right
  holds the head unit, as a share of what the left leaves (`scene::inner_right`), so a left held
  to the 24-point band doesn't leave the right wider than the head unit needs. The box both fill
  then spans the slot with at most about a tenth empty each side, and the phone's screen is as
  wide as that lets it be (the pair is about 365 mm across, so it is under a fifth of the stage's
  width). The window's fit is held to the laptop width for a pair, as a tablet's is
  (`fit_window`, `scene::fit_bleed`).
- **Flat screens.** The scene samples a flat element per screen from the backdrop copy: the phone's
  `device-screen`, and the head unit's `companion-screen` in the stage's right margin
  (`scene::companion_rect` is where it lies; a test holds it to the view's layout). With 3D off
  only the phone shows.
- **Not yet.** A booted iPhone shows either its own screen or its CarPlay display in the window
  today (one capture at a time, #505), so the live window can't feed both at once yet; the
  `carplay-pair` scene feeds both with synthetic frames.

When a screen is on the back of a device that doesn't fold, every view looks at the back. A
turned device rolls the body with its panel, so the screen reads as the flat view shows it. An
iPhone Duo's inner screen, which the simulator stores a quarter turn from upright, is turned
upright (landscape) in the flat view and in 3D, its touches and edge swipes mapped back (#880).

A foldable (#154) gets a hinge bar over the stage's bottom-left corner in 3D: an Open/Close
toggle and a slider across the body's whole hinge range (the logic is `sim_body::hinge`). Both set
one target angle, and the drawn hinge sweeps to it about the hinge's axis: the half without the
cover screen holds still and the cover half swings, so the camera never flips; a sweep follows
the body's motion profile (the iPhone Duo's is its runtime's recorded hand fold, about 0.6 s,
open resting at 177°; others a 0.3 s ease), and a drag retargets it as it goes. The body, its
mesh and the camera's framing are the same at every angle. Between closed and open both
displays are lit: the live one, and the other showing its last frame (kept once it has been live
for half a second), or the live frame until it has been shown; each fades over the last 15% of
travel to where it faces away. Through a posture change (a sweep, a `fold` call out, and 3 s after)
a black live frame doesn't reach the faces: the iPhone Duo blanks both screens for about 1.5 s as
it swaps them, and each face keeps its last lit frame until the device sends a lit one (#896,
`sim_body::screen_hold`). The kept frame lags the screen by 0.2 to 0.4 s: a copy is kept only after the live frame has
read lit for 0.2 s, so the face shows a picture a little older than the last lit frame the device
sent. A `fold` call that never
returns holds for 15 s at most, counted from the latest call (each new call restarts the count,
so a run of folds holds as long as it runs). Outside a change a black screen
shows black. The angle goes to the device through the API's `fold`: an
Android foldable, and an iPhone Duo on iOS 27.2 (through its hinge relay, `fold {continuous:
true}`), gets angles as a drag goes (one call in flight, at most one per 50 ms), and the hinge
stays where it is let go; an iPhone Duo on an earlier runtime, whose display tool sweeps only to
postures and holds a 10 s lock per sweep, gets the nearest posture when the slider is let go; an arrow-key or VoiceOver step moves one posture its
way (closed, book, open), and a run of presses sends the last once they pause for 0.4 s. A Duo
whose posture isn't known when 3D comes on (inner screen: the book or open) gets the first release
whatever it is. The drawn hinge sweeps to that posture (closed at 0°, the book
at 100°, open at 177°), so the drawn angle and the device's agree. A refused call is tried once
more before its error shows, and an angle still waiting when 3D turns off or another device is
selected goes to the device it was meant for. The device's own fold changes sweep the drawn
hinge from where it is: an Android foldable's angle is asked for once a second while the 3D view
shows it in the focused window, and every half second after an angle went out until two answers
agree, never otherwise (the asks don't hold back typing); an iPhone Duo's screen in use says
which side of its swap boundary (about 85°) the hinge rests on. An API client's `scene_set
{device, hinge}` folds the device the same way, so the window follows it as it follows a drag
(#156). The magnifier, ruler, color
pick and pop-out read the Duo's inner screen upright too. Scenes `duo`, `duo-half`, `duo-17` and
`foldable-half` show it headless. The toolbar, the keyboard and the panel work as usual, and clicking the 3D view
keeps the keyboard on the device. Turning the 3D view off frees its render targets and the
foldable displays' last frames (selecting a body that doesn't fold frees those too), and the
camera is where you left it when it comes back on.

The toolbar's cube does what ⌘3 does and is pressed while 3D is on. For a device with no body, or
with no compositor, it is dimmed and its tooltip says why. In a pop-out it is dimmed: pop back in
for 3D.

The live screen on the body is the flat view's own picture, with no CPU copy. The flat screen
stays laid out under an effect slot that asks Rune for a backdrop copy, and the compositor
samples the screen's rect of that copy. That costs one GPU texture copy of the window per drawn
frame. Rune can now hand a compositor a `NativeSurface`'s texture
(`Frame::surface_texture`, anomalyco/rune#2546); the scene doesn't use it yet (#192). The window draws only when something changes, so a still 3D view costs nothing.

What the 3D view cost on each backend while Rune still had wgpu's, against the flat view (M3 Max, macOS 26.6.2, Rune
`e08594c`, 2026-11-27; headless, `--frames 300 --out <dir>`, median of 3 runs of each in a
rotating order, a build with `--features tooling,rune/frame-profile`, 1-minute load average 7 to
11). CPU is Rune's per-frame CPU; GPU is the process's `accumulatedGPUTime` per frame and includes
the frame's readback to the output PNG:

| | Metal flat | Metal 3D | wgpu flat | wgpu 3D |
| --- | --- | --- | --- | --- |
| iPhone 17 scene: frame CPU p50 / p95 | 0.19 / 0.24 ms | 0.27 / 0.32 ms | 0.22 / 0.29 ms | 0.42 / 0.50 ms |
| iPhone 17 scene: encode and submit | 0.09 ms | 0.17 ms | 0.13 ms | 0.31 ms |
| iPhone 17 scene: GPU per frame | 1.73 ms | 1.99 ms | 1.71 ms | 1.95 ms |
| Pixel Fold scene: frame CPU p50 / p95 | 0.18 / 0.23 ms | 0.26 / 0.32 ms | 0.24 / 0.28 ms | 0.44 / 0.58 ms |
| Pixel Fold scene: encode and submit | 0.09 ms | 0.17 ms | 0.14 ms | 0.35 ms |
| Pixel Fold scene: GPU per frame | 1.50 ms | 1.76 ms | 1.44 ms | 1.62 ms |

On native Metal the 3D view costs about 0.08 ms more CPU a frame than the flat view, against
0.2 ms on wgpu, and 3D on Metal takes 0.15 to 0.18 ms less CPU a frame than 3D on wgpu. GPU time is
the same on both within the runs' spread (about ±0.2 ms). That is why native Metal is the 3D
view's default. The live rows below were taken on wgpu before native Metal could draw the scene
(#260). They have not been taken again on Metal: a live run needs a window that stays visible on
an idle desktop.

The glass and metal shading, the floor and the finer meshes (#590) were measured the same way on
2026-11-28 against the build before them, the two builds in turn in one session (Rune `e08594c`,
1-minute load average 13 to 14, so the absolute numbers are not comparable with the table above):

| 3D view | Metal before | Metal after | wgpu before | wgpu after |
| --- | --- | --- | --- | --- |
| iPhone 17 scene: frame CPU p50 / p95 | 0.34 / 0.49 ms | 0.35 / 0.54 ms | 0.50 / 0.65 ms | 0.59 / 0.96 ms |
| iPhone 17 scene: encode and submit | 0.20 ms | 0.21 ms | 0.36 ms | 0.43 ms |
| iPhone 17 scene: GPU per frame | 1.46 ms | 1.65 ms | 1.90 ms | 1.92 ms |
| Pixel Fold scene: frame CPU p50 / p95 | 0.30 / 0.40 ms | 0.31 / 0.50 ms | 0.48 / 0.66 ms | 0.51 / 0.76 ms |
| Pixel Fold scene: encode and submit | 0.18 ms | 0.19 ms | 0.36 ms | 0.38 ms |
| Pixel Fold scene: GPU per frame | 1.52 ms | 1.51 ms | 1.78 ms | 1.71 ms |

On native Metal a 3D frame costs about 0.01 ms more CPU than before, and the iPhone scene 0.19 ms
more GPU; the Pixel Fold scene's GPU time and both scenes' on wgpu moved less than the runs'
spread. The flat view is unchanged (it draws none of this). A body is now a draw for each
material part (the glass, the band, the back, every key and its recess, every lens) where it was
one for the whole shell, and its bounds are taken from each vertex once.

What the 3D view costs, against the flat view on the same wgpu backend (Rune `f6f6e04`, #260):

| | flat | 3D |
| --- | --- | --- |
| Headless, iPhone 17 scene (`--frames 300`, median of 3): frame CPU p50 | 0.25 ms | 0.43 ms |
| Headless, iPhone 17 scene: encode and submit | 0.16 ms | 0.32 ms |
| Headless, iPhone 17 scene: GPU per frame (includes the frame readback) | 1.56 ms | 1.81 ms |
| Headless, Pixel Fold scene: frame CPU p50 / GPU per frame | 0.22 / 1.59 ms | 0.40 / 1.90 ms |
| Live iPhone 17 Pro, iOS 26.5, 20 s of swipes (one run each): CPU / GPU, % of a core | 6.0 / 5.5 | 8.3 / 6.3 |
| Live, same run: frames drawn, frame time p50 / p95 | 775, 0.54 / 0.62 ms | 786, 0.79 / 0.94 ms |
| Live, idle 20 s: CPU / GPU % | 1.25 / 0.65 | 1.40 / 0.68 |

The live rows are a single run each, taken as #215 took them (`--window-script`, `RUNE_FRAME_LOG`,
the AGX client's GPU time). A second run of each stopped drawing because its window was covered
on a desktop in use (Rune draws nothing while a window is occluded), so there is no median yet.
The headless rows render offscreen and don't depend on window visibility.

Rune's headless flags (`--snap`, `--tree`, `--script`, `--video`) are always in debug builds; a
release build has them only with the `tooling` feature. The shipped release build leaves it off:
it adds 1,338,496 B to the stripped binary (32,950,904 → 34,289,400 B, Linux x86_64, 2026-11-26)
and no measurable startup time.

**Headless runs keep their own state (#1566).** A headless run (`--snap`, `--tree`, `--script`,
`--video`, `--scene-script`, `--list-scenes`) reads and writes a new private folder (`simee-state-desktop-headless-*`
under the temp directory, 0700) instead of simee's state directory, unless `SIMEE_STATE_DIR`
names one: the host's saved finishes and environments don't change a render, and a scripted
click in the Look menu doesn't change them. It names the folder on stderr
(`simee-desktop: state: <path>`). The folder goes when the run ends; one a run left behind (Rune
can end the process before `main` returns) is removed by the next run that makes one, once its
process is gone. The desktop's tests never resolve the user's state directory either: each test
process gives sim-api a private folder (`desktop/src/state_dir.rs`, #1565). Only a headless run
or a test is ever made private; a desktop binary built by `cargo test` still uses the user's
state directory when launched as a window.

**Scene timelines headless (#2153).** `--scene-script FILE` plays a `scene_play` script (the
same JSON as the API's `script`: `{name?, device?, steps: [...]}` or a bare array of steps, see
docs/api.md `scene_play`) in a headless run on Rune's capture clock, so a timeline renders
frame-exact into `--video`, `--out`/`--frames` or `--snap --at`:
`SIMEE_VIEW=3d simee-desktop --scene foldable --scene-script tour.json --fps 30 --video tour.mp4`.
Each call lands at its own time on that clock (the frames don't depend on `--fps`), steps with no
`device` turn the scene's selected one, and a `hinge` step moves the selected foldable's drawn
hinge on its own profile (as the slider does; the step's `duration_ms` doesn't time it). While it
plays, the environment's motion is drawn at the script's time, its quality is pinned (the
settings' own, else high) and its HUD holds one line, so the same script renders byte-identical
frames twice. The capture settles every frame by default (`--settle`, "Panes and settings" below): content
that arrives late, such as a playing recording's decoded frame, is waited for at its own time, so
a scripted render needs no synchronous decode. The script starts from the run's own view (its camera and the body's turn), so a
flip-only script under `SIMEE_SCENE_CAMERA=front` keeps the front camera. Without `--frames` or
`--duration`, or with `--duration auto`, the run lasts the script, its end frame included (the
frame at the script's end or the first after it); a `--frames` or `--duration` the run gives is
kept, and with Rune's own `--script` and no length Rune's rule holds (its `end` mark, else a second
after its last event), so give that script an `end` mark at or after the scene script's end. It
needs a capture flag; a missing or invalid script, or one the scene can't play (a `flip` with no
device selected), ends the run with exit status 2 before Rune starts, leaving no capture behind. `scripts/media/loops.sh`
renders its loops this way.

**Video without ffmpeg (#2164).** A headless `--video FILE.mp4` can encode in process with
simee's own H.264 encoder (`sim-encode`: VideoToolbox on macOS, OpenH264 on Windows, and on Linux
in a build with `--features openh264`) instead of piping frames into ffmpeg. Rune hands each
read-back frame with its virtual time to the desktop (Rune's `FrameSink`), and the desktop writes a
fragmented MP4 whose sample times are those virtual times on a 90 kHz clock (frame `k` of a
`--fps 30` run at `k/30` s; a run from `--start 2` begins at 2 s). `--video-encoder` picks:
`simee` (in process; `.mp4` only), `ffmpeg` (Rune's path, every container and `--video-fps`), or
`auto`, the default: ffmpeg when it's on `PATH`, otherwise simee's encoder for a `.mp4` on a build
that has one. `--seekable` makes every frame a keyframe either way; `--out`, `--strip` and `--snap`
work beside it. A run with no length lasts what Rune's `--video` would have (`--duration auto`),
and a `--scene-script` run lasts its script:
`SIMEE_VIEW=3d simee-desktop --scene foldable --scene-script tour.json --fps 30 --video tour.mp4 --video-encoder simee`.
The in-process file is H.264 Main at about 0.2 bit a pixel a frame (4 to 80 Mbit/s), a keyframe
every two seconds; ffmpeg's is x264 at CRF 18, smaller for the same look. The run prints
`simee-desktop: wrote FILE (N frames, WxH, H.264 from VideoToolbox, in process)`.

**Scripted windows (#251).** A window started with `--window-script` is driven by its script
and looks like any live window, so it shows a note under the stage ("Scripted run
(--window-script) …") saying it follows the script and real clicks or keys aren't expected to
work. A normal window never shows it.

**Scripting shortcuts headless (#1547).** A `--script` or `--window-script` key step names the key
and holds modifiers with booleans: `{"type": "key", "name": "d", "cmd": true}` is ⌘D, and
`{"type": "key", "name": "Right", "cmd": true, "alt": true}` is ⌘⌥→. `"cmd"` is the platform's
primary key: Rune reports it with `logo` on macOS and with `ctrl` elsewhere, as a real keyboard's
Ctrl does there, so simee matches its shortcuts as Rune `Chord`s (`"mod+d"`), never by comparing
flags (`cmd && !ctrl` never passes off macOS). A `"mods": "cmd"` string is ignored on a key step
(only a `modifier` step reads one; a `physical` step takes a whole chord, `"cmd+d"`), so the key
arrives bare. The `shortcut` step
(`{"type": "shortcut", "chord": …}`) fires a *global* shortcut the app registered with Rune's
shortcut service; simee registers none, so it fails with "unknown shortcut registration". Use `key`
for the window's shortcuts and `{"menu": "<item id>"}` for a View menu item.
`tests/shortcut_scripts.rs` splits the `demo` stage with ⌘D and moves focus with ⌘⌥← and ⌘⌥→
this way, reading the panes from `--tree-at`.

Devices are listed under iOS and Android, each with its sub-platform. Pick one (boot it if
needed): click and drag on the screen for touches; type to use the device keyboard. ⌘⇧H is Home,
⌘L Lock/Power, ⌘S saves a screenshot to the Desktop, ⌘3 switches the [3D view](#3d-device-view)
on and off, and while it shows, ⌘0, ⌘1, ⌘2, ⌘4, ⌘5, ⌘F and ⌘[ ⌘] move it.

An iOS device's keys type the Mac's keyboard layout while a window drives it (#1244): connecting
it reads its keyboards and calls `keyboard_layout {layout: "host", save: false}` ([api.md](api.md)),
so on a German Mac `z` types `z`, and when the last window lets it go (switching devices, popping
in, shutting it down, restarting, quitting) `restore` with what that read answered (`restore_to`)
puts back exactly the keyboards it had when the window took it, including a layout set with
`simee keyboard_layout` or in Settings before then; the saved state a plain `restore` reads is
left alone. A set that fails after writing anything is restored too, and a restore that fails is
tried again on the next let-go or at quit. Each call takes about 3.5 seconds on a thread of the
device's own; keys typed before it settles still type the device's old layout. A shutdown or
restart waits up to 15 seconds for the device's restore first, and quitting restores every device
at once, waiting up to 10 seconds in all (the window's stderr names any device left on the Mac's
layout). A host input source simee has no iOS layout for leaves the device as it was (the window's
stderr says why), and a change of the Mac's input source is followed the next time the device is
connected. `SIMEE_FOLLOW_HOST_KEYBOARD=0` keeps each device's own layout. The window's code is
`desktop/src/keyboard_follow.rs`; which call is owed when is `sim_core::keyboard_layout::HostFollow`.

A control that fails says so on the status line as `<control> failed: <reason>` (`home failed: …`, `rotate failed: …`, `fold failed: …`; a shutdown, `shut down failed: <device>: <reason>`), in the main window and in pop-outs. When the same control works again its own line goes; another control's line, or any other status, stays (`controls::settle`, #251). Rotate on an iPhone Duo and Android's console jobs (rotate, fold, XR) run off the window's thread and post their failure when it comes; their success doesn't clear an older line yet.

The toolbar follows the form factor:

| Device | Controls |
| --- | --- |
| iPhone / iPad | Home, Lock, Rotate, Appearance |
| Apple Watch | Crown press, Side button, Crown up / down (10 ticks each, enough to move a list that snaps by one row) |
| Apple TV | Menu, TV, arrows and Select (the Siri Remote), Appearance |
| Apple Vision Pro | Home, Look around, Look left / Recenter / Look right, Appearance |
| Android phone | Back, Home, Recents, Power, Rotate, Android Auto |
| Android tablet | the above, plus Stylus (the pointer becomes a pen: moving over the screen hovers, dragging draws) |
| Android foldable | the above, plus Fold / Half open / Unfold (folded, the view takes the outer screen's shape) |
| Wear OS watch (round screen) | Back, Home, Power, Rotary up / down |
| Android TV | Back, Home, Power, D-pad and Select |
| Android Automotive | Back, Home |
| Android XR | Back, Home, Power, Navigate, Look left / Recenter / Look right, Head speed |

On a phone or a tablet, **hold Option** over the screen for two fingers, as Simulator.app does
(#1176): two touch points show, the pointer and its mirror around the screen's center. An
Option-drag moves them toward or away from each other (a pinch; going round the center turns
them), and **Shift+Option**-drag moves both together (a two-finger pan, the offset fixed at the
press). Both fingers go down, move and lift together, each held to the screen's edge
(`sim_core::pointing::FingerPair`). An Android device gets the display socket's `touches` line
(real slots; an emu older than display input 2 drops it), an iOS device `Hid::touch_pair`, the
HID builder's second point. A watch, a TV, a foldable and a headset keep their single touch
(`pointing::takes_two_fingers`), and so does the screen while the stylus, a ruler or magnifier,
or a head unit takes the pointer. Only the main window's flat screen does this for now: a pop-out,
a split pane and the 3D view keep the single touch.

On a phone or a tablet, the **mouse wheel and the trackpad** over the screen scroll what is under
the pointer (#1243) through the API's `scroll`: an iPad scrolls as a trackpad does (its pointer
moves there), an iPhone and an Android device with drags that rest before they lift. A gesture's
deltas add up while it runs and go out as one scroll when the fingers lift or the wheel rests
120 ms; the coasting after a lift is dropped, so the content stops where the fingers did. Same
limits as two fingers: the main window's flat screen only, not while the stylus, a ruler or
magnifier, or a head unit takes the pointer.

The Android Auto button (a phone or foldable, as the inspector gates `car_start`, #1960) runs the
head unit through `car_start` and shows its screen in the phone's place, as CarPlay does for an
iPhone: the canvas reads the DHU's screenshots about eight times a second, a press and release on it
is the head unit's `tap` (or `swipe` once it moved past a few pixels), in the head unit's pixels.
Turning it off (`car_stop`), or the head unit exiting, brings the phone back. The 3D view and typing
aren't routed to the head unit. Headless scene: `android-car`.

A Vision Pro takes no touch: a click is a pinch where the pointer is, a drag a held pinch, and the
gaze follows the pointer as it moves over the screen, so what a click would select lights up
first (the API's `vision gaze`, sent only when the line to the device is idle, so a slow device
gazes at the pointer's latest place). **Look around** (the eye) turns the pointer and keys to the
head instead (#1135): a drag turns it, the world following the pointer at 90° per screen width
(the 4K screen's field of view); W A S D walk 10 cm forward, left, back and right, E and Q rise
and sink, and the arrows turn 5° (a held key repeats); Esc or the button again stops, and other
keys still type. Look left and right turn 15°, Recenter puts the head back where it booted. Each
step is the API's `vision look` or `vision move`, on the same line as the pinches; steps made while
the device is busy fold into one (`sim_body::headnav`). A pop-out window does all of this for the
device it shows (#1536): its toolbar has Look around, the turns and Recenter, a click pinches and
the pointer gazes, and its calls go out on a line of its own, so nothing one window sends reaches
another window's device.

An Android XR headset or pair of glasses starts in **Interact**: a click is the hand's pinch (above).
The toolbar's eye, or ⌘G (Ctrl+G off macOS), switches to **Navigate** (#1135), where the pointer and
keys move the head instead and a badge over the screen says so: a drag turns it (90° per screen
width, never past 89° up or down), **hold** W A S D to walk, E or Space and Q to rise and sink, the
arrows to turn, and scroll to move forward and back along the view. Held keys walk at 1.4 m/s and
turn 60°/s at the normal speed, speeding up over 0.15 s from rest and stopping the moment the key is
released (`sim_body::headnav::Held`); the toolbar's speed cycles slow (0.4x), normal and fast
(2.5x). The window ticks them at its frame rate and sends `xr move` and `xr rotate` on the
console, one call in flight at a time: steps made while it is busy fold into the next, never queue: at most one `xr move` and one
`xr rotate` wait, and a move made after a waiting turn is carried back through its yaw (moves are level). Losing focus
(⌘Tab, in a pop-out too) lets every held key go, since its key-up goes elsewhere.
**?** shows the bindings over the screen, and Esc, ⌘G or the eye again is Interact. Recenter
levels the head. The key help overlay is the main window's: a pop-out shows the keys on its
status line. A Vision Pro's Look around keeps its single steps per key press. Drag as `xr rotate`
steps was chosen over `xr viewport rotate` for want of a booted XR guest to measure both: simee
has no XR image booted yet (docs/form-factors.md), so it is unmeasured. Headless scenes:
`android-xr-navigate`, `android-xr-help`.

On any headset (a Vision Pro, an Android XR headset or glasses), **hold ⌘ and move the mouse** over
the flat screen to turn the head, no click needed: moving right turns right and moving up looks up,
at 90° per screen width. Letting go of ⌘ stops it, and pressing it again starts from where the
pointer is, so the view never jumps. The status line says so when the pointer first comes over a
headset's screen. A Vision Pro gets `vision look`, Android XR the console's `xr rotate` (radians,
relative), one call in flight at a time with the moves made meanwhile folded into the next. In
split view, in the main window or a pop-out, the pane under the pointer gets the head: a ⌘ move over a headset's pane that isn't
focused focuses it, as a touch does, and turns that device's head; plain hover and the gaze never
move focus, and only the focused pane's Vision Pro gazes. Head steps, a gaze or a Look around drag
still waiting when a window's focus moves to another device are dropped, never sent to the next
device (another headset included). A
headset shows flat even with the 3D view on, since its screen is what matters; ⌘3 with it on screen
shows its body, and ⌘3 again goes back to flat. This holds for the headset scenes started with
`SIMEE_VIEW=3d` too, and is intended now that the Vision Pro has a body (#1472) and Look around
(#1452): the 3D toggle (the cube, `view3d-button`) is on the toolbar beside Look around, not
pressed, and a press or ⌘3 shows the body (`scene::Toggle::headsets`, `scene::active`; #1547).

iOS frames go to the GPU without copying (the framebuffer IOSurface is sampled directly). Android
frames stream from the emulator's display socket. The canvas shows the device alone. Everything
about it that is data is a pane of the [right sidebar](#the-right-sidebar): its [tools](#tools-pane)
(the same on iOS and Android), its log, its [network](#network-requests), storage,
processes, preferences, databases, certificates and memory.

## Environment effects

The 3D view can light the device's glass the way a real setting does (#1378): the sun, the sky and
the ground reflected in the cover glass, the sun's glint washing out contrast where it lands, rain
on the glass, and the hand's slow sway moving all of it. The live frame stays the device's own
under the glass: `screenshot`, streams and recordings never have the effect, and taps and the dev
overlays work through it (below). With no environment the glass is what it always was, and a face-on
view is still the flat view's pixels.

Set one with the API's `environment` (the CLI, MCP and the desktop all read the same saved
setting, `<state dir>/environment/<device>.json`; the window picks a change up within half a
second):

```json
{"method": "environment", "params": {"device": "A1B2…", "name": "daylight", "time_of_day": 16.2, "heading": 31, "coating": "anti_reflective", "brightness": 0.4}}
```

`name` sets a place (`daylight`; `off` clears it) with its own time and weather; the other
parameters override the saved one. `time_of_day` is hours, `weather` `clear`, `overcast` or `rain`,
`intensity` scales every light, `heading` turns the user from facing away from the sun (degrees),
`coating` is the cover glass (`glossy`, `anti_reflective`, `matte`), `brightness` the screen's own
light (0 to 1) and `render_quality` pins `low`, `medium` or `high` (`auto`: follow the frame time).
`--scene environment`, `environment-glare`, `environment-coated`, `environment-rain` and
`environment-low` and `environment-medium` render headless snapshots of them.

### Case color and environment picker (#1471)

While the 3D view shows a body, a **Look** button over the stage's bottom-right corner opens a panel
(`desktop/src/look.rs`). **Case** has a swatch for each finish the body is sold in
(`sim_body::finish`: an iPhone's, a Pixel's, an Apple Watch's or Pixel Watch's case, an iPad's),
the body's own (the default, so nothing changes until you choose) and a `#rrggbb` field. The choice
is the API's `device_finish`, saved per device under `<state dir>/finish/` (private files), so the
CLI (`simee finish <device> deep-blue`; `simee finish --body <device type>` lists that type's colors
and `simee finish --bodies` the device types, no device needed), an agent and the
panel set the same thing and it survives a relaunch. It changes how the device is drawn, never its
frames. **Environment** picks off or one of the environments (a chip each) and steps its time of day, sun angle
(`heading`), cloud cover and render quality: the API's `environment`, saved per device. Both are per
device, so every window showing a device agrees: every split pane (#1460) is lit by its own device's
environment ([desktop-split-view.md](design/desktop-split-view.md#3d-panes-1460)), and a split view's
panes and pop-out windows' 3D panes each draw their own device's case color (#1457, #1515). The body a
color is checked against is the one drawn: `sim_body::body::for_listed` decides it for the window and
the API alike, from the device as listed (an Android device's own AVD screen only while it runs).
Scenes: `finish-black`, `finish-white`, `finish-lavender`, `finish-custom` and `look-environment`.

**Direct sunlight** (#1379) is the `sunlight` environment: the device held steady at the reading angle
under a clear afternoon sun, with `time_of_day` sweeping the sun's elevation and azimuth, `cloud_cover`
(0 clear to 1 overcast: the sun's disk dims with the square of the clear share, the sky blends toward
the overcast one), `tilt` (the lean back, degrees; from a face-on viewer the glass mirrors the sky at
twice its tilt, so the glint lands when the tilt is half the sun's elevation), `roll` and `polarized`.
Polarized sunglasses pass 45% of the reflected light (the share a glass reflects is largely
s-polarized) and, because a screen emits polarized light, cos²(roll) of the screen's own: all in
portrait, the 3% floor in landscape (Malus's law). The HUD's third line and the API's
`contrast_ratio` are the screen's white to black as the viewer reads it: `(white + reflected) /
(black + reflected)` with the glass's reflection from a face-on viewer at the screen's center and a
1000:1 native panel; against WCAG's 4.5:1 for body text and 3:1 for large it says `readable`, `large
text only` or `washed out`. It is an estimate of one viewing direction, not a photometer. Dragging the
tilt in the window isn't built; set it through the API. Scenes: `sunlight-noon` (the glint),
`sunlight-golden` and `sunlight-overcast`. The effect is the same shader pass as the starter, with
two more uniform values, so it adds no per-frame allocation, upload or recompile; a held pose also
means nothing redraws while it is still.

**Night city lights** (#1380) is the `night_city` environment: a phone held in the hand on a city
street at 22:00, the glass mirroring the street's lights. Every light it mirrors is far from the
screen the eyes are focused on, so it is out of focus: a disc whose angle is the pupil's diameter
times the defocus in diopters (Thibos et al.; Sprague et al., "The natural statistics of blur", JOV
2016). A dark-adapted 6 mm pupil focused at 35 cm blurs anything past a few meters to nearly one size
(0.0166 rad across at 12 m, 0.0170 at 200 m), which is why a phone's reflections at night are rows
of equal discs. The lights: two streetlights overhead (a 4000 K LED head at 12 m and a 2100 K sodium
one at 20 m, about 1e5 cd/m² at the lens, defocused with their light kept); a field of distant
lights up the facades (warm windows, white LED streetlights, pink and cyan neon signs; a median of
300 cd/m², the ILP's PLG05 night limit for a sign in a city center, over three decades, so most are
faint and a few blaze); and cars passing on the street below the eye, headlights in the near lane
and taillights in the far one. The sky is the city's glow (0.02 cd/m² overhead, 0.15 at the
horizon's light dome, 3000 K), the ground the lit road (1 cd/m², EN 13201's M3 class), and the
lights come on through dusk (off with the sun up, fully on at the end of civil twilight). The stage is
exposed for an eye adapted to the street, so it reads dark and warm. With no `brightness`, the
screen is dimmed for the night (0.15, about 35 cd/m² at white). The HUD's third line and the API's
`surround_ratio` are the screen's white against the street it is read in, rated by IES RP-1's
luminance ratios: `balanced` within 3:1, `comfortable` within 10:1, `glaring` past it. That is where
dark mode, Night Shift and Extra Dim matter: set them on the device and lower `brightness` to match.
Quality low draws the field's discs flat; medium adds the streetlights, the cars and a few blinking
signs; high adds each disc's brighter rim (the eye's spherical aberration) and its colored fringe
(the eye's chromatic aberration: red's disc smaller, blue's larger). Each disc is one cell's lookup
(a light's center keeps inside its cell), so the cost doesn't grow with the number of lights. The
lights are fixed data in `sim_body::environment::city` and the shader is `player/scene/src/environment_city.wgsl`.
The street behind the device isn't drawn: the stage stays one color, as for the other environments,
and the bokeh is in the glass. Scenes: `night-city` (the reading angle at 3/4), `night-city-street`
(held upright, face on: the street and its cars), `night-city-low` and `night-city-dim` (the screen at
its floor).
**Forest hike** (#1381) is the `forest` environment: a trail at 13:00 under a broadleaf canopy
(`sim_body::environment::FOREST_CANOPY`), read while walking. The leaves hide 88% of the sky (a
closed canopy's sky view, as hemispherical photographs measure it, is 5-20%), so the glass mirrors
mostly them, lit green from above, with the trunks and understory at the horizon and a dim forest
floor; the stage takes their green. The sun's full light reaches the device only through the gaps:
each is a pinhole that throws an image of the sun's 0.53° disk, the gap's height / 108 across (Smith
et al., 1989, *Ecology* 70: "Penumbral effects on sunlight penetration in plant communities"), so a
canopy 12 m up throws sunflecks about 11 cm across, a phone's size. Where one lands the sun glints in
the glass and lights the screen's surface, whose diffuse reflection, ρE/π with ρ = 1% for a phone's
front stack, lifts the blacks as a bright patch: at the default brightness the HUD's third line and
the API's `shade_contrast_ratio` and `sunfleck_contrast_ratio` read readable in the shade and washed
out in a fleck (`Resolved::dapple_contrast`, the same face-on estimate as sunlight's). The flecks
are an animated projected pattern, not geometry (the light-cookie technique): value noise over an
integer hash, so every GPU draws the same pattern, thresholded at the canopy's open share and
carried down the screen at the walk's 1.1 m/s with the wind drifting it. The device sways with a
walking hand (`MotionKind::Walk`: a bob per step at 1.8 steps a second, a roll and turn per stride,
over the hand's slow drift). Quality: `low` draws one layer of leaves with hard edges, `medium` adds
a second, smaller layer that sways on its own and the penumbra at a gap's edge, `high` a third of
fluttering single leaves. `cloud_cover`, `time_of_day`, `heading`, `brightness`, `coating` and
`polarized` apply as elsewhere; the canopy itself isn't a parameter yet. Not built: a textured
background (the stage is the forest's light as one color, the extreme of a camera's defocus) and the
pattern's size on a screen other than a phone's (it assumes a 7 x 15 cm screen). The shading is
`player/scene/src/environment_forest.wgsl`. Scenes: `forest`
(a fleck across the screen's lower half, its top in shade), `forest-low`, `forest-overcast` and
`forest-walking`.

**Highway drive** (#1382) is the `highway` environment: inside a car, for a CarPlay or Android Auto
head unit in its dash or a phone in a mount (scenes `highway-day`, `highway-night`, `highway-rain`
and `highway-mount`). The device is mounted leaning back 12° and jitters by a fraction of a degree at
the two peaks measured in cars, the body's bounce near 1.2 Hz and the wheels' hop near 12 Hz. Like a
hand's sway, the jitter moves the light over the glass, never the drawn body, so taps and overlays
stay exact. The road (`Drive`: 30 m/s along curves of a few hundred meters' radius at the tightest)
turns the car, and that turn carries the sun round the sky: with the default heading the afternoon
sun is over the driver's shoulder, and the curves sweep its glint on and off the glass. The HUD's
contrast line follows it. Inside the cabin the glass mirrors the world only through the windows (the
band between the belt line and the roof, `cabin_open`), through tinted glass that passes about half the light (a windshield passes 70-80%, rear privacy glass 20-35%). Elsewhere it mirrors the dark cabin at a
twentieth of the sky's light, so a noon sun over the roof casts no glint. After dusk
(`Resolved::night`, from the sun's elevation through civil twilight) the screen drops to a head
unit's night brightness (0.12 of the slider, about 24 nits) unless `brightness` is set, and the
cabin's ambient strip comes on. `weather: rain` darkens and cools the light as it does elsewhere,
but the rain falls on the windshield: the device's glass stays dry. The shading is
`player/scene/src/environment_highway.wgsl`.

The windshield shows the road as a pseudo-3D background, not a 3D world: each row below the
horizon is a distance (z = eye height × focal length / rows below the horizon, the classic
racing-game road), so 12 ft lanes with 10 ft dashes in a 40 ft cycle (MUTCD 3A) stream past. The
curve is a lateral offset growing with z², and the tree line and the median's light poles are tested
per pixel on a line at a fixed lateral distance. At night, oncoming headlights grow and flare over
the median, taillights glow ahead, the poles' lamps light, and passing headlights sweep light
through the cabin. In the rain, wipers sweep about 43 times a minute and water builds up as drops
between their passes; each drop shows the lights spread wide. By day the windshield reflects the
dash, and at night the head unit's glow. Low draws the sky, hills, road, one oncoming car, the
wipers and the rain's haze. Medium adds the tree line, the poles, the car ahead, a second oncoming
car, drops and the light flickering through the side windows. High adds a second octave of hills,
a third car, headlight flares and drops blown up the glass. The windshield is the cabin's own pane
(`windshield_view` in `player/scene/src/environment_highway.wgsl`; with any other environment it shows the
cabin's soft sky as before). A phone in a mount gets the drive on its glass but no road behind it: the stage stays a
color, as with every environment.

**Jogging** (#1383) is the `jogging` environment: a run on a wooded trail on a clear morning, reading
a phone held at the chest or glancing at a watch. The motion is `sim_body::environment::jog`'s `Gait`:
- **Cadence** is steps a minute, 170 unset (`cadence`, 120 to 220; recreational runners land near
  160-170 and trained ones near 180). The device bobs once a step (cadence / 60 Hz, 2.8 Hz at 170)
  and sways, rolls and yaws once a stride (two steps, half that). The trunk's own vertical
  oscillation is 6-10 cm a step, but the hand follows the trunk and the eyes stabilize on what they
  read, so what is left between the eye and a phone is about 12 mm of bob, 8 mm of sway and a few
  degrees of pitch and roll, round a lean of 35° (held lower than when standing).
- **Hold** is `hand` or `wrist`; unset, the desktop follows the device (a watch on the wrist,
  anything else in the hand) and the API's answer assumes the hand. A watch is raised and its wrist
  turned toward the eye for a 3 s glance every 8 s (half a second each to raise and lower it);
  between glances the arm swings at the stride with the face turned toward the body, and the bob and
  sway are several times larger.
- **Light**: speed is cadence times a 1 m step, and tree crowns about 7 m apart throw shade, so the
  sun's disk reaches the glass in clearings and not under the trees. The glint and the HUD's
  contrast line follow it (`sun` or `shade`, and for a watch `glancing` or `arm swinging`).
- **What moves**: the 3D view rides with the eye held on the screen, as a reader's does. The drawn
  device stays put, so taps and the dev overlays stay exact, and the trail behind it moves the other
  way (the device's offset over a 30 cm view, rolled by the gait's few degrees) and streams toward
  the viewer. Motion blur is the world's streak over a 1/60 s exposure, drawn only on the trail; the
  screen is never blurred. A device carried through a place stands on no floor, so the floor's shadow
  isn't drawn. The backdrop is a second pipeline in the scene pass (one triangle over the target,
  before the body, with no depth): low takes one sharp sample with flat foliage and ground, medium
  averages 4 samples along the streak and adds their texture and the shade's dapples, and high takes
  8 and sweeps the shade's edge across the glass. The governor meters it with the rest of the pass.
- **Pause**: `motion_time` (seconds) freezes any motion at that moment, `paused: true` freezes it (at
  0 s unless `motion_time` says) and `paused: false` runs it again. The Look panel has a **Pause**
  button that holds the moment the view shows and a **Cadence** stepper. A paused moment keeps its
  streak, so a snapshot shows how the trail smears at that phase. Running, the view redraws every
  frame without rebuilding the window's tree (the HUD's words change once a second).
- **Reduced motion**: when the system or the app asks for reduced motion, every environment's motion
  (the run, the forest's walk, the daylight hand's sway) stands still where it is, as a pause holds
  it, in the window's scene and in every split pane and pop-out lit by its own device's, and carries
  on from there when it is turned off.
- **Uniform slots**: jogging's two vec4s are the first two of the shared block `fr.env_extra`,
  tagged `fr.env_kind.x == JOG_KIND` (`player/scene/src/environment/jog.rs`'s `KIND`; the shading is
  `player/scene/src/environment_jog.wgsl`). The test that checks every preset tags the block with its own
  `KIND` and writes only its own share of it has its row.

Scenes, each paused at a fixed moment: `jogging` (phone, mid-run in the sun), `jogging-shade` (under
the trees), `jogging-low` (quality low), `jogging-watch` (an Apple Watch raised for a glance) and
`jogging-watch-swing` (between glances); `jogging-moving` runs, for `--frames`. The frame time at 60
fps on an M1 is not measured yet (docs/benchmarks.md "Not yet measured").

**The model** (`sim_body::environment`; the shader is `player/scene/src/environment.wgsl`). Light is in
physical units: the sun in lux (about 100,000 at noon, 400 at sunrise, from the elevation and hour),
the sky and ground in cd/m², the screen's own light in cd/m² too (2 to 1000 nits by brightness), so
"the screen at 40% in full sun" is a contrast ratio, `(white + reflected) / (black + reflected)`,
not a look. The glass reflects with Schlick's Fresnel term: F0 = 0.04 for bare glass (refractive
index 1.5), 0.01 for an anti-reflective stack. A glass's roughness blurs the sun's 0.53° disk into
a Gaussian lobe, so a glossy screen has a hard glint and a matte one a broad haze. The user's body
hides the face-on direction from the glass (a head and shoulders at reading distance), as it does
outdoors. The device is held leaned back 25°, and a sum of slow sines sways it; the sway turns the
glass in the fixed world, never the drawn body, so `pick` and the overlays, which are Rune layers
over the slot, stay exact. Not modeled yet: the eye adapting to a bright scene, the body's own reflections and a background beyond a sky-tinted
stage (each later environment, #1379-#1383, adds its own).

**Quality and the budget.** Each level sheds work in `environment.wgsl`. `low` draws a plain
sky gradient and the sun's lobe where it is bright, with no ground edge, no blur of the sky, no
viewer silhouette, no lamps and no rain. `medium` adds the ground, the rough glass's blur of the
sky, the viewer, lamps and drops on the glass; `high` makes the drops slide and adds the sun's
scatter halo (#1480): dirt, the coating and the pane's micro-roughness send a small share of the sun
into a wide tail that the Gaussian lobe can't draw, so on `high` the glare lifts the blacks around
the glint, in daylight too (a test checks that medium and high differ in the
`environment-medium` and `environment-glare` snapshots). Behind the device, the backdrop takes 1,
6 and 12 samples of the blur at low, medium and high (a runner's trail 1, 4 and 8 along its
streak), and a lit night city draws its street's lights at low, adds the cars at medium and the
farther blocks' lights at high, so every environment costs more at each level than the one below;
a test counts each level's backdrop work for every preset and checks the shader's counts (#1480). The Fresnel term is
Schlick's with the fifth power by multiplication, and the sun's lobe is skipped past 40 σ² (about
e⁻²⁰ of it), at every level. The governor (`sim_body::environment::Governor`) steps down at once
when the slowest 5% of the last 60 frames pass the 60 fps budget (16.7 ms, 10% slack, since a
display's refresh rounds a frame up) and up only after 300 calm frames, never right after a step
down. It is fed what the frame cost to make (#1479): the slower of the CPU time to encode the scene and
the scene pass's GPU time, which a pair of timestamp queries meters where the adapter has them
(`player/scene/src/gputime.rs`; read back a frame or two late, nothing waits), else the frame interval when
that ran past the budget: the interval alone is never under the display's refresh, so on a 60 Hz
display it could not show the headroom a step up needs. A climb that has to be undone soon after
doubles the calm the next climb waits for (300 frames, up to 2400), so a scene that doesn't fit a
level retries it ever more rarely instead of every ~900 frames, and a climb that holds for 1200
frames forgets the penalty. The governor starts again at `high`
when the environment, its on/off state or the device changes. A pinned `render_quality` is never
moved, and a frame whose lit scenes all pin theirs doesn't feed the governor. A frame counts when
the main window asked for it at once after the last one (a sway, a lit split pane's sway, a camera
move or a hinge's motion: `sim_body::environment::Cadence`), however long the gap, so a software
renderer a second a frame steps down; a gap of 250 ms or more that nothing asked for is a still
scene waking and doesn't count, and a frame with nothing lit starts the next run over (#1520). A small HUD in the stage's bottom-left corner, above a foldable's hinge controls when they
are shown, while an environment is on in the 3D view, shows the frame time (average, p95, fps),
the quality, the CPU time to encode the scene and, where metered, the scene pass's GPU time. The frame time is the gap between the scene's
draws, so it reads only while something animates (the hand's sway does); a still scene draws
nothing. The sway redraws the scene from a timer without rebuilding the window's UI, and the
HUD's words change once a second. Between those samples a frame allocates nothing: metering it
(the governor, the frame-time rings, the p95, sorted on the stack) and the window's poll, apart
from the wake list Rune's own `Tx` allocates. Two tests count every allocation on their thread
(`allocation-counter`, a test-only global allocator), so a change that adds one fails (#1440).
The saved settings' file is `sim-api`'s `EnvironmentStore`:
`sim-core` does no file I/O. Measurements: [benchmarks.md](benchmarks.md#desktop-environment-effects).

**The frame log** (#1384). `SIMEE_FRAME_LOG=<file>` makes the window (live or headless) append a
JSON line for every metered frame of the 3D view: `interval_ms` (null when frames are more than
250 ms apart: a still scene waking, or a software rasterizer that slow, and then the governor is
not fed), `cpu_ms`, `gpu_ms` (the scene passes' timestamp queries whose readback arrived that
frame, summed over split panes), `render_ms` (what the governor was fed), `quality` and `pinned`.
A `step` line records each change the governor makes (`from`, `to`, and the frame cost that ended
the window), a `reset` line each time it starts over at `high`, and an `adapter` line names the
GPU, its backend and whether it has timestamp queries (without them no `gpu_ms` comes). With the
log on, the 3D view is metered with no environment too, for the baseline. The line is written
after the frame's CPU time is taken. To read a live window's governor:
`SIMEE_FRAME_LOG=/tmp/frames.jsonl cargo run --release`, then
`python3 -I scripts/bench/environment.py steps /tmp/frames.jsonl`.

`--scene environment-bench` draws the environment `SIMEE_ENVIRONMENT` holds (the saved settings'
JSON, `{"name": "daylight", "quality": "low"}`, or `off`; a key the settings don't have, such as
the API's `render_quality`, is refused, exit status 2) on `SIMEE_BENCH_DEVICES` phones (1 to 9,
split panes in a square-ish grid) in the 3D view, the hand's sway running.
`simee-desktop --list-environments` prints the presets it can draw.
`scripts/bench/environment.sh` runs it over every environment and quality
([benchmarks.md](benchmarks.md#desktop-environment-effects)).

**Adding an environment** is a module of its own (#1766): `sim_body::environment::<preset>` with
its `PRESET` (its time, weather, coating, lamps and motion) and a test, one sorted line in
`PRESETS`; its headless scenes in `desktop/src/scene/envfx/scenes.rs`, one sorted line each in `SCENES`;
if it needs uniforms of its own, `player/scene/src/environment/<preset>.rs` with its readout, a `KIND`
and a `pack` that tags and fills the shared block (`fr.env_extra`,
`EXTRA_VEC4` vec4s; one preset applies at a time, so no other preset's slots move), one sorted line
in `pack`; and its shading in `player/scene/src/environment_<preset>.wgsl`, one sorted line in gpu.rs's
`SCENE_WGSL`, read only under its `<PRESET>_KIND`. The glass every environment shares is
`environment.wgsl`. Keep what it draws behind the quality levels, and measure it against the budget
before it merges: `scripts/bench/environment.sh`
picks a new preset up with no change (`--environments <name>` for it alone).

## Window layout

The window is seamless, as Claude desktop is (`desktop/src/panes.rs`, #607). There is no title
bar across it: the device list on the left, the stage in the middle and the panel on the right
each run from the window's top edge to its bottom. On macOS the content fills the window under a
transparent titlebar, and the traffic lights sit centered in a 40-point top area that every column
has. The columns are told apart by their tone (the panes a step lighter than the stage in the
dark theme) and a hairline on each pane's inner edge, never by a horizontal line.

The stage's toolbar (the device's name and its actions menu, Boot, the device's buttons, the 3D
cube) floats in the stage's top area on the stage's own background, with no border under it, and
the device is centered in the space below it, so the toolbar never covers it. Device buttons that
don't fit go into a … menu at the toolbar's end. The 3D toggle always stays.

The empty parts of every column's top area move the window, and a double-click there zooms it as
the system's titlebar setting says; the buttons in those areas still take clicks. That holds with
the admission sheet or the New device sheet up too: each has a top band of its own that moves the
window. On Windows the top area is the title band, 48 pt tall, with Rune's caption buttons at its
right and the menu bar in the stage's band ([desktop-windows.md](design/desktop-windows.md)). On
Linux the window keeps its native frame, and the top areas are plain rows under it.

### The right sidebar

The right sidebar is a host for the device's data panes, one at a time (`desktop/src/sidebar.rs`,
#662). The canvas shows the device alone, and keeps room above it for a framerate HUD. Nothing
opens in the canvas, ever.

**The tab bar** at the sidebar's top has a tab per pane, each with its icon and name, and an
indicator that slides to the selected tab. With room every tab is named; narrower, only the
selected one keeps its name; narrower still, the tabs that don't fit go into a … menu at the bar's
end, and the selected tab always stays on the bar. The selected pane fills the sidebar below it.

**The panes**, in this order, the same on iOS and Android:

| Pane | Shortcut | What it shows | iOS | Android |
|------|----------|---------------|-----|---------|
| Tools | ⌘⌥1 | the device's summary and controls | overlays, accessibility, hardware, audio, biometrics, status bar, location | the [Tools pane](#tools-pane) (sections of the API's tools), and the log's last four lines |
| Logs | ⌘⌥2, ⌘⌥L | the device's log | the unified log's last 30 s or 2 min | the guest's console and logcat |
| Network | ⌘⌥3, ⌘⌥N | shaping at the top (presets, "Shape every process" on iOS, what shapes it now, the busiest processes' traffic), then [one row per request](#network-requests) | sockets, and requests through the shaping proxy | sockets |
| Storage | ⌘⌥4 | app containers by size, with clear | and a test push and Finder | |
| Processes | ⌘⌥5 | CPU and memory, with terminate | | |
| Preferences | ⌘⌥6 | an app's stores and keys, edited in place (strings, numbers, switches), live | user defaults and app-group suites | empty: the API's Android backend is #179 |
| Database | ⌘⌥7 | empty: the SQLite browser is #185 | — | — |
| Certificates | ⌘⌥8 | the device's trusted CAs (`certs`): whether it trusts this host's simee inspection CA (**CA in Settings** opens the Settings window's Network page, where the CA itself is), the CAs added to it with Remove (asks first), then the system's; Install takes a PEM or DER file's path | the trust store's added roots and the runtime's own | the store apps read and, with root, the user store; Install's System or User |
| Memory | ⌘⌥9 | the memory tools on a process (leaks, heap, regions) | `mem_leaks`, `mem_heap`, `mem_vmmap` on an API lane of their own, so a run of up to 2 minutes never holds up the other panes' listings; `mem_artifacts` lists the dumps and reports kept for the device | the same on both platforms |
| Camera | — (its tab, the … menu or an Android camera tool chip) | each camera's linked source, with [previews](#camera) | back and front independently | back and front independently |

A device the stock emulator runs has no screen here, but its Logs, Processes, Network, Accessibility and other adb-backed panes load as for any running device. Camera, Performance and Storyboard need simee's own emulator: they say so and offer Restart with simee, as the stage does.

The Accessibility pane has the device's screen reader over its tree (#673), on both platforms: a switch for TalkBack or
VoiceOver, **Previous** and **Next**, which are the reader's own gestures (`screen_reader_nav`), **Activate**, which is TalkBack's double
tap on Android and the accessibility activate action on iOS (the double tap there only when the app refuses it), and what the
reader says of the element it is on, composed from the element's label, value, state and role. The buttons are dimmed while the
reader is off. A move that finds the end of the screen, and a focus that can't be read, say so there.

After a move the element is outlined on the device's picture (#6047), flat or in the 3D view, with a wide orange border; the
tree's own outline of the hovered or selected node is a thinner blue one, and on one element both show. The box appears once the
pane's feed of the screen (`watch`) has the element at the place the move answered, so it can come up to about half a second and
one read later. It goes when the reader is turned off in the pane, a move fails or lands on an element with no box, the device or
the pane changes, the picture turns or folds, or the feed shows another screen: anything in the tree but the status bar that
changed, 3 s or more after the move; until then the change may be the move's own, and the box stays with its element. A screen
that keeps changing (a timer) therefore loses it after 3 s. What it can't notice: a change that isn't in the accessibility tree,
VoiceOver's focus moved by hand (only Android's feed says where the focus is), and the reader turned off outside the pane until
the pane reads it again (Reload). With the feed failed, or for an element on a display other than the device's first, nothing is
outlined.

A pane whose data a platform can't supply yet still shows, with an empty state that says what's
coming and why, its issue in the tooltip. A pane with no running device on the stage says what
to do (select one, boot it, or that it's out in its own window).

[Frame rate](#frame-rate) (⌘⌥F) isn't a pane: it is a HUD pinned inside the stage's corner, over
the device, never the sidebar, and it takes no input.

**Choosing a pane:** its tab, the … menu, ⌘⌥1 to ⌘⌥9 (the tenth pane, Camera, has no digit), ⌘⌥L and ⌘⌥N, the View menu's Logs and
Network, an Android tool chip, the Android Tools pane's log button, or the stage toolbar's Logs
button (pressed again, it goes back to the pane before). Choosing shows the sidebar if it is
hidden. Resources isn't a pane, nor in the right panel at all (#701): its toggle at the bottom of
the device list and ⌘⌥R turn the list into [resource mode](#resource-mode), and leave the panel's
pane on screen.

**Loading:** only the pane on screen loads, when it comes on screen. The Network pane lists again
every 2 seconds while it shows in a visible window, and Preferences asks `prefs_watch` for changes
as often while an app is picked; another pane, a closed sidebar or a
hidden window asks for nothing and schedules no wake. The Camera pane lists on opening and every 5 seconds, and captures its previews only while it is on screen ([Camera](#camera)). A `prefs_watch` that fails backs off (4, 8,
16 … seconds, at most a minute), says when it tries again, and Reload tries at once. The
Preferences feed is released (`prefs_watch {stop: true}`) as soon as the pane hides, another app
is picked or the device changes, rather than running on for its 5 idle minutes.

**Tabs and screen readers:** each tab bar (the sidebar's and the request detail's) is a tab list
whose selected tab is announced as selected; the arrow keys move between its tabs. At the
sidebar's 280-point minimum the request detail's tabs wrap onto a second line, and a long URL or
host breaks inside the word, so nothing runs past the window's edge.

**Width and persistence:** the sidebar's width is the inspector's: 440 points by default, the
Network table's columns on two lines a row (narrower than 380 points, that table scrolls
sideways), 280 at least and 1100 at most, wide enough for the whole table on one line. The window opens 1340 points wide (100 more than
before the panes), and a fitted window budgets the panes as they are: a landscape tablet, whose
fit is capped at 1440 points for a laptop's display, gives its screen what the panes leave, which
at the 440 default is 728 points (about 12% less than the 828 before #662). Narrowing the sidebar
to 340 gives the screen its 828 back, and hiding it (⌘⌥I) gives it 1168; other devices' windows
widen or narrow with the panes instead. The selected pane is saved per window (`pane`
in the settings file; each pop-out's in `popout_panes`, by device). A settings file from before
the panes chooses the pane its stage split showed (Logs or Network), else its panel section
(`last_tab`), else Tools, and opens nothing; a pane name this build doesn't have (`resources`) is
Tools. The old `split` and `popout_splits` aren't written again.

The headless scenes: `pane-<pane>` for each pane (`pane-tools`, `pane-logs`, `pane-network`,
`pane-storage`, `pane-processes`, `pane-preferences`, `pane-database`, `pane-certificates`,
`pane-memory`, `pane-camera`), each with `-light`, `-android` and `-android-light`; `network`, `network-light`
and `network-android`; `camera-blocked` (the Camera pane with the permission denied); `sidebar-narrow` and `sidebar-narrow-menu` (the … menu) and `sidebar-wide`.

### Camera

The Camera pane (`desktop/src/camera_tool.rs`, #324) links the selected device's back and front
cameras to a source (#319), the same on iOS and Android, with a look at what the device gets. It
is one row in the sidebar's pane table and a `PaneId`, with a body for a pop-out's own sidebar;
everything it does is the API's `camera_sources`, `camera_links`, `camera_link` and
`camera_unlink`, each naming the device.

- **This device:** the back and front cameras, each with a preview of the source the device gets,
  its name, its state (`linked`, `saved`, `relinked`, `permission missing`, …, with the API's fix
  in the tooltip) and an unlink button. Each camera links on its own on both platforms (#691);
  under an AVD's cameras a note says an unlinked one is the AVD's own.
- **Sources:** the host's cameras (virtual ones, such as OBS Virtual Camera, badged) and the
  synthetic kinds that need no argument (test card, QR code, text, solid color), as thumbnails.
  A source's caption links it to the camera the "Link to" switch names (Back, Front or Both); the
  caption also says which cameras of this device use it. A listing that fails shows its error
  with Retry.
- **Drag and drop:** drag a thumbnail onto the device to link it to the camera the "Link to" switch names (Back by default), or drop an image
  (PNG, JPEG) or, on macOS, a movie (MP4, MOV, M4V) from Finder on the device: the device is
  outlined while the drag is over it. Rune's drag and drop carries files between apps and has no
  payload inside a window, so the thumbnail drag is a pointer drag released over the device's
  rect (the main window's; in a pop-out a caption links, and a file dropped on the device does).
- **Previews:** one capture per source in the app (the hub of `simee-camera`), on a thread of
  its own because opening a camera can take a second, asleep while nothing is wanted. A thumbnail
  asks for 1 frame a second at 192×120; a source a camera of this device is linked to, 5; a
  change of rate subscribes before it lets go, so a webcam stays open across it. **Capture runs
  only while the pane is visible:** on every poll of a window, with or without a device, the
  previews run only if the Camera is the pane on screen, the window is visible (not hidden or
  minimized) and a device is running on its stage; another pane, a closed sidebar, a hidden window or no
  device releases every camera, so a webcam's light is
  on only while it is being looked at. A pop-out has its own pane, model and captures.
- **Permission:** the previews use the app's own camera permission, which is also what the API's
  links need. When it is not determined the pane has an "Allow camera access" button (the one
  explicit prompt); denied or restricted, an "Open Camera settings" button and the fix. No webcam
  is opened or drawn until it allows.

### Logs

The Logs pane shows the device's log in whichever window has the device: the main window's sidebar,
or the device's own pop-out. On iOS it is the unified log, loaded by its Last 30s and Last 2m
buttons, then followed while the pane shows (#4020): every 2 seconds a `logs` read of the device's kept
stream (`stream` on, the last 15 s) adds the lines the pane doesn't have, and Last 2m is more history,
not a reload. The Processes pane and iOS's Memory pane read the process list again every 2.5 seconds
while they show, keeping the rows in place (an ended process leaves, a new one goes last); neither
counts as busy, and a failed read marks the list as stale. A pane that isn't on screen reads nothing. On Android it is the guest's console (its critical lines) and logcat (info and up), kept
current (`desktop/src/debug.rs`, #656): the window asks the API's `logs` method with `stream` on its
own API lane, for its own device, and again every 2 seconds while the pane shows, so a pop-out reads
the log of the device it shows while the main window reads another's, and two Android devices in
two windows each stream their own at once. The API keeps one `adb logcat` per device, reached for
any running device, not only one booted from here. A device adb can't read, or one whose stream
hasn't printed anything, answers from the files emu writes on every read (the last boot's too), so
a poll never gets an empty log; a stream that prints nothing for 10 seconds is stopped. Nothing is
asked for while no pane shows the log, and the API stops a device's `adb logcat` once nobody has
read it for 30 seconds. The main window also reads while the Android Tools pane shows its last four
lines of the log.

**Reading it** (`desktop/src/logs.rs`, #1468; the line parsing and the find in
`sim_core::logview`): both platforms' lines are in a monospaced font, so columns line up, one line to
a row with no ellipsis. The pane scrolls both ways and follows the newest line; a line's time and
level sit in a gutter that stays in view while the rest scrolls sideways. **Wrap** (off at first)
wraps long lines to the pane instead. Each line is colored by its level (logcat's V, D, I, W, E, F;
the unified log's Default, Info, Debug, Error and Fault), and the **find box** marks its matches
and says how many lines match: plain text, or a regex with `.*`, and `Aa` for case. **+ Rule** keeps
the find as a highlight rule in the next color; a press on a rule's chip removes it. Wrap, the
options and the rules are kept per window in the settings file (`logs`, and `popout_logs` by
device); the text in the find box is not. Only the rows in view and a little past them are built
(Rune's `virtual_rows`), what is read from the log is worked out once per change of it, not per row
or frame, and the log's 300-line window and its refresh are as they were. The headless scenes
`logs-wrap-off`, `logs-wrap-on` and `logs-highlighted` (each with `-light`; `logs-highlighted-ios`)
draw them.

### Network requests

The Network pane's requests stream (`desktop/src/requests.rs`, #641) lists one row per request
or connection simee can see on the device, oldest first, following new rows at the bottom, under
the pane's shaping controls. It lists again every 2 seconds while the pane is on screen in a
window on screen; otherwise it asks for nothing.
Its rows and columns follow AutoMobile's desktop network table:

- **Columns:** Time, Method, Status, Host, Path, Size (sent and received), Duration, App, Category
  and Error, on one line where the pane is wide enough for all of them (1074 points). In a
  narrower pane (the sidebar's 440-point default) each row takes two lines: Status, Method, Host
  and Path, then Time, Size, Duration and App; Category is the tabs' and Error the row's tooltip
  (#803). The table scrolls sideways when even that doesn't fit, its header stays on top, and
  the status is colored by outcome: green for 2xx or a request that went through, yellow for
  3xx, red for 4xx, 5xx, 0, a refusal or a failure.
- **Around it:** a search over host, app, method, status and error; category tabs with counts
  (All, HTTP, HTTPS, SOCKS, DNS, TCP, UDP), marked while a category has rows you haven't looked
  at; "No network activity captured on this device" with nothing yet; and the listing's error with
  Retry.
- **Export** (#710), at the end of the category tabs, saves the proxied requests as a HAR 1.2 file
  on the Desktop (`simee-network-<ms>.har`, mode 0600) through `network_har`, which a browser's
  network panel opens; the status line says where, how many requests, and what the file is
  missing (flows the log had already dropped, tunnels it couldn't decode). Credential headers read
  `[redacted]` and bodies are left out. `network_har` with `bodies: true` or `reveal: true`
  writes them, but only the process that holds the proxy answers it: `simee call` reaches the
  default socket, not this window, so send it to the window's own socket, `$TMPDIR/simee-desktop.sock`
  (`/tmp/simee-desktop-<hash>.sock` when that path is too long for a socket; or `$SIMEE_SOCKET`, which the window and `simee call` both read: set it the same for both, or pass `--socket`).
- **Detail:** selecting a row opens its detail under the table, with the tabs Overview (method,
  status, outcome, URL, host, path, start, duration, error, request and response size, app,
  process id, protocol, content type, time to first byte, how inspection saw it, category, local
  and remote ends, and the API method it came from), Headers (each side's `name: value` lines),
  Request and Response (the body: JSON pretty-printed in the server's key order, an image drawn,
  other text as it is with a copy button (UTF-16 by its mark or charset, Windows-1252 by its charset; the first 64 KB laid out, the copy button takes all, the decoded text kept across redraws, #940; any text type, `+json`/`+xml`, form data, or no type with valid UTF-8; `sim_core::http_body`, #879), binary as its size, with a line giving its type, size, a gzip or deflate
  undone and how much was kept). Bodies load when the row is selected (`network_flows {seq}`).
  Run (replay, #648) sends a decrypted or plain HTTP request again through `network_replay`, from
  the host through the device's proxy (so its shaping applies); a method that isn't safe to repeat
  (anything but GET, HEAD, OPTIONS and TRACE: a POST, PUT, PATCH or DELETE) asks first with the
  window's confirmation sheet, as the server may act on it twice. It shows a Replay Result above the
  original's detail: status, duration, time to first byte, error, response headers and body (or why
  it couldn't be sent: a body cut at the inspector's limit, a request the log no longer has). It is
  dimmed, with the reason, for a tunnel inspection didn't decrypt and for a socket. With no row
  selected it says "Select a request to inspect headers and timing".
- **Mock rules** (#708) are the pen button beside the search: a section under the toolbar that lists
  the device's rules (`network_mocks`: id, what matches, the status it answers, the delay) with Edit and
  Remove, and New. Mock in a decrypted request's detail opens the form filled from it: its method,
  host and path (the query left out), the status and headers it got and its body (open the Response
  tab first to copy the body; a binary or cut body says so). Save adds or replaces one rule (Remove drops one) in the
  list it last read, and sends that list through `network_mock` with the listing as `expect`, so
  rules another client changed since are refused, not overwritten (#1209); Save and Remove stay
  dimmed until a listing has answered, and after one failed. The form's text fields grow to six
  lines and then scroll inside their box, and the fields scroll above Save and Cancel (#1204). Save and Remove ask first with the confirmation sheet (the same class as the API's
  `network_mock`: apps get these answers instead of the server's, and their open connections close).
  An edit changes only the fields the form shows, so a rule with a query match or a rewrite made
  with the CLI keeps them; a rules file the proxy follows is named in the section, and saving replaces
  it with simee's own. A flow a rule decided shows "N mock" in its Status cell and "Mocked by"
  in its Overview. The scene `network-mocks` shows the form.
- **Paused requests** (#709): while Inspect HTTPS is on, the pane reads `network_paused` every two
  seconds, and what the device's breakpoints (set with `network_breakpoints` from the CLI, the API
  or MCP) hold shows in a section above the table: each hold's id, whether it is a request or a
  response, the request (and a response's status), the seconds left before it goes on by itself,
  and Edit, Continue and Drop. Continue lets it go as it was (`network_release {id}`). Drop
  answers in its place, since the proxy can't close a held connection: a held request gets a `502`
  the server never hears of, and a held response is replaced by one. Edit opens a form: a held
  request is sent to the server with the path and headers it says (`rewrite_request`), or
  answered here with a status, headers and body (`respond`); a held response takes a status,
  headers and body (`rewrite_response`). A request's body can't be edited, and the form says so; a
  held response's body isn't listed while held, so Body starts empty and replaces the server's only
  when something is typed. Headers are `Name: value` lines sent as the change from what was held
  (`set_headers`, `remove_headers`), so an untouched `[redacted]` credential goes on as sent; the
  framing headers the proxy sets (length, transfer encoding, Host, connection) aren't shown.
  Releasing asks nothing first: the hold runs out while a question waits. A form whose hold ran
  out, or was let go by another client, closes and says so; a refused release keeps the form as
  typed with the reason. The scene `network-paused` shows a held request and a held response, the
  form open on the response.
- **Inspect HTTPS** (#182) is a chip at the top of the Network pane, beside the shaping presets (its help says
  whether it is on and how many hosts are pinned; while on, or when left over, a line under the
  presets says so). It calls `network_inspect`: the device
  trusts this host's simee CA and its proxy decrypts HTTPS until it is turned off
  ([api.md](api.md#https-inspection-network_inspect)). The desktop changes a device's proxy only when you
  press the chip: it never turns inspection on by itself, not when it starts, lists devices or reloads the pane,
  and when another client turns inspection off it shows off and leaves it. The chip's on press goes out only from a
  state the window has read for that device that says off (#884). The macOS and Linux desktops are built with inspection (#714);
  a build without it says so when pressed. When a simee that exited (a crashed desktop, a
  one-shot `simee call`) left the device trusting its CA or pointed at its dead proxy, the line
  says so and the chip reads **Clean up** (**Clean up HTTPS inspection** to a screen reader), which turns it off from its record.
  The desktop lists requests with `reveal: true`: the person at it sees their app's headers and
  bodies as sent, where an MCP agent's listing has credentials redacted.

The layout, columns, tabs and controls are the same on both platforms, and so are the words for a
field simee can't fill: "—", with a tooltip saying why. What fills each row:

| Field | iOS | Android |
|-------|-----|---------|
| Sockets as rows (`connections`) | each socket with a remote end, by process, while open; closed when gone, timed by when it was last seen | the same, by app; a socket no process could be matched to has no app |
| Proxied requests (`network_flows`) | through the shaping proxy (shaping or Inspect HTTPS on): each plain HTTP request, HTTPS tunnel (`CONNECT`) and SOCKS tunnel; with Inspect HTTPS, each decrypted request instead of its tunnel | with Inspect HTTPS on, the same, through the proxy the guest is pointed at; none with it off: the emulator's NAT keeps no per-flow history |
| Category | HTTP, HTTPS, SOCKS from the proxy; DNS (port 53), TCP, UDP from sockets | the same |
| Status | a decrypted request's HTTP status; else the outcome (ok, refused, failed, open, closed) | the same |
| Host | the request's host; a socket's address (#651) | the same |
| Path | a decrypted request's path and query; — for a tunnel or socket | the same |
| Size | a decrypted request's body sizes; a tunnel's bytes; a TCP socket's bytes (`connections` with `bytes`: `nettop`'s flow); — for UDP (#649) | a decrypted request's body sizes; a TCP socket's bytes (`ss`'s `bytes_received` and `bytes_acked`, acknowledged bytes only; `ss` needs root, so an image without `su 0` shows —); — for UDP |
| Duration | the proxy's; a socket's ≈ time seen open (`connections` has an optional `opened`, which the stream uses as the exact start when a row has it: iOS TCP rows have it, from the kernel's flow statistics; Android TCP rows whose connection crossed simee's NAT, from when the NAT saw its SYN) | the same |
| App | the socket's process; — for a proxied request (#650) | the socket's app; — for a proxied request (#650) |
| Headers, bodies | a decrypted request's, bodies cut at 1 MiB each; — for a pinned or passed-through tunnel | the same (needs a google_apis image) |
| Run (replay) | a decrypted or plain HTTP request, sent again from the host through the device's proxy (`network_replay`); dimmed for a tunnel or a socket | the same |
| Mock rules | the editor over `network_mock` and `network_mocks`; Mock in a decrypted request's detail (live check on a device: follow-up) | the same |
| Paused requests | what breakpoints hold (`network_paused`), with Continue, Drop and an editor over `network_release` (live check on a device: follow-up) | the same |

A pinned host's tunnel shows its refusal in Error and "pinned" in the detail's Inspection line.
Listening sockets aren't rows. The headless scenes `network` and `network-light` (proxied and
decrypted requests and sockets of every category, an HTTPS tunnel selected), `network-inspected`
(a decrypted request's JSON response), `network-replay` (that request run again, its Replay Result) and `network-android` (an Android phone's rows, the same
ones, a DNS lookup selected) show it.

### Tools pane

The sidebar's Tools pane (#662) is the **Tools pane** (`desktop/src/tools.rs`, `desktop/src/registry.rs`,
#562, #279). It is the same on iOS and Android: the same layout and the same ways to organize it;
only the tools differ. From the top: **Run a tool…** (the [command palette](#command-palette)) and
**Customize**, the **Pinned** strip when anything is pinned, then the tools in sections.

- **Sections.** Both platforms list the API's method table the same way (#720): every method the
  platform serves is a chip with its name, grouped by name in State, Network, Files, Apps and
  processes, Audio, Notifications, Camera, Pairing, Car, Screen, streaming and logs, Input, and
  More for any name no group claims, so a new method shows up by itself on each platform that has
  it. A group with no method on the platform isn't shown. iOS's controls come first, in Render
  overlays, Accessibility, Hardware, Audio, Biometrics, Status bar and Location (switches,
  buttons, the text size steps); a method one of them already is (`memory_warning`, or
  `biometric`, whose variants are the Biometrics buttons) isn't listed again as a chip.
- **Running tools read pressed (#1354).** A tool that stays on shows it: switches for the
  toggles, and the Dev overlays buttons (Grid, Grid pt/px, Safe area, Ruler, Magnifier) and
  their pinned chips filled in the accent color while on; a second press turns them off. The
  Dev overlays state (`Overlays::on`) is the one answer the buttons, the stage's label and the
  drawing read. Zoom and Clear are steps, so they never read on. The overlays draw in the 3D
  view too: its screen texture is the flat screen element with the layers over it, and the
  ruler, magnifier and color pick take the pointer through the same projection as a touch (#1220).
- **Collapse, move, hide.** A header's press collapses or expands its section. Drag a header to
  move it (the sections fold to their headers while it moves), or press ⌥↑ and ⌥↓ on a focused
  header. **Customize** (the sliders button) lists every section of the device with a switch to
  hide or show it, buttons to move it up and down, and Reset layout. A hidden section is still in
  the palette, which shows it again.
- **Pins.** A right-click on a tool pins it to the strip at the top, and on a pinned chip unpins
  it. Pins are the API's method names (`screenshot`, `increase_contrast`, `location:tokyo`), so a
  pin on one platform is the same tool on the other where it exists. A tool that only says how to
  reach it (`simee <method> …`) can't be pinned.
- **Saved.** The section order, collapsed and hidden sections and the pins are in the settings
  file (`tool_layout`), shared by iOS and Android: a section both platforms have (Audio, and the
  method groups) collapsed or hidden on one is so on the other. A section the platform lacks keeps
  its place for the platform that has it.
- **What a tool does.** One that has data selects its pane in the sidebar (#662): `processes` and
  `kill` Processes, `connections`, `traffic`, `network_state` and `network_shape` Network, the
  file methods Storage, `console` Logs, and the `prefs_*` methods Preferences; one that needs no
  choice runs
  (`screenshot`, `rotate`, `memory_warning`, `shake`, the demo `status_bar` and
  `clear_status_bar`, `network_clear`, and the contrast, hardware keyboard and mute switches); the
  rest need a target or values and say how to reach them (`simee <method> …`). Each chip's tooltip
  has the method's description and what a press does.
- **Destructive tools ask first.** A tool that runs and destroys something (`reset_keychain`, and
  `erase`, `uninstall` or `terminate` once a press runs them) shows a "can't be undone" sheet with
  Cancel focused, from its button, the palette or a pin; Escape cancels. iOS's **Shape every
  process (reboots)** asks the same way and says the device reboots. A tool that only selects a
  pane (`kill`, `rm`, `clear_container`) or says how to reach it asks nothing: the destroying
  happens in that pane.
- **Can't use it.** A tool the device can't use is dimmed with the reason: `audio_mute` below API
  35, `push` on a Play Store image (no root), `fold` off a foldable, `rotary` off a watch, `xr` and
  `touchpad` off an XR device, `vehicle` off Automotive, and `car_start`/`car_stop` off a phone.

The palette has every tool the pane lists, and says the `simee` command for those that need
values. The headless scenes `android` and
`android-light` show Android's list, `demo` iOS's, and `tools-customize` (a collapsed section, a
hidden one, a pin, and Customize open) and `tools-pinned` (Android with pins, two sections
collapsed and one moved) the organization.

### Command palette

⌘⇧P, or the Tools pane's **Run a tool…** button, opens the palette over the window
(`desktop/src/palette.rs`). It finds a tool, a pane, a Tools pane section or a device by name,
fuzzily (as the device list's search does) on its name, what it does, its id and where it lives:
"bio enroll" finds Biometrics → Enroll, "net 3g" the 3G preset, "pix" the Pixel. With nothing
typed it lists the pinned tools, then the panes, the sections and the tools.

- ↑ and ↓ move, **Return runs**, **⌥Return pins or unpins** a tool and stays open, Escape closes.
- A tool runs as its button does (destructive ones ask first, one the device can't use says why on
  the status line); a pane is selected in the sidebar (showing it if it was hidden);
  a section is shown, expanded and scrolled to; a device is selected, and booted if it is shut
  down, as in the list.
- It is the same on both platforms: the rows are the device's tools, the registered panes and the
  list's devices. ⌘K stays the device list's search. The scenes `palette`, `palette-light`,
  `palette-android` and `tool-confirm` show it.

### The registries

`desktop/src/registry.rs` holds the panel's data, so a new pane, section or tool is a registration
and not a change to the panel's code:

- **Panes:** the sidebar's `PaneId::ALL`, registered in `desktop/src/sidebar.rs` (`PANES`: id,
  name, icon, body in the main window and in a pop-out); the palette lists them with what each is
  for (`about`). A pane a platform can't supply yet still shows, with the reason and the issue for
  it.
- **Sections** (`SECTIONS`): one `SectionSpec` each (id, name, icon, pane, platforms) for the Tools
  pane's collapsible groups. A section both platforms have is registered once for each, so it can
  sit where each has it.
- **Tools** (`PROVIDERS`): functions that give the tools a device has from its `Context` (platform,
  API level and image tag, form factor): `tools::curated` (iOS's controls and the shaping presets)
  and `tools::from_methods` (the method table). Each `Tool` has an id, an element key, a name, what
  it does, its pane and section, an icon, how it looks (chip, button, switch, step), what a press
  does, why the device can't use it, and whether it is destructive.

Adding a camera section (#324), for instance: a `SectionSpec` in `SECTIONS`, a provider in
`PROVIDERS` that returns its `Tool`s naming that section (`Tool::new(id, key, label).section(…)
.acts(…)`), and the palette, pins, Customize, persistence and the Android/iOS parity come with it.
A test fails for a tool listed in a section that isn't registered for its platform.

## Device list

Booted devices come first, under a "Booted" header. The rest follow under "Not running", grouped
by platform and runtime as before.
Devices that are booting are listed there too, whether the service says so or a boot started
from this window is still running (`desktop/src/list.rs`, #565).

The search field at the top of the list filters it fuzzily. ⌘K focuses it from anywhere, and ⌘F
does too while the list has focus (elsewhere ⌘F flips the 3D view). It matches on the name,
device type, runtime, platform, sub-platform, form factor, and the AVD name or UDID. Letters may
be scattered: "pix9" finds `acceptance-pixel-9`, and "17 26.5" finds the iPhone 17s on iOS 26.5.
Every word of the query has to match. A UDID matches only as a run of its characters. The
scoring is in `sim_core::fuzzy`. While you type, the groups collapse to the matches, booted
ones first and then the best matches. ↑ and ↓ move through them, Return acts on the
highlighted one as a click would (⌥Return selects only), and Escape clears the query. Escape
again leaves the field. The highlight belongs to a device, the first match as it is first
shown until an arrow moves it, so a rescan that lists a better match (a farm's new AVD) before
Return doesn't change what Return boots.

### Many devices (#277)

A farm host lists dozens or hundreds of devices, and the list holds up:

- **Groups collapse.** Every header (Booted, Not running, each platform and runtime, Hidden) has a
  chevron; a click, Return, → and ← expand and collapse it. A header shows how many devices are
  under it, collapsed or not. A search ignores collapsed groups: it lists every match.
- **Hide.** A device's eye button (it shows while the row has the pointer or focus) and a
  platform's or runtime's take it out of the list. A hidden group hides the devices scanned into
  it later too. Everything hidden is under the **Hidden (n)** header at the end of the list, closed
  until opened; its devices and hidden-group lines each have a button that lists them again. A
  search finds hidden devices too, last, under "Hidden".
- **Order.** Devices keep an order that doesn't depend on the scan: by name, then UDID, within
  Booted, each runtime and Hidden. A rescan, or a device boot elsewhere, moves nothing else.
- **Sort.** The button beside the search field sorts those lists: most recently focused (the
  default: selecting a device moves it to the top of its group), alphabetical, OS version (newest
  runtime first, runtimes included) or platform. The choice and each device's last focus are
  kept in the settings (`device_sort`, `device_focus`), so they come back at the next start. Search
  results stay ranked by match.
- **Names.** An Android row shows the AVD's name: its display name (`avd.ini.displayname`, which
  `rename` sets) or its id, never the hardware definition it was made from, so clones of one golden
  image keep their own names. An iOS row shows CoreSimulator's name; one with none, or only its
  UDID as its name, shows its device type ("iPhone 17 Pro"), and the UDID only when nothing else
  is known. The status lines, the device menu and resource mode use the same name
  (`list::name_for`); a simulator in another device set that this window doesn't list has only the
  name the API knows.
- **A device in use stays listed.** Hiding never removes a device that is selected or running
  (booted or booting): it is listed where it belongs, under Booted or its group, and goes back
  under Hidden once it is shut down and another device is selected. Its eye button reads "Show".
  A collapsed group likewise lists its selected device under its header, so the selection never
  has no row. (A search can select and boot a hidden device; it stays on screen after the query
  is cleared.)
- **Virtualized.** Only the rows in and near the viewport are built (Rune's `virtual_rows`, as the
  Network view's table does), so 200 devices cost a screenful. A row's key names its device
  (`device-row:<udid>`), never its place, so focus, ↑ and ↓ (which scroll the row into view), the
  right-click menu and Return act on the device meant.

Collapsed and hidden groups and devices are in the settings (`collapsed_groups`, `hidden_groups`,
`hidden_devices`, `hidden_open`). Group ids are `booted`, `not-running`, `platform:<id>` and
`runtime:<runtime id>`. The headless scenes `list-many` and `list-many-light` draw 200 devices with
groups collapsed and hidden.

Sort keys are a table (`list::SORTS`, `SortKey`); [resource mode](#resource-mode) adds its CPU,
memory and energy keys through `list::extra_keys`, and its per-row sparklines through
`list::row_extras`.

One click on a shut-down device, or Return on its row, selects it and boots it. The boot goes
through [admission](#admission-before-a-boot) as the Boot button's does. ⌥-click selects
without booting. Boot on a device that is already booting (started elsewhere) says so on the
status line. Rows are keyed `device-row:<udid or AVD name>` (their parts `device-mark:`,
`device-bar:`, `device-platform:`, `device-popped:`), so no AVD name gives a row a fixed key.

The list is simee's navigation column (#602). From the top: its top area (the list's toggle
beside the traffic lights, and Refresh), the search field, Booted, Not running, and a **New
device** button, with simee-wide toggles pinned at the bottom. The list scrolls between the
search field and the button, so the button and the toggles stay in sight however many devices
there are. The bottom toggles are what isn't about one device:

- **Resources** (⌘⌥R): turns the list into [resource mode](#resource-mode) and back (showing
  the list if it was hidden), and is pressed while the mode is on.
- **API**: whether this window serves simee's API (on or off), with its socket in the tooltip.
  When it couldn't serve (a `SIMEE_SOCKET` too long for a socket's path, #725) the dot is red and
  the tooltip says why and what to set; the status line and the log (stderr) say it too (the
  headless scene `api-unserved` shows it). It is a status, not a switch: the window starts the
  server and can't stop it.

**New device** opens the create-device window (`desktop/src/new_device.rs`, #835), four steps
with Back and Next, filled from the API's `device_types` and `runtimes`:

1. **Form factor**: iOS or Android, then a tile per form factor with the device's icon, the same
   ones the website's devices page draws (`sim_core::device_icons`). A pair the support matrix
   refuses (`Kind::new`) is disabled with the matrix's reason as its tooltip and on the status
   line when pressed; so is one the host lists no device type for (CarPlay says it is a display
   an iPhone attaches).
2. **Device type** (iOS) or **hardware profile** (Android) of that form factor.
3. **Runtime** or **system image**: only the ones that fit the device type: an iPhone's are
   iOS's, a watch's watchOS's, an Android phone's the mobile images (not Wear OS, TV or
   Automotive ones). When none fits, the step says so with a hint and Next is refused.
4. **Options**: the name, and what the device gets from its profile (screen, density, shape, the
   fold, inputs). `create` takes no screen, density or input of its own, so those are shown,
   not asked. An AVD's suggested name is the profile's with the API level (`pixel_fold_36`),
   unique in the list; a typed name stays.

←/→ (↑/↓ between rows) move between tiles, ↑/↓ through a list, Return is Next (Create on the last
step) and Escape cancels. Create calls the API's `create`: an iOS device in the default device
set, or an AVD from the installed image (a foldable profile passes its hardware). The new device
is listed under Not running; booting it goes through [admission](#admission-before-a-boot) as any
boot does. A create the API refuses keeps the window open with its reason. The calls run on a
thread of their own, so the window never waits.

Boots and other long jobs (shutting down, a Duo fold, CarPlay) belong to their device
(`desktop/src/jobs.rs`, #558). The stage's "Waiting for the device to finish booting…" and the
indicator at the top right show only the selected device's job, and each row's mark turns
while its device has one. Work for the whole window ("Refreshing…") and a count of the other
devices' jobs ("1 device booting") are shown on a line under the list's top area, below Refresh. Two boots at once each finish, and
each reports its own failure, named by its device. A device runs one job at a time: a second
waits, and the status line says so.

### Scoping the list for automated runs

By default the window lists every simulator in the default set and every AVD, and `SIMEE_DEVICE`
preselects one. An automated run (a smoke lane, a farm, a test) scopes the list so it never lists,
selects or boots the owner's devices (`desktop/src/scope.rs`, #554):

| Variable | Effect |
| --- | --- |
| `SIMEE_SET=<dir>` | Lists only the iOS simulators in that CoreSimulator device set, as the API's `set` does. It must be an absolute path. While nothing has made the set, the list is empty, names the path and offers New device, which makes it. `SIMEE_IOS_DEVICE_SET`, which the API and CLI honor, is the fallback. At startup the desktop makes it the API's default set (`sim_api::use_device_set`), so boots, connections, edge touches, the debug pane, CarPlay and the socket it serves all use it. An empty `SIMEE_SET` is an error, not the default set. |
| `SIMEE_ANDROID_SERIALS=a,b` | Lists only the AVDs running on those adb serials (`emulator-5700,emulator-5702`), and keeps listing each one after the first scan that sees it on one: through a shutdown, a restart on another port (Restart, `SIMEE_EMU_PORTS`) and the next boot (#659). An AVD it hasn't seen running on a listed serial since the window started isn't listed; set it empty to list no Android device. |
| `SIMEE_ANDROID_AVDS=a,b` | Lists the AVDs with those names, running or shut down (#659): a lane's window can show its AVD before the first boot. With `SIMEE_ANDROID_SERIALS` too, an AVD is listed when either keeps it. |
| `SIMEE_EMU_PORTS=5700-5798` | The console ports the window's Android boots pick from (#658): the Boot button and a row click start the AVD on the lowest free even port of the range, and refuse with an error naming the range when it is full. Without it the first free pair from 5554 is used, as stock's `emulator` does, which on a shared host can be the owner's usual `emulator-5554`. The `emu_ports` setting in `desktop.json` (`"emu_ports": "5700-5798"`) is the same, and the variable wins over it; a value that isn't a range (an odd first port, last below first) is refused with a message (the setting is ignored with one warning). Set it for lanes and farms. |
| `ANDROID_AVD_HOME=<dir>` | The AVD list is that directory's, as for the SDK tools (it needed no new code). |
| `SIMEE_DEVICE=<udid\|name\|serial\|booted>` | Resolved against the scoped list by `sim_core::device::select_any`, which takes any identifier a device has. A query that matches nothing selects nothing and shows the empty stage and says so in the status line; it never falls back to a booted device. A name that isn't listed yet (a lane emulator still booting) is selected when a scan lists it, unless something else was selected first. The query is tried in the order UDID (any case; an Android device's is its AVD name), `booted` (the first booted device), display name, then adb serial (a running emulator's `emulator-<port>`, naming its AVD), and the first match wins. A display name several devices share picks the booted one, or none. While none matches, the status line reads `SIMEE_DEVICE: waiting for <query>: <why>`: what was tried, the devices sharing the name, or the running emulators' serials. It clears when the device is listed and selected, or when you select another device. |

The Resources panel lists only the devices the window lists, so it can't stop or shut down others. A scope that can't be used (a relative or missing set) shows its reason on the status line and
lists no iOS device; it never falls back to the default set. The iOS part is checked by tests
only off macOS.

The headless scenes `list-booted` (a device booting from here, selected, at the top) and
`list-search` ("17 26.5" typed, the second match highlighted) show the list, and `new-device` (step
1 on iOS), `new-device-android` (step 1 on Android, the foldable chosen), `new-device-type`,
`new-device-runtime` and `new-device-options` (an Android foldable) show the create-device window's
steps with a stand-in API's lists.

### The device's actions menu

The stage's title is the selected device's name, with a chevron beside it; the details it used to
carry (`iPhone 17 · iOS · Phone · Booted`) are its tooltip, and the panel shows them. The chevron
opens the device's actions menu, as Claude desktop's session title does (`desktop/src/device_menu.rs`,
#608, #278), and a right-click on the device's row in the list opens the same menu, built from the
same definition, under the row. In groups:

| Item | Letter | What it does |
|---|---|---|
| Open In › Main Window / New Window | O (M, N) | Pops the device out to a window of its own (⌘⇧O does too), or back in. A device that isn't running can't have a window |
| Rename | R | The title (or the row's name) turns into a field with the name selected. Return renames through the API's `rename`, Escape cancels, clicking away keeps a changed name. A name the API refuses (a duplicate, `booted`, a UDID's shape, another device's id) stays in the field with the API's reason under it. A double-click on the title renames too |
| Duplicate | U | The API's `clone`: `iPhone 17 copy` on iOS, `pixel_9_copy` (an AVD id) on Android. Shut-down devices only |
| Boot / Shut Down, Restart | B / S, T | Whichever apply: Boot as the Boot button does (past admission); Shut Down as the toolbar's button for the device on the stage, through the API's `shutdown` for any other; Restart is the API's `shutdown` as the device's job, then the Boot button's own path (admission, the window's booter, so an emulator's audio) when it ends |
| Erase Content and Settings… | E | The API's `erase`, after a confirmation that names the device. Shut-down devices only |
| Show in Finder | F | The iOS device's data folder or the AVD's folder, from the API's `info` |
| Copy UDID / Copy Serial / Copy AVD Name | C | An iOS device's UDID; a running Android device's adb serial, else its AVD name |
| Delete… | D | In red. The API's `delete`, after a confirmation that names the device. Refused for a running device |

While the menu is open its letters pick, and → and ← open and close Open In. An item that can't
be picked now is dimmed with the reason as its tooltip; its letter says the reason on the status
line. Every call names its device and platform; the long ones run as the device's job, so its row
and the stage show the work and a second action on the device waits for it. The headless scenes
`title-menu`, `title-menu-open-in`, `title-rename`, `title-rename-error`, `row-menu` and
`confirm-delete` show them (`-light` for the light theme where it matters).

## Panes and settings

The device list (left) and the panel (right) each have a drag handle on their inner edge:
drag it to resize (180–420 points for the list, 280–1100 for the panel, always leaving the
screen at least 420), double-click it for the default width. To hide and show them:

- their toggles (#601): while a pane is open its toggle is in that pane's top area, the list's
  beside the traffic lights and the panel's at its top-right; while it is closed (by hand or for
  room) the toggle docks to the stage's top edge at the same place. They stay there whatever the
  stage shows and however crowded its toolbar is (the toolbar gives way, never them), and name
  what a press does and its shortcut in their tooltips ("Hide Device List ⌘⌥S", "Show Panel
  ⌘⌥I"). They look like macOS's sidebar toggles (#846): a glyph with no fill, open or closed, a
  faint neutral highlight under the pointer and a stronger one while pressed, never the accent;
- the View menu on macOS: Show/Hide Device List (⌘⌥S), Show/Hide Panel (⌘⌥I), Resources (⌘⌥R),
  checked while it shows, the sidebar's Logs (⌘⌥L) and Network (⌘⌥N) panes, checked while on
  screen, [Frame Rate](#frame-rate) (⌘⌥F), checked while on, and [Tabs Layout](#tabs-layout)
  (⌘⌥T), checked while the tabs show, and [Presentation Mode](#presentation-mode-842) (⌘⌥P;
  Ctrl+Shift+M on Windows, where Ctrl+Shift+P is the palette), checked while on;
- the shortcuts alone on every platform.

A pane slides in and out through its outer edge while the stage widens or narrows with it, on
the curves measured from Finder's sidebar (#846): about 0.18 s easing out to open, 0.19 s easing
in and out to close (`panes::SLIDE_OPEN`, `SLIDE_CLOSE`). The screen moves with the stage at its
size, and the toggles stay put (a sheet, menu or the palette over the window dims them with the
columns). Every way to show or hide a pane slides the same way: the toggles, the View menu and
its shortcuts, the list's Resources item, the palette and the admission sheet's "why" alike
(`panes::sliding`). When the window collapses or restores the other pane for room in the same
change, the stage follows the curve of the pane that was asked for; a toggle pressed again
mid-slide turns the pane back from where it is. Under Reduce Motion a pane lands at once, with no
slide and no fade; dragging a pane's edge follows the pointer.

A sheet (New device, a tool's or a device action's confirmation, the palette, the admission
sheet, the Settings window's drawn pages, a pop-out's confirmation) covers the whole window, the
inspector included, and its scrim dims everything beneath it by the scrim's alpha (0.45; 0.35 for
the palette). In a dark snapshot the dimmed panes' white text still reads as light grey, so judge
a sheet against the `demo` scene's pixels, not by eye (#1541). `view::sheet_pixels` checks every
sheet on Rune's CPU painter. `tests/sheet_snaps.rs` checks the `new-device`, `tool-confirm`,
`palette` and `confirm-delete` scenes through `--snap` on the GPU.

A pane changes only on one of those (#559, #560, #561). A rescan, a selection, a boot finishing,
an admission check or popping a device out or back in leaves both panes and the panel's mode as
they are; with no device on screen the panel stays and says so. A pop-out window has no panes of
its own, so it has no device list toggle: its menu bar holds its own items, so ⌘⌥S and ⌘⌥R
pressed there change nothing in the main window, and ⌘⌥I, ⌘⌥L, ⌘⌥N and ⌘⌥1 to ⌘⌥9 work its own
sidebar. A window too narrow for the panes beside the screen's 420 points first draws
them narrower (down to their minimums, saving nothing), then collapses the panel, then the
list, with a note on the stage (wrapped onto a second line at the narrowest), and brings each
back once there's room again. A pane hidden by
hand stays hidden. With both panes chosen, the panel collapses below 880 points (the stage's 420
plus the list's 180 and the panel's 280 minimums) and the list below 600. The window narrows live
to 420 points wide (560 tall), the stage alone with its toolbar's overflow menu
(`panes::MIN_WINDOW`).

Each change goes to stderr with its cause, for example `simee-desktop: panes: panel hidden
(key)`; the causes are `key`, `button`, `menu`, `restore` (from the settings file at start),
`narrow`, `room` and `admission` (the admission sheet's "Why?"). The headless scenes
`sidebar-hidden`, `inspector-hidden`, `panes-hidden`, `panes-wide`, `toggled-list`,
`toggled-panel` and `panel-empty` show them; `--size 800x870` with any of them shows a
collapsed panel and the note, on its first frame: the view reads the window's width
(`Cx::window_size`) before it lays anything out (#1364). A headless `--snap` or `--tree` still
settles by default (`--settle` is added when missing) for the layouts read back after a frame:
the long device lists and grids, the overlays and the split panes. A `--video`, `--frames`,
`--out` or `--strip` run gets `--settle` too (#2163), and with it Rune holds every captured frame
at that frame's virtual time until the desktop's `settle_ready` is true (Rune `a047e57`,
anomalyco/rune#4086): what arrives late here is a recording's frame from the player's decoder
thread, so a capture of a playing recording shows the recording at time N in frame N, and two
runs of the same capture give identical frames. Device screens, the 3D view's textures and a
`--scene-script`'s calls are drawn in the frame that asks for them and never hold one. A frame
still waiting after 5 s is drawn as it is, and Rune names it on stderr. The `playback-late` scene
plays a recording whose frames decode 25 to 85 ms late; `desktop/tests/settle_frames.rs` captures
it twice with `--out --frames` and checks each frame's color. The `popped` scene's pop-out
is a window of its own: `--scene popped --window popout-1-1 --snap x.png` captures it (#1362). The live window is always dark; `light` and `light-panes-hidden` draw the layout
in the light theme. `toolbar-crowded` (use with `--size 1000x560`) and `toolbar-empty` show the
stage toolbar's overflow menu and its empty state. Add `--chrome` to see where macOS draws the
traffic lights.

### Tabs layout

Two layouts are supported (#281): the rail, the default, and tabs (#1352, `desktop/src/tabs.rs`).
The View menu's Tabs Layout (⌘⌥T) and the switch in the left pane's top area (at the tab strip's
end once the tabs show) move between them, and the settings keep the choice; `SIMEE_LAYOUT`
overrides it for one run.

A tab strip runs across the window's top, past the traffic lights, and its blank parts move the
window. Each tab is a group of devices with its count; the list beside the stage holds only the
open tab's devices, in the list's sort.

- **Groups.** Your own groups come first (a farm, a project, a test run), in the order you made
  them, then one tab per runtime for the devices in none, the most devices first. Every device is
  in exactly one tab.
- **Booted** at the strip's end is a filter, not a tab: on, each tab lists only its devices that
  are up, and runtime tabs left empty go (your groups stay, to drag into).
- **Making and filling groups.** `+` makes a group, opens it and selects its name to type over.
  Drag a device row onto a group's tab to move it there (the tab lights while it would take it),
  and onto its own runtime's tab to take it out of its group. Right-click a group's tab to Rename
  or Delete Group; deleting a group deletes no device, they go back to their runtimes' tabs.
- **Overflow.** Tabs that don't fit go, from the end, into a More menu (… and how many) at the
  strip's end, each with its count. The open tab always stays in the strip: when it would not
  fit, the tabs before it make room. A pick in More opens that tab in the strip.
- **The host's panes** follow #1348's placement: Tooling is a page from the list's bottom group
  (beside Resources and API), shown in the stage's place, and the inspector holds the device's
  panes only. The Tooling page opens with Disk use: what devices, images and
  runtimes take and the one-click cleanups, each previewed and confirmed ([storage.md](storage.md)).

The grouping, order, filter and overflow are `sim_core::device_groups` with unit tests; the
headless scenes `tabs-5`, `tabs-30`, `tabs-100`, `tabs-overflow`, `tabs-more`, `tabs-booted`,
`tabs-menu`, `tabs-light` and `tabs-tooling` render it.

The window keeps its layout in a small versioned JSON file (`desktop/src/settings.rs`):
`~/Library/Application Support/simee/desktop.json` on macOS, `$XDG_CONFIG_HOME/simee/` (or
`~/.config/simee/`) on Linux, `%APPDATA%\simee\` on Windows; `SIMEE_DESKTOP_SETTINGS` names
another file. It holds the panes' widths and visibility, the last selected device, the panel's
sidebar's pane (`pane`) and each pop-out's sidebar (`popout_panes`), the layout (`layout`: `rail` or `tabs`) with the tabs layout's groups (`device_groups`, by UDID or AVD name; a device the scan no longer lists leaves its group), Booted filter (`tabs_booted`) and open tab (`open_tab`), the window's size and position, the Tools pane's section order, collapsed and hidden sections and pinned tools (`tool_layout`), the screenshot folder (`screenshot_dir`; the Desktop when unset
or missing), and the device list's collapsed and hidden groups, hidden devices, sort and focus
history, and the hidden tools, order and favorites for the organization work that follows. It is read at start and written half a second
after changes stop, and again as the window closes, through a temporary file renamed over it.
A file that can't be read, isn't valid, or comes from a newer version falls back to the
defaults with one line in the status bar. It is copied aside first
(`desktop.json.<why>-<secs>.bak`) and never deleted; if even the copy fails, nothing is saved
that session. Headless runs never read or write it. The window names the file it uses on
stderr as it starts (`simee-desktop: settings: <path>`).

### Settings window (#1370)

What is set once rather than used while working, for the host and every device, has a window of
its own (`desktop/src/settings_window.rs`): ⌘, opens it, as do Settings… in the app menu on
macOS and the Settings entry in the left pane's bottom group (between Resources and API, pressed
while the window is open). Opened again, it comes forward. It follows the macOS settings window
in Apple's Human Interface Guidelines: a toolbar of pages that always marks the open one, the
title naming the page, no OK or Cancel (each change applies as it is made), a fixed size, and it
reopens on the page last left (`settings_page`). ⌘W closes it, and it closes with the main window.

| Page | What it sets | Where it goes |
|---|---|---|
| General | The screenshot folder (an absolute path; empty is the Desktop) and the device list's sort | `screenshot_dir`, `device_sort` |
| Layout | The window's layout, rail (the default) or tabs, applied at once; resetting the panes' widths and the Tools pane's sections (pinned tools stay), and showing every hidden device and group | `layout`, `sidebar`, `inspector`, `tool_layout`, `hidden_devices`, `hidden_groups` |
| Android | The console ports the window's boots pick from, checked as `emu` checks `SIMEE_EMU_PORTS`; it takes effect at the next start | `emu_ports` |
| Network | Read only, the host's half of HTTPS inspection (#1372): simee's inspection CA (name, SHA-256, expiry, its file) and each device given it, inspecting through its proxy's port or left over by a simee that exited, and whether it holds an older CA; Refresh reads it again. A device's Inspect HTTPS and trust store stay in its Network and Certificates panes | `inspect_ca`, read when the page opens |
| Tooling | The tooling approval policy per class (ask, auto, never), the maintenance window, a lock file from what is installed, and pins | `tooling_policy` and `tooling_pin`, the same state the CLI and MCP use |
| API & MCP | Where the window serves the API (or why it doesn't), how MCP clients reach the host, and the settings file in use | Read only: `SIMEE_SOCKET` and `simee mcp`'s flags set them |

`SIMEE_LAYOUT` and `SIMEE_EMU_PORTS` still win over the settings; the pages say so while they are
set, and keep the choice for when they are unset. An edit made in the window goes to the main
window's settings, which write it as they write any change. A field saves on Return or when it
loses focus; one that doesn't parse says why under it and saves nothing. The headless scenes
`settings`, `settings-light`, `settings-layout`, `settings-android`, `settings-network`,
`settings-network-light`, `settings-tooling`, `settings-tooling-light`, `settings-api` and
`settings-confirm` draw its pages over the main window, because headless
runs open no native windows (#1362); the pages' elements are the same either way.

## Resource mode

⌘⌥R, View > Resources, or the Resources toggle at the bottom of the device list turns the list
into resource mode (`desktop/src/resources.rs`, #276, #701), showing the list if it was hidden;
again while it shows, it turns it back. It is never the canvas's (#641) nor the right panel's
(#662, #701), whose pane stays as it was. Nothing else changes it. It shows what the host has
left and what each running device costs, in the same list:

- **Host summary**, under the search field: busy CPU, load, memory pressure and free memory,
  swap, free disk, the thermal state and the admit / hold / backoff verdict, from the API's
  `host`, each in a fixed slot (details in the tooltips), and an "Other running"
  group for running devices the list doesn't show (a stock emulator started without an AVD,
  another device set): each with its name, latest CPU and memory and the same four sparklines. The busiest three (by CPU) show; "N more" expands the rest in a box of its own that scrolls past 160 pt, so a farm host's emulators never squeeze the device list.
  Under it, the headings of the rows' four columns.
- **Four sparklines per running device**, on a line under its name: CPU, memory, network and
  energy over the last minute, from `devices_usage`, one per column and no number in the row, so
  nothing moves as values change; a slot's tooltip has its value now and its mean over the
  minute. The sampler doesn't report a device's network traffic yet (the always-on monitors,
  #666, will), so the network slot is there and empty, and says so; energy is empty where the
  host reports none. A shut-down device's row stays one line.
- **Sorts:** the list's sort control adds CPU, memory and energy to the sorts it always has,
  costliest first by the minute's mean, so a one-second spike doesn't reorder the list. The
  order is ranked again at most every 5 seconds and never while the pointer is over the list, so
  two devices with close means don't swap under it (means are compared in steps: 5 % CPU, 64 MiB, 0.25 W, so close devices tie and go by name; a device just booted ranks at once); choosing a sort ranks at once. Most
  recently focused stays the default; a resource sort chosen and then left by turning the mode
  off sorts as the default until the mode is back.
- **Rows** do what they always do: a click shows the device in the canvas. A running device's
  row adds Stop the stream (while one runs through the stream API in this window's process) and
  Shut down, which asks first (Cancel focused, as the palette's destructive tools do). The device on screen shuts down as the toolbar's button does; any other goes
  through the API's `shutdown`, and the gauges follow at once.

The mode samples at most once a second, on a thread of its own, and only while it shows: off,
in a hidden list, or with the window hidden it asks for nothing and schedules no wake. A sample
that changes nothing shown draws no frame. Whether it is on persists in the settings file
(`resources`); the sort is the list's (`device_sort`). The headless scenes `resources` and
`resources-memory` (sorted by memory) show it with fixed data.

## Frame rate

⌘⌥F or View > Frame Rate (checked while on) shows a small translucent readout over the stage's
top-left corner (`desktop/src/hud.rs`, #667): the frames the device presented in the last second
(`60 fps`, or `idle` for a still screen, never `0 fps` in red), and on its second line the long
frames over the last 5 s (`jank 2`) colored green at none, amber at one or more, red at five or
more (the thresholds the frame monitor and #670's budgets share), with `view 60`, the frames this
window took for the device in the last second, so a slow device is told apart from a slow window.
It is the one thing on the canvas besides the device: every data view is in the panel or the
split.

The counts come from the always-on frame monitor (#665, the API's `frames`), host-side on both
platforms: on iOS the capture thread stamps each new frame it shows (it wakes on the framebuffer's
frame callback); on Android emu stamps every guest post, and while the readout shows, a thread
asks emu's console for its rollup once a second and stops when it's hidden. Where the monitor
can't be read (a stock emulator, an emu from before it, no running device) the readout says `—`
and why on its second line, in the same place and size. On iOS 26.5 the frame callback ticks
10 times a second on a still screen: it reads about 10 fps, but `idle` (no animation in the last
second) and no long frames, since those ticks are slower than an animation's (over 50 ms apart).

It is drawn by the window over the stage, never into the device's frames: screenshots, streams
and recordings don't have it. It is inert: touches, drags and keys go through it to the device.
It samples once a second and redraws only when what it says changed; off, it samples nothing and
schedules no wake. In the 3D view it stays in the stage's corner, in screen space, not on the
model. Each window keeps its own: the main window's in the settings file as `frame_rate`, each
pop-out's by device in `popout_frame_rate`, and ⌘⌥F in a pop-out turns only that window's on or
off. The headless scenes `hud`, `hud-android` and `hud-3d` show it with fixed data.

## Presentation mode (#842)

⌘⌥P, View > Presentation Mode (Ctrl+Shift+M on Windows) shows the device's canvas alone: both
panes, the stage's toolbar and docked toggles, the gutters round the screen, the status line and
the screenshot thumbnails go (a screenshot is still saved). The device keeps its 24-point edge
band, and its screen takes the keyboard, so input reaches it as before. Where simee draws the title
band (macOS, Windows) a 28-point band above the device keeps the traffic lights off it and moves
the window. It is one field on the window's state (`presenting`), never saved, so a window always
opens with its tools; the panes' own choices are untouched and come back on leaving. ⌘⌥P again
leaves; a pane's shortcut (⌘⌥S, ⌘⌥I, ⌘⌥R, ⌘⌥L, ⌘⌥N) leaves first and shows its pane; Escape stays
the device's. The headless scenes `present`, `present-android`, `present-tv` and `present-watch`
show it. Not yet built (the plan in [docs/research/presentation-mode.md](research/presentation-mode.md)):
the palette rows, the basic controls strip and Hide Controls, the window fitting the device,
pop-outs, `--present`, full screen's background, the error pill and the first-time hint.

## Record button and ring (#1053)

A circle at the bottom center of the stage (main window, 3D view and pop-outs, every platform and
form factor with a display) starts and stops a take with `record_start` and `record_stop`
(`lease_s: 0`: the desktop's own take lasts until stopped), with the elapsed time beside it. A start
that fails shows the API's reason on the status line. ⌘⇧R presses it (⌘⌥R is View > Resources);
the palette and the Tools pane (Screen, streaming and logs) have Record, Save last 60 s and Keep the
last 60 s.

"Keep the last 60 s" is per device, off by default, and kept in the settings (`keep_ring`): while it
is on and the device is booted, the desktop arms the device's ring with `record_ring`, the desktop
being a long-lived recorder owner. An armed ring shows a dot beside the button: its tone follows the
fill against its memory budget (green, amber from 75 %, red when full), the tooltip says how many
bytes, and a press saves it (`record_save`).

Both read `record_status {device}` on a thread of their own (never renewing a lease): when they
appear, after each call, and once a second only while a take runs or the ring is kept. An idle button
leaves a still window asleep; a hidden window reads nothing. The bar is as wide as its controls, so
presses beside it reach the device; it does cover the middle of the stage's bottom edge, so an edge
swipe starts a little off-center. Scenes: `record-<idle|recording|ring|saving>-<ios|android|watch|tv>`
and `-light`.

Not yet: shift-click to record with audio (`record_start` has no audio option), and the question
on quit whether to save a ring that holds data.


## A recording in 3D (#6297)

A recording on the stage is drawn on its device's body, in the web player's three views: `auto` (3D, or flat where the
window draws without a graphics card, which the switch's tooltip then says), `3d` and `2d`. The cube in the transport and
⌘3 switch between 3D and flat at any time, while it plays too; the choice holds for the next recording opened, until the app
quits. A device simee has no body for stays flat.

- **The fold** is the recorded one: the hinge's angle comes from the recording's device-state track, the screen in use shows
  its picture and the other the last one it had. Both are always of one recorded time. While the frame for a seek is still
  being decoded, the earlier moment stays as a whole; when a frame is late in playback, the hinge waits with it.
- **The camera** moves by itself: it looks from a side that follows the hinge and keeps the body, as folded, in the stage.
  A drag orbits, a shift-drag or a trackpad's scroll pans, the wheel, ⌘ and a scroll, a pinch and + / - zoom; `1`, `2`, `4` and `5`
  are three quarters, front, side and back as with ⌘ on a live device, `3` is the face, W A S D orbit (with shift they pan). From then on it is moved by hand, until `C` or the
  eye in the transport lets it follow the device again. None of this stops the recording.
- **Touches** lie on the glass where they were made, with a gap where the body hides them. One that still fades when the
  other screen takes over, or the screen turns, goes with the old picture.
- **What can't be read** of the recorded fold is said under the picture: frames that don't decode, or a track that is damaged.

Paused and with the camera at rest nothing is drawn. Closing the recording or going flat gives the GPU memory back. Code:
`desktop/src/player/solid.rs`, `player/scene/src/gpu/played.rs`. Scenes: `playback-3d`, `playback-3d-light`, `playback-3d-flat`.

**A camera script.** While the Storyboard pane shows with a script open, its script moves the camera (and the device, where it
flips, spins or folds it) on the recording's clock, as `scene_record` would draw it: its time 0 is the recording's start. A
drag pauses the script's camera, not the recording, and `C` or the eye gives it back. A camera already moved by hand stays
where it is when the pane opens. Saving the file plays the new one; what
of a script isn't drawn here (`environment`, `finish`) is said under the picture. Leave the pane and the camera follows the
device.

Not yet: a script kept with the recording, and a take (`scene_record`) of the recording started from the player.

## Recording timeline (#1066)

A recording playing on the stage (the player, #1054) has its timeline under the transport: one
lane per track, in the design's order (docs/design/record-playback.md section 7): the video (a
band where the player's filmstrip goes), input (taps as dots, swipes as bars), device events with
what the hinge and the screens did (a movement of the hinge as a bar), app events (a crash in
purple, a failed call in red), network flows (bars colored by status as the Network pane colors
them, overlapping flows in three rows), logs (density on a log scale, an error or fatal line as a
red tick), signposts (iOS, #3305: the intervals and events of a `signposts` collection stopped while it
recorded, overlapping ones in three rows; no lane without one), perf sparklines (`frames.fps`, `frames.long`, `cpu.pct`, `mem.footprint`, each scaled to
the values on screen), attachments (bars) and markers.

- **The pointer's item** is named in a tooltip: an event's type and arguments, a flow's method, URL
  and status, the lines and errors under the pointer, a sample's value, an attachment's span.
- **Click** a lane to move the cursor there; **drag** across lanes to select a range; press or drag
  on the **ruler** to scrub. Both clear the cursor's anchor (`Cursor::seek`).
- **The wheel** zooms about the pointer (down to 1 ms across the lanes) and pans sideways; **Fit**
  shows the whole recording again.
- **Double-click** an attachment with a perf record to open it with `perf_record_open`.
- **Press a lane's name** to hide it; the hidden lanes are chips under the lanes that bring them
  back. They are kept in the settings (`tool_layout.timeline_hidden`).

The tracks are read once, on a thread of their own, through `recording` (with `reveal: true`: the
attachments have a lane) and `recording_events` pages (redacted, as the API pages them); the hinge's and screens' states are read from the recording's
file (a line above the lanes says when they can't be). Drawing then costs the width, not the row count
(`sim_recording::timeline::list` makes the shapes, which the web player will paint too): a lane is at
most a few primitives per pixel column for the span on screen, logs are counted with two binary searches per column edge, and the lanes are one memoized
canvas that a hover or a cursor move doesn't rebuild. The cursor is the playback session's own: the
timeline, the scrubber and the transport all move the same one. Scenes: `timeline`,
`timeline-light`.

Not yet: filmstrip thumbnails (the player supplies them).

## Storyboard pane (#2161)

The right sidebar's Storyboard pane previews a timeline script (the `scene_play` JSON, #254) on
the recording timeline's widget. Name a script file in its field and each step is a bar over its
start and end on the lane of what it changes: Camera (`view`, `yaw`, `pitch`, `zoom`, pan, lens,
focus), Device (`flip`, `spin`, `hinge`), Look (`studio`, `environment`, `finish`) and Pauses
(`wait_ms`); a step that changes several things is a bar on each lane. A press on the ruler
scrubs, Play runs the playhead at the script's speed and stops at its end, and the arrows step
to the previous or next step start.

- **The scene at the playhead.** The pane puts what a take would draw at that time on the 3D
  view (`sim_body::scene::record::Track`, the sampler `scene_record` renders by): the camera,
  the device's turn and the studio light. A `hinge` step is on its lane and not drawn (the
  window's hinge is the device's own), and `environment` and `finish` are the API's, so they
  show as points on Look and not on the view. Turn the 3D view on (⌘3) to see it.
- **Reload.** The file is looked at twice a second while the pane shows; when it changes it is
  read again and the playhead stays. A script that doesn't parse (an edit half done) is named in
  the pane and the last good one stays. Scripts remain the source of truth.
- **Set camera from the view.** For the step under the playhead, writes the 3D view's `yaw`,
  `pitch`, `zoom` and pan into the file (dropping that step's `view` preset) and reloads it.
  The file comes back as pretty JSON, so its own formatting isn't kept.
- **Not yet.** The path isn't remembered between runs, and the preview moves the window's own
  3D view (it doesn't come back to the camera it had).

## Health page (#2382, #2501, #2013)

Health is a page of the left pane's bottom group beside Tooling, Recordings and Camera sources,
shown in the stage's place in every layout with a left pane. It is the `doctor` method's report
(the CLI's `simee doctor`, MCP's `doctor`): this host against the support matrix and the setup
both platforms need, so a missing Xcode, an unsigned `emu`, no hypervisor or a full disk is
said in the window and not only in a terminal.

- **Layout.** Findings are grouped by area (This host, Android, Xcode, Disk space, Ports, in the
  order `doctor` lists them). Each has a status icon and its word (OK, Info, Warning, Failed),
  never color alone, the finding in a sentence and, when `doctor` gave one, one fix button.
  A line at the top counts them (`1 failed, 3 warnings, 4 OK`, or `Everything checks out`).
- **Fixes.** A command fix copies the command (a person runs it: it may need `sudo` or a
  restart); a doc fix opens the repository's page in the browser; a method fix (the Android
  system image install) asks on the confirmation sheet and then runs with `confirm: true`. The
  page reads the host again after it. `storage`, which only reads, opens Tooling's Disk use.
- **Data.** The page's own worker thread calls `doctor`: on first showing, on Re-check and after a
  fix. A `doctor` that fails (an older build, a scoped API) is said with its reason and a
  Re-check, never an empty list. The parsing is `health::Report::parse`, data on every host.
- **First run.** The first time a read finds a warning or a failure, the page opens by itself as
  a checklist above the list (what needs attention, numbered; Done puts it away) and
  `health_first_run_done` in the settings file is set, so it happens once. A read that finds
  nothing wrong, or none at all, leaves the flag alone. The read happens at startup in the real
  window, never in a headless run.
- **Empty device list.** The empty state for an Xcode the simulator service can't use (#2385) opens
  this page (Check Xcode); other scan errors open Tooling. A missing Android SDK offers "Choose
  SDK folder…": the host's folder dialog, then `tooling_sdk {path}` saves it for every front end
  and the next scan finds the SDK, with no restart. When `ANDROID_HOME` or `ANDROID_SDK_ROOT` is
  set, the page says it wins over the saved folder.
- **Other hosts.** On Linux and Windows the page is the same read-only list of what `doctor`
  reports there: the Android SDK's path, KVM or the Windows Hypervisor Platform (WHPX) with the
  PowerShell command that turns it on, disk space and ports. Apple's checks aren't reported off a
  Mac.
- **Not yet.** ffmpeg (the `--video-encoder ffmpeg` path) isn't a `doctor` finding, so the page
  doesn't list it; it needs a finding in `sim_core::doctor` first. Settings' Android page has
  the same "Choose SDK folder…" button as the empty state, with the same answer and the variable
  note under it.

Scenes: `health` (a Mac with a failure, warnings and each kind of fix), `health-first-run` (the
same with the checklist) and `health-windows` (a Windows host under the Windows look). The bottom
group folds its pages into a disclosure past six entries (Resources, the pages, API).

## Failures page (#3495, #3438)

Failures is the fifth page of the left pane's bottom group, so the group now folds its pages
under the "Host pages" disclosure. It lists the crashes, ANRs and native crashes of every watched
device, grouped by cause across devices (`failure_group`): a row a group with its count, kind,
title, devices and first and last seen. Pressing a row selects the group (again to unselect) and
shows its timeline (equal slices of its first-to-last span), its occurrences, newest first, and the
newest failure's report text (both platforms' groups hold it, so there is no second call). The first
listing selects the newest group.

- **Open.** The page takes the `failures_watch` cursor first (no cursor: the call starts a
  feed), then lists `crash_reports` (`Entry::from_report` reads each report's first line back), on
  the slow lane in that order, so a crash filed between the two is counted once. An iOS device's
  list is file paths, which the worker reads
  (`failures_pane::read_reports`, newest 20, 2 MiB each) and `IosCrash::parse` reads.
- **Follow.** While the page shows, `Debug::due_host` polls one read at a time, quiet (never in
  `busy`): `failures_watch {cursor, wait_ms: 0}` every 5 s. A device without `failures_watch` (an older
  simee's iOS) shows its list, and the page says that new failures don't appear by themselves. A failure backs the wait off (doubling, 4 times) and
  the page says why in place of "No failures yet"; hiding the page or switching device lets go of
  the feed (`failures_pane::Follow`) and drops answers still out.
- **Count.** The "Host pages" row (while folded) and the Failures entry show how many groups the
  page lists. The feed runs only while the page shows, so the count fills once the page has been
  opened; it isn't polled with the page closed.
- **iOS cost.** `crash_reports` remembers per report file (UDID, path, size, modified time)
  whether it names the device, so a repeat listing reads only new or changed files; a listing drops
  the device's answers for files that are gone, and the cache keeps 64 devices (`sim-debug`'s
  `storage.rs`).
- **Not yet.** The forced-crash check on both platforms and the cost of the Android poll (seven
  `dumpsys` calls each) haven't been measured (they need a Mac and an emulator).

Scenes: `pane-failures` (and its light, Android and Android-light variants) lists two groups,
`pane-failures-selected` has the first group picked and `pane-failures-empty` shows the empty text.
The answers are inline (`failures_pane::fixture`), so the headless tests need no device.

## Navigation page (#3439, #3343)

Navigation is the sixth page of the left pane's bottom group (a host page, like Failures). It
draws the app's screen graph from `sim_core::nav_graph`: a box per screen in the graph's layered
layout, a line per transition, the current screen outlined in the accent color and the selected
one in the text color. Pressing a box selects the screen (again to unselect); selection is by
screen id, so it survives updates. Zoom in, Zoom out, four Pan buttons and Reset view move the
view, which updates never reset. Below the canvas a status line names the current screen and the
zoom, and the transitions are listed as text (`home to list  1x`, `item/{id} back to list  1x`).

- **Feed.** None yet: the page shows the demo graph in scenes and the empty text otherwise. Live
  data from `sdk_events` and the Playground check stay in #2496. The model already saves a graph
  per app under the state dir and reads it back (`NavPane::save`, `NavPane::load`).

Scenes: `pane-navigation` (and its light, Android and Android-light variants) shows a graph of
four screens, `pane-navigation-selected` has the list screen picked and `pane-navigation-empty`
shows the empty text. The demo events are the golden `event-navigation.json` line with other
destinations. The accessibility audit covers every scene.

## Events, Logs and Network while a recording plays (#1056)

While a recording plays, the inspector's **Events** pane lists its input, device, app and marker
events (time, lane, type and arguments, duration), and the **Logs** and **Network** panes list its
log lines (every source, by time) and its flows instead of the live device's. Each list reads the
recording once, on a thread of its own, through `recording_events` pages (redacted, as the API pages
them); the Logs and Network searches are the query's `q`, so a filtered row still seeks. A list keeps
at most 200,000 rows and says so past them.

- **The playback session's cursor** lights a row in each list: the row a click anchored while the
  cursor is still at its time, else the last row at or before it. Rows that share a time keep the
  one you chose lit.
- **Click** a row to move the cursor there: the screen, the timeline and the other lists follow.
  After a click, **↑** and **↓** step that list's rows.
- **Follow.** While the cursor moves, each list keeps its lit row centered, until the wheel scrolls
  it by hand; then a **Follow** chip brings it back (so does a click in the list).
- **Network** shows the lit flow's request, status, timing, sizes, protocol and headers under the
  list.

With no recording playing, the Events pane says how to open or make one. Scenes:
`playback-events`, `playback-logs`, `playback-network` and their `-light`.

Not yet: the recorder's live events in the Events pane while a take or ring runs, and a pop-out of
the same recording sharing its session.

## Admission before a boot

Before the window boots a device it asks the API's `admission_check` (the device's platform,
form factor and count; see [Admission](api.md#admission)) whether the host can take it
(`desktop/src/admission.rs`, #275), on a thread of its own so the window never waits. On admit
the device boots with no UI. On hold or backoff a sheet drops from the top of the window with
the numbers ("Booting pixel_tablet would take memory used from 78% to 89%") and every reason
the API gave, and offers Boot anyway, Boot N (when the host admits some of the devices asked
for but not all: the first N, from `predicted.admissible`) and Cancel (or Escape). Boot N is
the default button when offered, otherwise Cancel. "Why? See Resources" turns on
[resource mode](#resource-mode) beside the sheet, with the host's verdict now. "Don't ask
again for Android phone devices this session" skips the check for that platform and form
factor on the next boots, until the window quits; it is remembered only when the sheet boots,
not when it is canceled. A check never blocks silently: one that fails or can't start boots
anyway and says so in the status bar. While the check runs, the status line says "Checking
whether the host can take X…". The window boots one device at a time (the toolbar's
Boot), so Boot N shows only for a request of several devices; it creates and clones no devices
yet. The headless scenes `admission` and `admission-many` show the sheet with fixed data.

## Less memory for a second Android device

On an x86_64 Linux host without KVM, booting an Android device while another runs first asks whether it should start with less
memory (#4837): the API's own question and answers ([Less memory per Android device](api.md#less-memory-per-android-device-without-kvm)),
over the window (`desktop/src/lower_memory.rs`). An answer boots the device with it; Return is the memory it takes anyway. Cancel
(or Escape) starts nothing, and the next boot asks again. With `SIMEE_LOWER_MEMORY` or `host.toml`'s `lower_memory` at `yes` or
`no`, with KVM and on other hosts nothing is asked. The headless scene `lower-memory` shows it.

## Screenshot preview

⌘S, or the toolbar's Screenshot button, saves the device's screen to the Desktop as a PNG, as
before, on iOS and Android alike. ⌘S works wherever the focus is in the window. A thumbnail of
the shot then slides up into the window's bottom-right corner, as the macOS screenshot preview
does (`desktop/src/shot_preview.rs`):

| Do | What happens |
| --- | --- |
| Nothing | It stays 5 s, then slides off to the right. The file stays saved |
| Hover over it | It stays while the pointer is there, and for at least 1.5 s after |
| Take more shots | They stack leftwards, newest in the corner, up to four. A fifth sends the oldest away |
| Drag it into Finder, Mail, Slack, a browser upload… | It drops as the PNG file. The drag carries the file and the PNG data (Rune's `drag_out`). A drop the other app accepts dismisses the preview |
| Click it | Opens the file in its default app (Preview) |
| Right-click it | Open, Copy (the PNG to the pasteboard), Show in Finder, Delete (removes the file) |
| Swipe right on it with two fingers | Dismisses it early |

Under the system's reduced motion it appears and leaves without sliding. The window asks for
frames only while a preview moves, plus one wake when the next one is due to leave. The
`screenshot` and `android-screenshot` headless scenes show it settled.

## Pop-out windows

Any running device can leave the main window for a native window of its own, sized to its
screen, and come back (`desktop/src/popout.rs`, #286). Pop it out from its actions menu (Open In ›
New Window, on the stage's title or its row's right-click), or ⌘⇧O; the main window
then shows the next running device, and the list marks the one that's out. Several devices can
be out at once. Pop back in from the pop-out's toolbar, ⌘⇧O in it, the menu (Open In › Main Window),
or by closing the window: closing returns the device to the main window as its selected device,
it never shuts the device down. Selecting a device that's out focuses its window. Closing the main
window ends the app, pop-outs included.

The device's connection moves with it rather than reconnecting: an iOS device's capture thread
and HID session (the zero-copy surface keeps its latest frame and wakes the window now drawing
it), an Android device's display stream and console worker. The pop-out's first frame is the one
the main window last showed, and it keeps drawing while the main window is hidden. Each window
owns the device it shows, so its touches and keys can only reach that device. A pop-out has the
device's toolbar (the form factor's controls, without the tablet stylus; a Vision Pro's Look
around, turns and Recenter included) and ⌘S; its console
results and errors show on its own status line. It has a [right sidebar](#the-right-sidebar) of
its own (its toolbar's sidebar toggle, ⌘⌥I, ⌘⌥L, ⌘⌥N, ⌘⌥1 to ⌘⌥9), closed until you open it and
440 points wider while open, with the same tab bar: Logs, Network, Storage and Processes load for
its device on API lanes of its own, and the other panes say they're the main window's. Its tools
stay docked in that sidebar: no separate tool window follows a pop-out (#287). It is saved
by device. Its Logs pane on an Android device reads the guest's log on its own lane too
([Logs](#logs)). It is flat: the 3D device view stays in the main
window. It is seamless like the main window: its toolbar floats in the window's top area beside
the traffic lights, with no bar or line of its own, and its empty parts move the window. A
portrait phone's pop-out drags narrower than its toolbar (it keeps the device's shape down to 320
points tall): the buttons that don't fit move to a … menu at the toolbar's end, the dimmed 3D
toggle first and Pop Back In last. A watch's pop-out grows no larger than the size it opens at,
its screen 760 points tall (its sidebar can still widen it), and shrinks to the same 320-point
floor, where the screen is about a real watch's size.

A popped device that stops, shut down from resource mode, the CLI or a script, or an
emulator that went away, lets go of its connection at once: the pop-out says the device stopped
and keeps only Pop Back In, and the device comes back to the main window as one that isn't
running, never with its last frame. A pop-out asked for on a device that isn't connected yet (a
row's menu on a device that wasn't selected) waits up to 10 seconds for it, then gives up and
says so, so a later scan never pops it out unasked.

Each device's pop-out frame is kept in the settings file (`popouts`, by UDID or AVD name), so
popping the same device out again, in this run or the next, opens it where it was. A frame saved
on a display that's no longer connected opens on the nearest one that is, whole where it fits,
as the main window's restore checks its own frame. A frame also records the display it was on
(that display's bounds and scale) and whether the window was maximized or snapped to a zone
(`sim_core::window_place`, #288; snapped on Windows only, where Snap holds a window in its zone): on relaunch it reopens on that display where it is still
connected (where it was), follows the display when the displays were rearranged, falls back to
the work area of the display it overlaps most or the nearest when it is gone, keeps its size in
points, reopens maximized when it was, and fills the same zone of the new work area when it was
snapped. A file from before these fields reads as a plain frame, so older settings load
unchanged. The pop-outs open at quit reopen at launch (`popout_windows`). The windows open at run time through Rune's
`open_window`, which headless runs don't do: the `popped` scene shows the main window with its
device out, and the pop-out's own view is checked in the tests.


## DevTools host (#3862, part of #3842)

A debug-build host that inspects simee's own window, docked beside it. It holds a registry of
panels (each a type with a view and a JSON `snapshot`): a Console over simee's own log, the State
of the window, the Actions it dispatched and its Elements. It is behind the `devtools` Cargo feature, which release builds leave off:

```bash
cd desktop && cargo run --features devtools      # ⌘⌥J (Ctrl+Shift+J on Windows) opens it
scripts/check-devtools-absent.sh --build         # builds the release desktop and proves it has none of the host
```

- **The log.** The window's own lines go through `dlog!` (an `eprintln!` that also records the line),
  into a bounded ring (5,000 events) that fills from launch, so the Console shows what happened
  before it opened. No `tracing` dependency yet: the ring is `sim_core::devtools`, and a `tracing`
  layer can feed it later.
- **Redaction at capture.** Credential-shaped fields are replaced, and secrets in messages and
  field values are masked (`redact`'s rules plus `ghp_`/`sk-`/`xox`/AWS/JWT shapes and long mixed
  runs) before the ring stores an event, so no view, snapshot or export can show one.
- **The Console.** Level chips, a target filter, a find box (text or regex, case option), pause and
  clear, and a command line over a closed language (`help`, `clear`, `reset`, `level`, `show`,
  `hide`, `target`, `find`, `regex`, `case`, `pause`, `resume`, `export`). Nothing is evaluated.
- **State (#3849).** A read-only, foldable tree of the window's state: selection, panes, the device
  on stage, the queue and the settings, redacted by key and by shape before it shows or publishes.
- **Actions (#3849).** A ring of the last 500 `Action`s `poll` ran, each with when it ran, how long
  it took and whether it changed anything the State tree shows (a digest of the tree before and
  after; measured only while the host is open, `–` otherwise). The ring keeps a name and a redacted
  summary from launch, host open or not. **Pause** holds queued actions, **Step** runs the oldest
  held one and no more, **Resume** runs the rest in order; closing the host resumes. At most 500 are
  held; a queue that refills while paused drops the newest past that and counts them. The host's own buttons are not `Action`s, so they never enter the ring. Not in the panel
  yet: the API calls each action caused (#3849's Effects), which needs the API seam to name its caller.
- **Elements (#3850).** The presented frame's element tree (Rune's `Tx::read_elements`, the tree `--tree`
  prints): key, role, label, text and bounds, searchable and foldable; the host's own elements and the
  dock wrapper are left out. **Inspect** puts one transparent layer over the app: it outlines the
  element under the pointer (named, with its size) and a press selects it and turns inspect off.
  The selected element shows its rect, padding with border, margin, visible clip, scroll offset and
  layer (opacity, layer opacity, scale), and its computed styles: fill, border and text colors, font
  and radius, each with the theme token that holds it (`theme.card`, `accent.blue`, `type_::BODY`,
  `radius::MD`; `(no token)` where the value isn't the theme's). **Key**, **Path** and **Subtree** copy
  the element's key, its chain of keys from the root, or its subtree as nested JSON. The panel counts
  unkeyed controls and duplicate keys. Labels and text are redacted and cut to 120 characters, a
  frame to 1,500 elements. The tree is read only while the panel shows. Not yet: the source
  `path:line` of an element (Rune doesn't expose a build site), and editing a style.
- **Free while closed.** Closed, the host draws nothing, polls nothing and wakes nothing.
- **Persistence.** Dock side, size and the selected panel are the settings' `devtools`.
- **The API.** The `devtools` method returns a panel's snapshot (`console`: filtered with
  `min_level`, `target`, `find`, `regex`, `case`, `limit`; `actions`: the ring and the gate, cut by
  `find` (the action's name or summary) and `limit`; `state`: the tree; `elements`: the tree, cut by `find` and `limit`, with the lint and the
  selected element; `styles`: the selected element's box and styles with their tokens). The window publishes its snapshots to
  `<state dir>/devtools/host.json`; with no host running (every release build) the method says so.

Not yet: a detached window, the palette's commands and a chord scoped to focus inside the host,
and panels beyond these four (#3843, #3851).
