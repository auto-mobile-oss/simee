# Prototype specs (`simee-prototype`)

`crates/sim-prototype` is a pure-Rust port of AutoMobile's prototype spec host logic
(`src/features/prototype/*`), so simee can validate, patch and track a spec without a Node
process. It has no device code and no FFI; `sim-api`'s `prototype` method shows what it accepts on a
device, `prototype_export` writes it as Compose or SwiftUI code, or as a web page, and `prototype_stamp`
makes it an Android app of its own.

| Piece | Module | What it does |
| --- | --- | --- |
| Validator | `validate`, `semantic`, `policy`, `platform`, `state_types`, `check_pattern`, `contract`, `budget` | Walks the shared contract (`contract/prototype-spec-contract.json`) and reports the first error with a JSON path, in the order every host reports it. |
| Limits | `contract`, `validate` | 1 MiB to show (4 MiB in a bundle or a saved prototype, below), 2000 nodes per rendered screen (10000 per spec), depth 24, and the rest of the contract's `limits`; `large_budget` selects the budget a runtime advertising `prototype_large_budget_v1` raises. |
| Capability gates | `capability` | A gate names a capability and finds the fields that need it. `ValidationOptions::supported_capabilities` refuses a spec the renderer cannot draw: `$`: `Unsupported capabilities: a, b`. |
| Patches | `patch` | `add`, `replace`, `remove`, `test` on `/data` and `/state`, and `replaceNode`. Pure and atomic; at most 64 ops; the first error in op order wins. |
| Revisions | `revisions` | The specs the host saw land, per id: the first show is 1, each show or landed patch adds one, 20 kept per id, 32 MiB overall, session filters. |
| Conflicts | `conflict` | A host `/data` patch after a device data write needs a `baseRevision`, and conflicts when a newer write touched an overlapping path (`DataPatchGuard`); `parse_patch_reply` keeps the well-formed fields of a device's answer. |
| Events | `events` | One bounded buffer (64) per session, device and prototype; the high-water sequence drops duplicates and late arrivals; delivery is destructive and filtered. |

## Share bundles and saved prototypes

A share bundle is a zip (`bundle`), a saved prototype a directory (`saved`). Rust, Kotlin
(`ondevice/android/protocol`, `prototype-saved`) and Swift (`ondevice/ios/prototype-agent`) read
them with the same limits and refuse them with the same codes; the cases in
`ondevice/test/fixtures/prototype-bundle` run in all three.

| What | Limit |
| --- | --- |
| `spec.json` | 4 MiB (4,194,304 bytes), the spec size of `prototype_large_budget_v1`, whose data and list limits apply too |
| `bundle.json` | 64 KiB |
| Images and fonts | 4 MiB an image, 2 MiB a font, 16 MiB together |
| Media, one file | 64 MiB; captions 256 KiB (262,144 bytes) |
| Media, one bundle | 16 files, 128 MiB together: the live upload's limits (`ondevice/schemas/prototype-asset-contract.json`) |
| Entries | 52: 36 that are not media, plus 16 media files |
| Expanded, and the zip itself | 148 MiB plus 64 KiB (155,254,784 bytes): images and fonts, the spec, the manifest and media |

A media file is `media/<sha256>.<ext>`, with `mp4`, `webm`, `m4a`, `mp3`, `ogg` or `vtt` for its
type. In a bundle it is stored, never deflated (`method_unsupported`), so a reader hashes it where it
lies and never inflates it. Media doesn't count toward the 100 to 1 compression ratio.

A bundle with media says `bundleFormatVersion` 2 and lists its files under `media`; a saved prototype
says `formatVersion` 2. Without media both are version 1 with no `media` key, as before, so older
readers still open them. Version 1 with `media`, and version 2 without any, are `manifest_invalid`.

The spec decides which files a bundle carries: every asset a player, a queue or a caption track names,
and as images its posters and queue artwork. A `media:` id (the device's own library) and an id with a
`{placeholder}` name no file. One that is missing is `asset_missing`, one that nothing names is
`unreferenced_asset`.

What this doesn't do:

- `show` and `prototype_export` still take a spec of at most 1 MiB, on both platforms. `save` takes
  4 MiB and is Android only. The iOS viewer loads and shares a larger spec, but reports its size
  instead of drawing it.
- Only CtrlProxy plays a saved prototype's media: it keeps the files with the prototype and its
  `videoPlayer` reads them there. Neither viewer app (ProtoViewer on Android, the prototype library on iOS)
  has the `media` module, so both refuse to import a spec that uses it, as they did before.
- ProtoViewer reads a bundle of at most 20 MiB plus 64 KiB, the limit without media, because it holds
  what another app or a link sends it in memory.
- Each viewer's library holds 100 MiB, so a bundle near the media limit wouldn't fit in one.
- The node, image and depth limits are unchanged. Nobody has measured a renderer at ten times them
  (#4054).

## As a web page

`simee prototype-export spec.json --format web -o page.html` writes one HTML file. It opens from disk in a
current browser, draws the spec in a device frame, and asks the network for nothing: its policy allows the
script it holds, by hash, and `data:` images. The controls turn the frame, zoom it, pick a screen of the
outermost stack, and set a foldable's posture; a tap on the prototype does nothing.

The script is AutoMobile's own page renderer, minified (`crates/sim-prototype/src/web_page/page.js`; NOTICE.md
beside the crate says which commit). It is carried as a file, so building or running simee needs no JavaScript
tools. The Rust around it (`web_page`) writes the document, the spec as JSON and the images.

| What | Rule |
| --- | --- |
| The page | At most 2 MiB (2,097,152 bytes), of which the script is 221,309 |
| Images | The ones given as `assets`, in that order, each while it fits. One that doesn't is drawn as an empty box and listed in `images_missing`. They aren't scaled down or compressed again |
| An image with no size of its own | One point a pixel, on every frame |
| Frames | `--frame`: `pixel-9` (default), `iphone-16` and 12 more; an unknown name lists them |

What the page doesn't do yet:

- Icons are a box with the first letter of the name (`icons_missing` lists them): the shapes aren't in simee.
- `webView`, `loadingIndicator`, `contextMenu` and `popover` are a box with the type's name.
- A node's `testTag` is its element's `data-testid`; a node's `id` isn't in the document.
- The script draws everything, so a browser with scripts off shows a sentence, and a tool that doesn't run
  them sees no screen.
- A JPEG's rotation tag is applied on every frame, though Android ignores it.
- A page holds one revision of one prototype.

### A page that follows the prototype

`simee prototype <device> serve --id home`, with `simee serve` running, prints the address of a page that draws
the prototype as last shown and loads it again on each `show` and `patch`. `url` is the list of the device's
prototypes, `page_url` the one asked for; add `&frame=iphone-16` to it for another device frame. Images are the
ones sent with `show` or `save`. A page loaded again starts at the first screen.

The server is a thread of the process that answered the call and ends with it, on `stop`, or after 30 minutes
with no page open. It listens on a free port of 127.0.0.1 and nowhere else, and answers `GET` only. The address
holds a random token (128 bits), new each time it starts. A request without it gets a 404, one whose `Host`
isn't `127.0.0.1` or `localhost` with that port a 421, and one whose `Origin` is another site a 403.
AutoMobile's server can also listen on the network (`remote`) and at a `port` or idle time of the caller's
choice; this one doesn't.

## As an MCP resource

An MCP client reads a prototype this server has shown by its id, in each of `prototype_export`'s formats. `{id}`
is percent-encoded as one path segment, and AutoMobile's spelling (`automobile:prototype/{id}/web`) names the same
resource.

| URI | Contents |
| --- | --- |
| `simee://prototype/{id}/web{?device,frame,revision}` | The web page above (`text/html`), with the images its device was sent. Without `frame`, `pixel-9`, or `iphone-16` when it was shown on iOS |
| `simee://prototype/{id}/embed{?device,revision}` | The embed envelope (`application/json`) |
| `simee://prototype/{id}/compose{?device,revision}` | Jetpack Compose source (`text/x-kotlin`) |
| `simee://prototype/{id}/swiftui{?device,revision}` | SwiftUI source (`text/x-swift`) |

- `revision` is one of the 20 kept at most; without it, the latest. `_meta` holds `device`, `revision`, `revisions`
  (the kept ones), `deviceRevision` when it is known, `frame` (web), `sha256` and `warnings`.
- A dismissed prototype still answers until the server ends. One that was only saved doesn't, as in AutoMobile.
- An id shown on several devices is refused until `device` names one. AutoMobile keeps one history an id, so it
  has no such parameter.
- The tool does the same: `prototype_export {id, format, device?, revision?}`. A read writes no file.
- A subscription says when the prototype has a new revision.
- A client limited to some devices is told a prototype shown on another was never shown.

Not in it: `variant` and `mcpSessionId`, since simee keeps no variant groups and doesn't record which client showed
a revision (a URI with either is not found); `frame` for `compose` and `swiftui`, whose source has no preview to
size; and `resources/list`, which has the templates but not each shown id.

## As an Android app of its own

`simee prototype-stamp spec.json -o news.apk` writes a signed APK, which `simee install` puts on a device
beside other prototypes, with its own icon, name, data and link scheme (#4050). It runs on the host and needs no
Android SDK, JDK or Gradle: simee changes the compiled manifest and resource table of a template app and signs
the result itself.

| What | Where it comes from |
| --- | --- |
| Package | `dev.jasonpearson.automobile.app.`, the spec's `id` as letters, digits and `_`, and 8 hex digits of its SHA-256. One id is always one app, so stamping again makes an update. The provider authorities start with it |
| Name | `--label`, else the id in words |
| Icon | `--icon` names a PNG or JPEG `--asset`, fitted whole into the part a launcher shows. Without it, the name's first Latin letter or digit; a name with neither keeps the template's |
| Themed icon | The image's outline where it has transparency, else the letter |
| Color behind the icon | `--icon-background`, else the theme's `primary`, else its `seed`, else the template's gray |
| Splash screen color | `--icon-background`, else the theme's `background`, else its `surface`, else the template's gray. One color for light and dark: the `light` colors, or the `dark` ones when the theme's `mode` is `dark` |
| Permissions | What `requires.permissions` are on Android (`contract/prototype-platform-permissions.json`), `USE_BIOMETRIC` for the `biometric` module, `POST_PROMOTED_NOTIFICATIONS` for a `progress` with `promote: true`, and `INTERNET`, which every AutoMobile prototype app declares |
| Links | `amp-<id>://` opens the app at the spec's `links`. An id with anything but lowercase letters, digits and single dashes, or one that ends like a digest, gets the digest in its scheme too |
| Signature | APK Signature Schemes v2 and v3, with an RSA key simee makes on first use in `prototype-apps/` in its state directory, readable by you alone. Deleting it means uninstalling the apps before a new stamp installs |

`--asset id=path` gives an image, font, video, audio or captions file the spec names; the result lists the ones
not given in `assets_missing`. The limits are `show`'s, so an app holds at most 128 MiB of media. Video and audio
are stored unpacked, so a player can seek in them.
A stamped spec can be up to 4 MiB.

simee picks the template from the capabilities the spec needs, out of a table in `sim_core::prototype_template`, and
says which it was in `template.name`. `scripts/ondevice-build.sh android` builds both:

| Template | APK | For |
| --- | --- | --- |
| `base` | `prototype-app-shell-base-debug.apk`, 5,503,433 B | every spec without a map. It links no HTTP library; only a spec that [signs in with a real provider](#signing-in-with-a-real-provider) gets a transport |
| `map` | `prototype-app-shell-map-debug.apk`, 23,834,837 B | a spec with a `map` (#4684): the same shell with MapLibre, whose HTTP client refuses every request ("The `map` node on Android" below) |

Both are the Bazel builds of 2026-12-28, with all four ABIs: `libmaplibre.so`, compressed, is 17.9 MB of the
`map` one. The app stamped from a template is about its size.
Stamping one takes 20 ms with `base` and 47 ms with `map` on an M3 Max
([benchmarks.md](benchmarks.md#prototypes-stamping-an-app)).

R8 shrinks their code, not their resources, which stamping finds by name, and renames nothing (#5729). Without it
`base` was 25,557,679 B. A prototype names its icons in its spec, where R8 can't see them, so
`prototype-app-shell/icon_keep_rules.py` writes the rules that keep them from the contract's `iconName`, and the
`shrunk_icons` tests fail when a template lacks one.

The licenses of the libraries in an app, full texts included, are in the APK as `assets/licenses.txt`
(`unzip -p app.apk assets/licenses.txt`), which stamping keeps (#5713). A template's build fails when it links a
library whose license nobody read (docs/bazel.md "License notices").

A spec whose template isn't built is refused with that template's name. An APK says in its `capabilities.json`
which template it is. simee takes `--template`, then `SIMEE_PROTOTYPE_TEMPLATE` in the environment of the process
serving the call, then the newest of `prototype-template/` beside simee or one directory up and the checkout's
`ondevice/out/android/`.

It is refused, with nothing written, when:

- the spec needs a capability the template doesn't list in its `capabilities.json` (its network and shaders; a map, when
  `--template` names `base`). A spec that [signs in with a real provider](#signing-in-with-a-real-provider) may make
  `request` actions. A value from an event (`{"event": "/reply"}`), `upsertData` and `maxItems` work without the
  realtime module; channels don't;
- `requires.background` names work that needs a foreground service;
- an asset is a shader;
- the template's manifest still names the template's package after stamping, so another app would clash with it.

The app draws to the edges of its window: the page is the theme's `background`, there too. `safeAreaPadding` keeps
content clear of the system bars. On a `topAppBar` (`"edges": ["top"]`) and a `bottomNav` (`["bottom"]`) it leaves the
bar's own color behind the system bar; on the column around them, the page's color shows there.

What this doesn't do yet:

- No release ships the templates (#2459), so today it takes a checkout that has built them.
- No `https` links, and nothing lists or expires stamped apps.
- The window behind the first frame, after the splash screen, stays light.

### Where a start's time goes

`scripts/bench/prototype-frame.py` times the way from a spec to its first rendered frame on [host ART](host-app.md), in
four phases: *validate* (the JSON, the contract, limits and capability gates), *send* (the app stamped and signed, its
mappable copy, the sandbox check, the process started), *load* (the runtime, the framework, the APK, the activity, the
spec read again in the app) and *render* (composition, layout, drawing, pixels). What no step covers is a row of its own.

```bash
python3 -I scripts/bench/prototype-frame.py --template unshrunk=<template.apk> --template r8=<other.apk>
```

It runs three specs of its own (a small app, a team chat, a professional network) three ways: `cold` with none of
simee's caches, `new` as an agent's next spec finds them, and `again` for the same app in a new process. With `--patch` it also
times a patch to each app [while it runs](#with-no-device-host-art), the third one after the app starts: the whole call, and from the
request's arrival to the first and last frame with the change. The numbers are in
[benchmarks.md](benchmarks.md#prototypes-on-host-art-from-a-spec-to-the-first-frame-5729).

## As an iOS simulator app of its own

`simee prototype-stamp spec.json --platform ios -o News.app` makes a simulator app (#4052) from the viewer
`scripts/ondevice-build.sh ios:prototype-viewer` builds, on a Mac: AutoMobile's app that is the prototype agent
with a window of its own. `simee install` puts it on a simulator beside other prototypes. It shows its spec
when it is opened; `prototype_launch` starts it with nothing inserted, and `prototype` then drives it as it drives
any app with the agent. A spec shown that way is gone at the next start: the app opens the one it was made with.

| What | Where it comes from |
| --- | --- |
| Bundle id | The Android package with `-` for `_`. One id is always one app |
| Name, icon, color behind it | As on Android; the icon is one opaque picture whose corners iOS rounds. Without a color from the caller or the theme it is the viewer's blue |
| Permission reasons | `requires.permissions`: each one's `purpose` is the text iOS shows when the app asks. It has no text for a permission the spec doesn't name |
| Links | `amp-<id>://`, as on Android |
| Entitlements | The app's own Keychain group, so two prototypes don't read each other's secure values |
| Signature | Ad hoc, by macOS's `codesign`. A simulator takes it; a phone doesn't |

An app of its own can post and schedule notifications, which a prototype inside another app can't. simee takes
`--template`, then `SIMEE_PROTOTYPE_VIEWER`, then the newest of `prototype-viewer/` beside simee or one directory up
and the checkout's `ondevice/out/ios/`. Refused, with nothing written: a capability the viewer lacks, background work
other than a push, and assets other than images, fonts, MP4, M4A, MP3 and WebVTT captions (iOS can't play WebM or
Ogg). Video and sound given with `--asset` are files of the app, which plays them; it has no network for a URL. A
folder at the path that isn't such an app is never replaced.

## Showing one on a device

`prototype` has the same actions and answers on both platforms; what draws the spec differs:

| | Android | iOS simulator |
| --- | --- | --- |
| Drawn by | the CtrlProxy app, over any app | the prototype agent, in a window over the app it was inserted into |
| Start with | `ctrlproxy {action: install}`, then `enable` | `prototype_launch {bundle_id}` on your own app or on one `prototype_stamp` made, from the same server |
| Reached over | CtrlProxy's WebSocket, forwarded by `adb` | a loopback socket with a token per launch |
| At a time | several | one: a new one takes its place |
| `save`, `list_saved`, `delete_saved` | yes | no: nothing keeps a prototype without the app |
| `assets` | images, fonts, shaders, video, audio, captions | images, video, audio, captions |

Prototypes on iOS have been checked on iOS 27.2 simulators only.

Both dismiss what they show when the server's connection closes, so run a `simee serve` (or
`simee mcp`) for as long as the prototype should stay.

### With no device: in the host

`prototype_run` (#4061) runs a spec in simee's own process, on any host, for checks in CI or by an agent with no emulator:

```json
{"spec": "/specs/cart.json", "steps": [{"tap": "add"}, {"await_event": {"name": "added"}}]}
```

| Step | What it does |
| --- | --- |
| `{tap: node}` | runs the node's `onTap`; `node` is an id or a `testTag` |
| `{type: {node, text}}` | gives a text field a new text |
| `{patch: ops}` | changes the spec, as `prototype {action: patch}` does |
| `{advance_ms: ms}` | moves the prototype's clock and fires the timers due |
| `{await_event: {name?, kind?, within_ms?}}` | the next such event, moving the clock at most `within_ms` (5000) for it |
| `{inspect: true}` | the screen at that point |
| `{screenshot: true}` or `{screenshot: "/abs/shot.png"}` | the screen drawn, as PNG ("With an installed browser" below) |
| `{tap: {x, y}}` | a tap on that pixel of the screenshot |

The answer has a row per step and the last `screen`: the state, `/data`, each stack's path, each pager's page and the nodes on
screen with their text. The first step that fails ends the run, and `simee prototype-run` then exits non-zero.

- Time is the prototype's own clock, so a run with timers takes no real time and gives the same answer each time.
- What needs a device is refused by name when a step reaches it: `request`, `platform` and `scrollTo` actions, and values read from
  a platform, an event or the clock.
- A node under `visibleWhen` or `openWhen` is listed with `conditional: true` and can't be tapped or typed into. A `repeat` is
  listed once, and `onAppear`, `enabledWhen` and a control's own change (a switch, a slider) aren't run.
- Nothing is drawn unless a step asks for it. Nothing is kept after the call.

#### With an installed browser: screenshots and taps by coordinates

`{screenshot}` and `{tap: {x, y}}` draw [the web page](#as-a-web-page) of the prototype as it stands in a Chromium or Chrome
already on the computer, headless. Nothing is downloaded or bundled, and no Node is used: simee speaks the DevTools protocol.
The browser is looked for only when a step needs it, and a call without one is refused before any step runs, with the
command that installs one.

| What | Rule |
| --- | --- |
| Which browser | `CHROME_BIN`; else `chrome`, `google-chrome`, `google-chrome-stable`, `chromium`, `chromium-browser` or `microsoft-edge` on `PATH`; else where Chrome, Chromium and Edge install on macOS and Windows. With `simee serve` running, its environment is the one read |
| Install | `brew install --cask google-chrome`, `sudo apt-get install chromium`, `winget install Google.Chrome` |
| Screenshot | the screen of the device frame `frame` (`pixel-9`: 411x923), one pixel a point. `x` and `y` are its pixels. `browser` in the answer says what drew it |
| Tap | what the page draws at the point decides: the innermost node there with an `onTap` runs it. A disabled control, a part of a node with its own action (a tab, a toolbar item) and a control's own change (a switch) are not run |
| Drawn, so tappable | what `visibleWhen` and `openWhen` show, which `{tap: node}` refuses, and each item of a `repeat`, when the actions need nothing from the item |
| Lifetime | one browser per call, stopped by its PID when the call ends: asked to close, then its process group (a Job Object on Windows) killed. A `simee` that is itself killed takes the browser with it, and leaves the profile directory (`simee-chrome-*`) in the temporary directory |
| Network | none: the page's policy allows none, and the browser's proxy is a closed port with no name resolving. On Linux and macOS the protocol goes over a pipe, so no port is opened; on Windows over a loopback port |
| Sandbox | Chromium's own. Where it can't start one (root, some containers and Linux policies) it is started again with `--no-sandbox` |

The page is the web export's, with its limits: icons are letters, images are empty boxes (`images_missing`: `prototype_run`
takes none), and `webView`, `loadingIndicator`, `contextMenu` and `popover` are boxes. The status bar shows the time of day,
so two screenshots of one screen can differ there.

### With no device: host ART

On an Apple silicon Mac, `device: host-art` shows a spec with no emulator (#5769, experimental). `show` stamps the spec into
[an app of its own](#as-an-android-app-of-its-own) and runs it with [host_app](host-app.md)'s runtime and sandbox. The app stays, so a
patch changes the running app:

```json
{"device": "host-art", "action": "show", "spec": "/specs/home.json"}
{"device": "host-art", "action": "patch", "id": "home", "patch": [{"op": "replace", "path": "/data/title", "value": "Hello"}]}
```

The patches, revisions and conflicts are the ones every device has, checked by the same code, and the answers are the same. `via`
says which way a call went: `host_art`, `ctrlproxy` or `prototype_agent`.

| Change | What happens |
| --- | --- |
| `/data`, `/state` or a whole node (`replaceNode`) | `patch` changes the running app; it keeps the rest of its state, what was typed and how far a list was scrolled |
| anything else: the window, the theme, storage, the requirements, an asset, the label | `patch` refuses it and says so; `show` the new spec, which starts a new app with the spec's own state (`restarted: true`); its revisions go on from the last |

- A patch's `screen` says when the change was on the screen: `first_frame_ms` and `last_frame_ms` count from the request's arrival in
  the app, `texts` is what the screen says then, and `settled` is false for an animation that goes on. It is null when the app
  didn't say in time. The frames are drawn by Android's own code and recorded, not turned into pixels.
- It takes `show`, `patch`, `dismiss`, `status`, `inspect` and `await_event`. Mock backends, requests through the host, saved
  prototypes, device media and `simulate` need a device.
- At most two apps run at once, each one process for one stamped app. A third `show` ends the one unused the longest and names it in
  `ended`. One that no call was about for 5 minutes ends too, and the next call says why it is gone.
- The apps belong to the server that started them (`simee serve` or `simee mcp`) and end with it, also when it is killed: each ends
  itself when its socket closes. One that doesn't is ended by the next `show` of any simee, which knows it by its PID and start time.
- The app has no network, and can't open a socket. The one it is started with goes to simee alone, and what comes back over it is
  untrusted: a line over 16 MiB, or 32 MiB between two calls, ends the connection.

### Video, audio and captions

An `assets` file is known by its first bytes. Images, fonts and shaders go in one message. MP4, WebM, M4A,
MP3, Ogg and WebVTT go in pieces, so that neither side holds a whole file in memory (#4053):

1. `put_prototype_asset_begin {id, mimeType, size, sha256}` is where the device refuses what it has no room for.
2. `put_prototype_asset_chunk {id, offset, dataBase64}`, 1 MiB at a time and in order, is appended to a partial file.
3. `put_prototype_asset_commit {id}` checks the length, the type, the SHA-256 and, for captions, UTF-8, and
   gives the file its name. `put_prototype_asset_abort {id}` drops it.

To an app on a simulator simee writes the file into the app's container instead
(`Library/Caches/automobile-prototype-media`) and names it in the commit's `file`; the agent takes it over and
checks it by the same rules. The result's `media_sent` says which way was used, `file` or `chunks`.

A file holds at most 64 MiB, captions 256 KiB; a device holds 16 files and 128 MiB, unfinished uploads
included. A refused upload leaves no partial file, and the prototype isn't sent. The error ends with the
reason both platforms share, so `(sha256_mismatch)` (the bytes aren't the ones declared) is told apart from
`(count_limit)` and `(total_limit)` (the device is full; nothing is dropped to make room). The files go when
the server's connection closes, as images do.

### Requests and channels through the host

A `request` action and a channel are made by the host unless the spec says `via: "device"`. simee makes
them on both platforms, from the server that showed the prototype, while it is shown:

- **HTTP** with the spec's method, headers and body, up to 5 redirects (another origin gets none of the
  spec's headers, and `https` never leads to `http`), 256 KiB of response, 10 s unless `timeoutMs` says
  otherwise (30 s at most), 4 at a time per device. A JSON response arrives as JSON, anything else as text.
- **Channels**: WebSocket and server-sent events, 8 open per device, messages up to 64 KiB. A WebSocket is
  pinged every 25 s. The device opens a lost channel again, resuming an event stream with `Last-Event-ID`.
- **Destinations**: public addresses, and private ones except the ports of AutoMobile's daemon and
  CtrlProxy. `localhost`, loopback and link-local addresses are refused (`blocked_destination`), so a
  server on this Mac is reached by its address on the local network. A name is resolved once, and every
  address it gives must be allowed.

### Mock backends

`define_backend` gives a prototype a server without one: simee answers what the spec sends to
`https://<backend_id>.mock.automobile.invalid` (`wss://` for a WebSocket) in its own process, with no
address looked up and nothing sent. The definitions are AutoMobile's, and plain data:

```json
{"action": "define_backend", "backend_id": "chat", "definition": {
  "collections": {"messages": [{"id": 1, "room": "general", "text": "Hi"}]},
  "rooms": [{"path": "/rooms/:id", "relay": true}],
  "broadcasts": {"messages": {"room": "/rooms/{item:/room}", "frame": {"type": "message", "message": "{item}"}}},
  "actors": [{"on": {"route": "POST /messages"}, "afterMs": 800,
              "do": [{"append": "messages", "value": {"room": "general", "text": "On it!"}}]}]
}}
```

- **Collections** answer like json-server: `GET` with filters, `q`, `_sort`, pages and cursors, and `POST`,
  `PATCH`, `PUT` and `DELETE`, which change what later requests see. **Routes** give a fixed answer and win over
  collections; **faults** fail every nth request or a share of them; `latencyMs` delays each. With a `seed` the
  same requests get the same delays and faults.
- **Rooms** hold the WebSockets and event streams open to their path: `onConnect` greets, `timeline` sends
  scripted frames, `echo` and `relay` pass on what a client sends. A write to a collection with a **broadcast**
  is sent to a room. `publish {backend_id, room, frame}` speaks to a room as the other side.
- **Actors** write to collections some time after a request, or every so often. As in AutoMobile an actor's
  write is not broadcast.
- `backend_log {backend_id, since}` lists the requests answered and the frames seen, the latest 200.

A device has up to 16 backends of up to 1 MiB each. They are kept until `clear_backend`, a new definition of
the same id, or the end of the server; `mock_backends` on `show` defines them along with the prototype.
`status` lists their ids. Only what goes through the host reaches them, so not `via: "device"`.

## Simulating what the device reports

`prototype {action: simulate}` gives a shown prototype what a device would, without changing the
device. It works the same way on Android and on iOS simulators:

| `simulate` | Effect |
| --- | --- |
| `event: battery.changed`, `power.changed`, `audio.changed`, `connectivity.changed` with some of the module's values | `/platform/<module>` shows them, over the device's own, and the handler runs |
| `event: location.updated` with `latitude` and `longitude` (and any of the fix's other fields) | `/platform/location` shows the fix, `location.request` answers with it, permission or not; the event carries only `accuracyM` and `approximate`, as a real one does |
| `event: ble.adapter` with `state` and `peripherals` | the `ble.*` calls answer from those peripherals ("Bluetooth Low Energy" below) |
| `event: cast.routesChanged`, `cast.session*`, `cast.remoteVolume` | the simulated cast route ("Casting" below) |
| any of these with `data: {}` | back to the device's own readings |
| `event: sensors.shake`, `biometric.attemptFailed` with `data: {}` | the handler runs |
| `event: auth.sessionExpired` with `data: {}` | the fake sign-in ends as if its time were up, and the handler runs; refused when nobody is signed in |
| `event: commerce.entitlementsChanged` with `data: {productId, change}` | a held product changes: `renew`, `expire`, `refund`, `gracePeriod` or `billingRetry`; the handler runs when what is held changed |
| `event: commerce.entitlementsChanged` with `data: {transactionId, resolution}` | the open `pending` or `deferred` purchase is `approved` or `declined` |
| `event: realtime.frame` with `channel` and `data` | the frame arrives on that channel |
| `call` with `outcome: {result}` or `{error}` | the next such call gets that answer |
| `call: mediaLibrary.pick` or `camera.capture` with `outcome: {result: {files: [...]}}` | the next one gets those host files, as device media items (below) |
| `call: audioRecorder.stop` with `outcome: {result: {files: [...]}}` | the next one gets that audio file as its recording ("Voice notes" below) |

A simulated value holds over later readings of the device, in that prototype alone, until `{}` or the
next `show`. `status` reports the module's mode as `simulated`, and events and call results made
this way carry `simulated: true`. A value the module doesn't have, or one out of range, is refused and
changes nothing.

### Pictures and videos from the host

A pick or a capture gives a prototype *device media items* (#4055). An item is an object in `/data`:
`{asset, kind, mimeType, width, height, bytes, durationMs, name, source, createdAt, thumbnail}`, without
the fields it has no value for. `source` is `injected` for a host's file and `microphone` for a voice note. `asset` is its id, `media:` and a UUID the device mints, and `thumbnail`
that id with `/thumb`: a JPEG of at most 512 pixels. A spec shows one with `{"type": "image", "asset":
{"data": "/photo/asset"}}`, a tab with `"image": {"data": "/photo/thumbnail"}`, a repeat row with
`"asset": "{item.thumbnail}"`. simee refuses a spec or a patch that names a `media:` id itself.

Answer the next call with host files:

```json
{"action": "simulate", "id": "draft", "call": "mediaLibrary.pick",
 "outcome": {"result": {"files": ["/Users/me/one.jpg", "/Users/me/two.png"]}}}
```

A pick takes 1 to 64 absolute paths, a capture exactly one: `.png`, `.jpg`, `.jpeg`, `.webp`, `.mp4` or
`.webm`, and the bytes must be what the name says. `mediaLibrary.pick` writes the item itself, or a list of
them when its `maxItems` is over 1. A call that asked for images and is answered with a video, or for fewer files
than it is given, fails with `platform_error`. `{"error": {"code": "cancelled"}}` is a cancel. A call
nobody answered is `unavailable`: there is no system picker and no camera behind these yet (#4076, #4077), so
a spec with a `cameraPreview` is refused.

`prototype {action: media}` works on the items of the prototype `id` that is shown:

| `op` | |
| --- | --- |
| `list` | `items`, oldest first |
| `pull` with `item` and `path` | writes the item's bytes, or its thumbnail's, to an absolute host path; returns `bytes` and `sha256` |
| `inject` with `files` | makes items without a call, from the files above or from `.m4a`, `.mp3` or `.ogg` audio; `into: "/data/photo"` writes the item there, or the list of several |
| `remove` with `item` | deletes one |

The files travel as [video and audio](#video-audio-and-captions) do, with `item: true` in the `begin`, which
also lets PNG, JPEG and WebP through. `put_prototype_media_item {id, upload, name}` then moves the upload into
the item store, out of reach of any cleanup of uploads. Sizes, thumbnails and drawing all apply EXIF orientation.
An image or a recording is at most 32 MiB and a video 64 MiB; a prototype's items are at most 64 and 512 MiB together, and a
full store refuses. If one of several files is refused, the others are taken back. iOS can't open WebM or Ogg: such an
item has no size, duration or thumbnail there. A `videoPlayer` whose source is `{data}` plays a
picked video, and loads the next one when a pick writes another ("The `videoPlayer` node" below).

Items belong to their prototype: another `show` of the same id keeps them, and they are deleted once it has
left the screen. They leave the device only through `pull`, and neither side logs names or bytes. A value
kept by `storage` can outlive its item, and then draws the placeholder.

CtrlProxy and the prototype agent of `prototype_launch` take items and advertise
`prototype_platform_mediaLibrary_v1`, `_camera_v1`, `_camera_capture_v1` and `_media_items_v1`. ProtoViewer, the iOS
Viewer, saved prototypes and stamped apps don't: no host hands those files, and they have no other way to
get a picture.

### Voice notes

A spec with `audioRecorder` in `requires.platform` and the `microphone` permission records what the device
hears (#4055). `audioRecorder.start` opens the microphone, `audioRecorder.stop` with `"into": "/data/note"`
writes the recording there as a device media item (mono AAC, `audio/mp4`, `source: microphone`), and
`audioRecorder.cancel` throws it away. `media {op: pull}` copies it to the host.

- `/platform/audioRecorder` has `status`, `level` (the loudest sample since the last reading, 0 to 1) and
  `elapsedMs`, ten times a second while it records. `audioRecorder.statusChanged` fires when the status changes, not for each reading.
- `maxDurationMs` is at most 300000, five minutes, which is also the default. At the limit the microphone
  closes and the recording waits for `stop`; another `start` drops it.
- One recording runs at a time on the device. A second `start` fails with `too_many_in_flight`, and a `stop` with
  nothing recorded with `unavailable`.
- When the prototype leaves the screen or the device locks, the microphone closes and the recording waits for
  `stop`. `start` is `unavailable` until it is back.
- A dismissal, another `show`, a lost connection and a patch that leaves no `audioRecorder.stop` in the spec
  close the microphone and delete an unfinished recording. A `persistent` prototype records on without a connection,
  up to the limit.
- Without the permission `start` fails with `permission_denied`, and the status says so. CtrlProxy can't show
  Android's dialog from an overlay: grant it with `adb shell pm grant dev.jasonpearson.automobile.ctrlproxy
  android.permission.RECORD_AUDIO`. On iOS the app the agent runs in is asked, so its Info.plist needs
  `NSMicrophoneUsageDescription`; without it, or without an audio input, the module isn't there.

In an app made with `prototype_stamp` (#5704) the same calls work, with these differences:

- The first `start` asks for the microphone with Android's own dialog, and records once the user allows it.
  "Don't allow" is `permission_denied`; after two refusals Android shows no dialog any more. Where the
  app can't ask, for one because the device has no microphone, `start` is `unavailable`.
- The app declares `RECORD_AUDIO` only when the spec has `microphone` in `requires.permissions`, which the
  validator demands of a spec with an `audioRecorder` call.
- The app can play the recording: a player whose source is `{"data": "/data/note"}` loads it as soon as `stop` has
  written it there, and loads again for the next one.
- Recordings are in the app's cache and no host can pull them. They are deleted when the activity is closed or
  made again, as after a rotation, and what a killed process left goes at the next start.

To do without a microphone, answer the calls:

```json
{"action": "simulate", "id": "draft", "call": "audioRecorder.start", "outcome": {"result": {}}}
{"action": "simulate", "id": "draft", "call": "audioRecorder.stop", "outcome": {"result": {"files": ["/Users/me/note.m4a"]}}}
```

The first shows `recording` and opens no microphone. The second takes exactly one `.m4a`, `.mp3` or `.ogg` file, and ends a real
recording if one runs. The level can't be simulated. On simee's own Android emulator `mic_source {source:
"tone"}` gives the guest a sound to record.

CtrlProxy, the stamped app shell and the agent of `prototype_launch` advertise `prototype_platform_audioRecorder_v1`. On
Android those two are the only ones that link `ondevice/android/prototype-recorder`, where the recorder is.
ProtoViewer, the iOS Viewer and saved prototypes don't record.

## Scheduled notifications

`notifications.schedule` takes what `notifications.post` takes and `delaySeconds`, 1 to 604800. Until it is due the
notification is under `pending` in `inspect`'s report, with its `fireAt`, and counts toward the limit of active ones.
`notifications.cancel` removes it, and a `post` with its id replaces it. When it comes, `notifications.scheduledFired`
runs; if the prototype is closed by then, it runs when the prototype is next shown.

To see tomorrow's reminder now, step the prototype's clock (#4093):

```json
{"action": "simulate", "id": "draft", "advance_time_ms": 86400000}
```

Each scheduled notification of that prototype comes closer by that much, and what is due is posted by the system at
once, in the order it would have come. A step is at most a week. It is sent an hour at a time, so a handler of
`notifications.scheduledFired` that schedules the next one sees that one come too, up to an hour late. The prototype
has to be on screen: after its app was killed, show it again first.

On Android (#4092):

- It comes on time while the app is on screen. In the background Android may deliver it late, by up to three quarters
  of the delay and at most an hour: an exact alarm there needs a permission that these apps don't ask for.
- It comes even if Android has ended the app's process. After a restart of the device, or after "Force stop", it comes
  when the prototype is next shown.
- Its text and pictures wait in the app's private files, outside backups, and are deleted when it comes or is canceled.

## Simulated push

A prototype can be sent a push without a push service (#4093):

```json
{"action": "simulate", "id": "chat", "event": "notifications.push",
 "data": {"type": "message", "data": {"id": "m2", "sender": "Grace"},
          "notification": {"title": "Grace", "body": "Lunch?", "channel": "chat"}}}
```

`type` is a name of your choice. `data` is any object, and `notification` an alert: `title`, `body`, `channel`, `group`
and `badge`. The whole push is at most 4096 bytes, as with APNs.

- A spec with a `notifications.push` handler (`prototype_platform_push_v1`) gets the push, and nothing is posted. The
  handler reads `{"event": "/type"}` and `{"event": "/data/sender"}`.
- Without a handler the `notification` is posted by the system, on its `channel` or else the first declared one. A tap
  on it runs `notifications.opened` with the push's `data`, so it can open a screen. Each push posts one of its own.
  CtrlProxy draws a full-screen prototype above Android's notification shade: dismiss it to reach the notification, and
  the handler runs when the prototype is next shown.

The answer has `handled`, whether a handler took it, and `delivery`: `foreground`, or `background` while the app is
behind another. A notification that can't be posted, for example without the permission, is an error, and the prototype
gets no event. On iOS this needs the viewer or a stamped app, as every notification does.

An app of the prototype's own (`prototype_stamp`) needn't be running. Name it with `bundle_id`:

```json
{"action": "simulate", "id": "chat", "bundle_id": "dev.jasonpearson.automobile.app.chat", "event": "notifications.push",
 "data": {"type": "message", "data": {"id": "m2"}, "notification": {"title": "Grace", "channel": "chat"}}}
```

- In a running app the push goes to the prototype as above. On iOS that is the app the last `prototype_launch` of the
  same server started; any other gets the push from the system.
- Otherwise `delivery` is `notification` and `handled` is false: no handler can run, so the system shows the
  notification. A tap opens the app and runs `notifications.opened` with the push's `data`. A push without a
  `notification` is an error, since there is nothing to show.
- On Android the app's own receiver takes the push; only the shell can call it. On iOS it is a push as `push` sends one,
  and its `channel` has no effect.

## Live updates on Android

`"progress": {"value": {"value": 0.4, "promote": true}}` asks Android 16 QPR1 (API 36.1) or later to show the
notification as a live update:
a chip in the status bar and a place at the top of the shade (#4092). Post it again with the same id to move the bar.

- `promote` makes the notification ongoing, so it stays until it is posted without `promote` or canceled.
- The system decides. `inspect` has `promoted: true` on the notification while it is shown as one. Android refuses it for
  the `bigPicture`, `inbox` and `messaging` styles, on a channel of importance `min`, and when the user turned live
  updates off for the app.
- Before that, Android 16.0 (API 36.0) included, it is a notification with a progress bar. iOS shows neither the bar nor a Live Activity.
- In a stamped app, `promote: true` has to be somewhere in the spec. One that only a response brings isn't shown as a
  live update, because the app then lacks the permission.

## Bluetooth Low Energy

A spec with `ble` in `requires.platform` and the `bluetooth` permission can scan, connect, read, write
and subscribe. An Android app made with `prototype_stamp` uses the device's own radio ("The radio in a
stamped app" below). Every other runtime has none (#4095): every call answers `unavailable` with the
message `hardware_unavailable`, and `/platform/ble/state` is `unsupported`. On any of them the host can
describe peripherals, which then answer in place of the radio:

```json
{"action": "simulate", "id": "hr", "event": "ble.adapter", "data": {"peripherals": [
  {"id": "hr-1", "name": "Polar H10", "rssi": -52, "services": [
    {"uuid": "180D", "characteristics": [{"uuid": "2A37", "properties": ["notify"]}]},
    {"uuid": "180F", "characteristics": [{"uuid": "2A19", "properties": ["read"], "value": "5a"}]}]}]}}
```

| `simulate` event | Data | Effect |
| --- | --- | --- |
| `ble.adapter` | `state` (`on`, the default, `off` or `unauthorized`), `peripherals` | new peripherals take the old ones' place and end every link; without `peripherals` the old ones stay; `off` and `unauthorized` end every link; `{}` goes back to the device |
| `ble.notification` | `device`, `characteristic`, `value` (hex) | sets the value; the handler runs when the prototype subscribed, with `{device, service, characteristic, value}`, or `error` in place of `value` when the codec can't read it |
| `ble.connection` | `device`, `connection: disconnected` | the link is lost and its subscriptions end; the handler runs |

| Call | Arguments | Result |
| --- | --- | --- |
| `ble.scan` | `services`, `namePrefix`, `durationMs` (100 to 8000, default 2000), all optional | after that time, `[{id, name, rssi, connectable, services}]`, strongest first; a device with any of `services` matches |
| `ble.connect` | `device` | `{device, name, services: [{uuid, characteristics: [{uuid, properties}]}]}` |
| `ble.disconnect` | `device` | `{device, connection}`, connected or not |
| `ble.read` | `device`, `service`, `characteristic`, `decode` | the decoded value |
| `ble.write` | the same three, `value`, `encode`, `withResponse` (default true) | `{bytes}`; without a response the characteristic needs `write_no_response`, else `write` |
| `ble.subscribe`, `ble.unsubscribe` | the same three; `decode` to subscribe | `{device, service, characteristic}` |

A UUID is given as 4 or 8 hex digits or in full, and comes back in lower case, short (`180d`) when it can be.
`decode` is `utf8`, `hex`, `base64`, `uint8`, `uint16le`, `int16le`, `uint32le`, `float32le`,
`gatt.battery_level` or `gatt.heart_rate_measurement`; `encode` is any but the `gatt.` ones. To keep
notifications in `/data`, handle the event:
`{"ble.notification": [{"type": "setData", "path": "/data/heart", "value": {"event": "/value"}}]}`, or
`upsertData` keyed by `/characteristic` for several.

`/platform/ble` has `state`, `scanning`, `connected` (how many links), and `connection` with the `device`
it is about: the last one whose link changed. A failed call's message is one word to test for:

| Code | Messages |
| --- | --- |
| `unavailable` | `hardware_unavailable`, `adapter_off`, `device_not_found`, `connection_failed` (not `connectable`), `not_connected`, `too_many_connections`, `too_many_subscriptions` |
| `permission_denied` | `bluetooth_unauthorized` |
| `invalid_args` | `service_not_found`, `characteristic_not_found`, `encode_length`, `encode_range`, `encode_format` |
| `unsupported` | `not_readable`, `not_writable`, `not_notifiable` |
| `platform_error` | `decode_length`, `decode_range`, `decode_format` |

Limits: 8 peripherals, 8 services each, 16 characteristics a service, 512 bytes a value, 4 links and 16
subscriptions at once; one `simulate` event is at most 4096 bytes, which is reached first. Links,
subscriptions and peripherals belong to one prototype and end with it. A simulated link is made at once,
so `connection` is never `connecting`, and a link the host turns off with the adapter has no
`ble.connection` event of its own. The CtrlProxy app and the iOS agent advertise
`prototype_platform_ble_v1`, as a stamped app does; ProtoViewer and embedded renderers don't.

### The radio in a stamped app

- **Android 12 and later.** Before it, scanning needs permissions a stamped app doesn't declare, so calls
  answer `hardware_unavailable`.
- **Permission.** The first `scan`, `connect`, `read`, `write` or `subscribe` asks for "Nearby devices"
  (`BLUETOOTH_SCAN` and `BLUETOOTH_CONNECT`), as `permissions.request` with `bluetooth` does. A refusal is
  `bluetooth_unauthorized`. The scan permission is declared `neverForLocation`, so no location permission is
  asked for, and Android leaves some beacons out of the results.
- **Scans.** `id` is the device's address. At most 32 devices, strongest first. `services` is matched against
  what a device advertises, not what it has once connected. Android ignores a sixth scan within 30 seconds:
  it finds nothing.
- **Links.** `connect` gives up after 8 seconds, and `read`, `write` and `subscribe` after 7, which ends the
  link. A call the prototype gives up on sooner leaves the link as it is. `ble.connection` is sent when a link
  is lost, and `ble.adapter` when Bluetooth is turned on or off.
- **Writes.** Without a response, a value longer than the link's MTU less 3 is `encode_length`.
- **More messages** than a simulation gives: `unavailable` `scan_failed`, and `platform_error` `read_failed`,
  `write_failed` and `subscribe_failed`, which is also what a characteristic that wants pairing answers. The
  app doesn't pair.
- **A simulation takes over.** `ble.adapter` from the host ends the radio's links, and `{}` gives the radio
  back.
- **Checked** on an API 36 emulator against `ble_peripheral` (2026-12-30): the prompt, a scan, connect,
  read, write, a notification, unsubscribe, disconnect, a lost link and Bluetooth turned off. Not on a
  physical device, nor on API 31 to 35.

## Casting

A spec with `cast` and `media` in `requires.platform` can draw a `castButton` for a player. There is no
Google Cast or AirPlay sender yet ([#4091](https://github.com/auto-mobile-oss/simee/issues/4091)): the
module has the simulated route alone, on both platforms, so a real TV is never found or contacted.

Until a host describes a route the button is disabled, `/platform/cast/state` is `unavailable` and every
`cast.*` call answers `unavailable` (`hardware_unavailable`):

```json
{"action": "simulate", "id": "tv", "event": "cast.routesChanged", "data": {"state": "notConnected", "routeCount": 1}}
```

- A press connects the button's player to "Simulated TV": `cast.sessionStarting`, then half a second later
  `cast.sessionStarted`. `protocol` is `googleCast` on Android and `airplay` on iOS. A button whose
  `protocols` leave this platform's out draws nothing.
- While it is connected the player runs on a stand-in receiver, which is a clock: `media.play`, `pause`,
  `seek` and the player's state work as usual, with no picture or sound and nothing fetched.
- A press while connected, or `cast.disconnect`, ends the session (`cast.sessionEnded`) and the player goes
  on from that position on this device. `cast.stop` ends it and leaves the player paused.
  `cast.setVolume` answers `cast.remoteVolume`.
- Only a player whose source is an `http(s)` URL can be cast; an `asset` or a `sample` gives
  `cast.sessionFailed` with `media_not_castable`.
- A host can also drive a session with `cast.sessionStarting`, `sessionStarted`, `sessionEnded`,
  `sessionFailed` and `remoteVolume`, with a real event's data. One that can't follow from the state is
  refused. There is no `{}` reset; the next `show` starts again.

CtrlProxy's overlay, saved prototypes, stamped apps and the iOS agent have the module. ProtoViewer does
not, on either platform: it has no media players. A stamped app plays no media from a URL itself, so there
a cast player plays only on the stand-in receiver.

## Asking for location

- **What asks.** A call the prototype makes, never opening or importing one: `permissions.request` with the name
  `location`, or `location.request`. A `location` block on its own doesn't ask, on Android as on iOS. Its updates
  start with the grant, without opening the prototype again. A `map`'s `showUserLocation` doesn't ask either.
- **Where on Android** (#5556). ProtoViewer asks through `permissions.request` only: its import refuses
  `location.request`, which is a sensitive call. An imported prototype can draw the position with a `map`'s
  `showUserLocation` but can't read it: `location.updated` is refused too, and the position can't be copied into
  its data. A prototype saved on CtrlProxy's launcher can use both calls. CtrlProxy's overlay has no activity to
  show a prompt over: there nothing asks, and a missing grant is `permission_denied` at once. An app made with
  `prototype_stamp` declares location only when its spec's `requires.permissions` does.
- **The prompt.** `permissions.request` asks for fine and coarse together. So does `location.request` with
  `accuracy: "precise"`, the default; `"approximate"` asks for coarse alone. An approximate location is a grant:
  `/platform/permissions/location` is `granted`, as on iOS, positions say `approximate: true`, and nothing asks again.
  After a refusal the state is `denied` and the next call asks again; after a refusal for good it is `blocked` and
  no prompt shows. Android doesn't tell a new process about a refusal for good, so there the state reads
  `notDetermined`, though still no prompt shows.
- **`location.request` alone.** A refusal is `permission_denied`. With location services off the call is
  `unavailable` (`disabled`) without a prompt. On Android `timeoutMs` (10 seconds by default) starts after the
  prompt is answered; on iOS it includes the time in the prompt.
- **One prompt at a time**, for every permission of the activity: while another is open the call ends with
  `too_many_in_flight` in its event, which a location's `__meta` shows as `platform_error`. Calls to
  `location.request` made while its prompt is open share the answer. Closing the prototype cancels it.

## ProtoViewer

ProtoViewer (`ondevice/android/protoviewer`) opens prototypes other people send, so it has three rules a
developer tool wouldn't need (#4065). They are Android only so far.

On iOS, `scripts/ondevice-build.sh ios:protoviewer` builds AutoMobile's ProtoViewer as a simulator app
(#4052): it imports and opens saved prototypes, with none of the three rules below, no media, camera or
recording, and no agent or server inside (`ondevice/ios/UPSTREAM.md`). simee doesn't push to it yet.

- **Terms before the first share.** The first Share shows a dialog that links to the terms of use; Accept
  and share records the accepted version (`TERMS_VERSION`) and shares, and later shares don't ask. Cancel
  shares nothing and the next Share asks again. Importing never asks. The library's settings rows open the
  same page, which is bundled (`res/raw/terms_of_use.txt`) and needs no network. Raise `TERMS_VERSION` with
  a material change to the text, and every user is asked once more.
- **A web view held to its page.** In a release build (one that isn't debuggable) a `webView` loads the URL
  its spec authored, that URL's redirects, a new `url` from state or data, `webview.back` and `webview.reload`.
  Links to a `#fragment` of the page work. Any other link and every form is blocked, inside `allowedOrigins`
  too: the status key reads `blocked` and `onBlockedNavigation` runs. A link the user tapped also opens in
  the browser when it is `http` or `https` to a public host without credentials; a form never does, since
  its URL can carry what was typed. Frames stay empty: subresources are served only as images, styles, fonts and
  media, because WebView doesn't say which request is a frame's. A debug build follows links inside
  `allowedOrigins`, as the spec says.
- **A delete that leaves nothing of the prototype.** Delete, Hide and Block also clear web storage, cookies and
  the pictures downloaded from the network, for all prototypes: none of them is kept per prototype. The
  [privacy policy](protoviewer/privacy.md) promises this, so change both together.

Bazel builds ProtoViewer debuggable. For a build with the release rule, set `debuggable = False` in
`ondevice/android/protoviewer/BUILD.bazel`.

## Signing in with the built-in fake provider

A spec with an `auth` block and `auth` in `requires.platform` can sign a user in without any identity
provider (#4094). `auth.signIn` opens a chooser that the runtime draws in the prototype's own window,
titled "Simulated sign-in", with the block's `accounts` and Cancel. It shows no provider's name or
button, and `style: button` opens the same chooser. Rows carry the ids `__signInSheet/account/<id>` and
`__signInSheet/cancel`, so a test can tap them.

- **Signing in** writes `{userId, name, email}` to `into` (`/data/session` without one) and sets
  `/platform/auth` to `{signedIn: true, userId}`. If `/data` can't hold the result or the device can't
  store the session, the call fails with `platform_error` and whoever was signed in stays so.
- **Relaunch.** The session (a token made on the device, the user's id and when it ends) is kept per
  prototype id: encrypted with an Android Keystore key, or in the iOS Keychain. The next show of that id
  starts signed in. `/data/session` is not restored; list it in `storage.keys` if the screen reads it.
- **Expiry** comes after `sessionTtlSeconds` (3600 without one), counted while the prototype is
  away too. The stored session goes and `auth.sessionExpired` runs its handler, at the next show if the
  time ran out while nothing was shown. The handler decides what happens to `/data`. `advance_time_ms`
  moves the prototype's timers, not this clock: send `auth.sessionExpired` instead.
- **Signing out** deletes the session and removes what `into` holds. `clear_storage` deletes it as well
  and signs out the prototype if it is shown.
- **From the host**, `simulate` with `call: auth.signIn` and `outcome: {result: {userId: "u2"}}` signs that
  account in without the chooser. `{error: {code}}` keeps `cancelled` and `unavailable`; any other code
  arrives as `platform_error`, as does an account the spec doesn't list. A cancelled call runs
  `onError`; `statusKey` and `<into>__meta` say so too.

The token is written to that store and to nothing else: no state, `/data`, event, `inspect` answer, log or
error carries it, and a failed write is reported by the error's type alone.

`status` reports the module's mode as `fake`. It is there in CtrlProxy, in the Android app shell and in the
iOS prototype agent. ProtoViewer and an embedded prototype view don't have it. On iOS the session belongs to the app the agent was inserted into (Keychain service
`dev.automobile.prototype.auth#<id>`) and can outlive that app, so use `clear_storage` to remove it. An
app signed without an application identifier can't use the Keychain: there the agent doesn't advertise
`prototype_platform_auth_v1`, and refuses the spec with the reason.

A real provider is the next section.

## Signing in with a real provider

An `auth` block with `"provider": "oauth"` signs in by OAuth 2.0 authorization code with PKCE (`S256`), as a
public client with no secret (#4094). It works only in an Android app made with `prototype_stamp`:

```json
"requires": {"platform": ["auth"]},
"auth": {
  "provider": "oauth",
  "clientId": "my-app",
  "authorizationEndpoint": "https://id.example.com/authorize",
  "tokenEndpoint": "https://id.example.com/token",
  "scopes": ["orders:read"],
  "tokenAudience": ["https://api.example.com"],
  "sessionTtlSeconds": 3600
}
```

| Field | |
| --- | --- |
| `authorizationEndpoint`, `tokenEndpoint` | `https` URLs without a query. `http` is accepted for `127.0.0.1` and `localhost` only |
| `clientId` | the client the server knows. There is no `clientSecret`: an app can't keep one |
| `scopes` | optional, up to 16 |
| `tokenAudience` | 1 to 8 origins, written without a path: the only places the token is sent |
| `accounts` | not allowed: the server says who signs in |

Register `amp-<id>://oauth/callback` as the redirect URI, with the scheme `prototype_stamp` gives the app ("Links" in
"As an Android app of its own"). That URL is the sign-in's own: it is never one of the spec's `links`.

- **Signing in.** `auth.signIn` opens the authorization page in a Custom Tab of the device's browser; `style` is
  ignored. The app exchanges the code for a token and answers `{signedIn: true}`, written to `into` (`/data/session`
  without one). `/platform/auth` is `{signedIn: true}`: there is no `userId`, so ask an API of yours who signed in.
  Closing the page, or `error=access_denied`, is `cancelled`; a device with no browser is `unavailable`; anything
  else the server or the network does is `platform_error`, with a message that quotes nothing they sent. A redirect
  with another `state` is ignored.
- **The session.** The token is kept as the fake one is, and ends after the server's `expires_in`, or after
  `sessionTtlSeconds` when that is sooner (3600 seconds when neither says). A refresh token is not kept: when the
  session ends, `auth.sessionExpired` runs and the user signs in again. An update of the app that names other
  endpoints, another client or another audience starts signed out. `auth.signOut` forgets the token; it doesn't
  revoke it at the server. A sign-in doesn't outlive the app's process, so if Android ends the app while the page is
  open, tap sign in again.
- **Requests.** The app has one transport, for `request` actions to a `tokenAudience` origin, whether or not they say
  `via: "device"`. Signed in, each carries `Authorization: Bearer <token>`, which replaces one the spec wrote. A
  request anywhere else fails with `blocked_destination`, signed in or not. Redirects are not followed, so the token
  reaches no other origin; a response is read up to 256 KiB, and a token the server sends back in it is replaced by
  `<redacted>` (one sent back encoded in another way is not recognized). Uploads, channels and remote images are still
  refused at stamping. `webView` and other nodes never get the token.
- **What never holds the token:** state, `/data`, events, `inspect`, logs and errors. `status` reports the module's
  mode as `real`.
- **Cleartext.** A stamped app's network security configuration permits `http` to `127.0.0.1` and `localhost` and to
  no other host.

Only the stamped app's shell has the browser step and the transport, and it advertises
`prototype_platform_auth_oauth_v1`. Everything else refuses such a spec by that name: CtrlProxy, an embedded
prototype view, ProtoViewer (which has no `auth` module at all) and the iOS agent and viewer. **iOS has no real
sign-in yet.** `simulate` can fail a real sign-in (`cancelled`, `unavailable`) and can't make one succeed. Google,
Apple and passkeys are not built in: a server of yours that offers them behind this flow is the way to them.

To try it against a server on your computer, `scripts/oauth-test-server.py` is one: client id `simee-test`, endpoints
`/authorize` and `/token`, and `/me` for a request with the token.

```bash
python3 -I scripts/oauth-test-server.py &                 # listens on http://127.0.0.1:8765
simee prototype-stamp spec.json -o app.apk && simee install <avd> app.apk
adb -s emulator-5554 reverse tcp:8765 tcp:8765            # the device's loopback is the computer's
```

## Selling with the built-in fake store

A spec with a `commerce` block and `commerce` in `requires.platform` can sell its catalog's products
without any store (#4094). `commerce.purchase {productId}` opens a sheet that the runtime draws in the
prototype's own window: titled "Simulated purchase", marked "No real charge", with the product's title, its
price as the block writes it ("7 days free, then 4.99 USD per month"), Cancel and Confirm. It copies no
store's look and asks for no payment details. The buttons carry the ids `__purchaseSheet/cancel` and
`__purchaseSheet/confirm`. A tap outside the sheet, or Back on Android, cancels.

- **Buying** answers `{status: "purchased", transactionId}`, written to `into` when the action has one, and sets
  `/platform/commerce/lastTransaction` to `{transactionId, productId, status}`. A subscription or a
  non-consumable joins `/platform/commerce/entitlements` (`{productId: "active"}`) and
  `commerce.entitlementsChanged` runs its handler with `{productId, change: "purchased"}`; a consumable
  changes only the last transaction. If `/data` can't hold the result or the device can't store the
  purchase, the call fails with `platform_error` and nothing is bought.
- **What can't be bought** fails with `platform_error` before any sheet opens: a product the catalog
  doesn't list, or one already held ("pro is already owned"). A second purchase while the sheet is open is
  `too_many_in_flight`, unless its `into` is the first one's ("A second call into the same place" below).
- **Subscriptions end** after the trial and one `period`, with `change: "expire"`; they don't renew by
  themselves. A day is 24 hours, a month 30 days and a year 365. One without a `period` doesn't end by itself. The
  time counts while the prototype is away, and what ended then is reported at the next show.
  `advance_time_ms` brings every end closer by that much, and that outlives a relaunch.
- **Relaunch and restore.** The entitlements and the last transaction are kept per prototype id, encrypted
  as the fake sign-in is, and the next show of that id starts with them. `commerce.restore` reads them
  again and answers `{entitlements: {productId: status}}`; it changes nothing that was there.
  `clear_storage` deletes them and empties the prototype if it is shown.
- **From the host**, `simulate` with `call: commerce.purchase` answers the next purchase without the sheet:
  `{result: {status: "purchased"}}`, `"deferred"` or `"pending"` (nothing is held yet), each with a
  `transactionId` of your own if you like, or `{error: {code, message?}}`. `cancelled` stays; any other
  code arrives as `platform_error`. Send `commerce.entitlementsChanged` with `{transactionId, resolution}` to
  settle a deferred or pending purchase; only the last transaction can be open. With `{productId, change}`,
  `renew` starts a new period now, without the trial, `gracePeriod` and `billingRetry` hold the subscription
  until the next change, and `expire` and `refund` end it.

The spec contract leaves two things open, and this is simee's reading of them. Its closed list of error codes has
none for a product that is already held, so that is `platform_error` with the message "<id> is already owned".
It names no way to settle a deferred or pending purchase, so the host does, with
`commerce.entitlementsChanged {transactionId, resolution}`.

A transaction id names a simulated purchase and proves nothing: there is no receipt and no token. Logs don't
carry it, and a failed write is reported by the error's type alone.

`status` reports the module's mode as `fake`. It is where the fake sign-in is: CtrlProxy, the Android app
shell and the iOS prototype agent (Keychain service `dev.automobile.prototype.commerce#<id>`, with the same
limits), not ProtoViewer or an embedded prototype view. Google Play Billing and StoreKit are not planned
here.

## A second call into the same place

A platform call whose `into` equals, contains or sits inside that of a call still open ends the older one, as a
newer `request` does, on both platforms (#5642). The older call's `prototype_platform` event says `cancelled`;
it writes nothing to `into`, `<into>__meta` or `statusKey`, and neither `onSuccess` nor `onError` runs. An
open sheet closes and the newer call shows its own. This holds even when the newer call then can't start, for
example with `invalid_args`. Calls without an `into`, or into separate places, leave each other alone, so a
second sign-in without one is still `too_many_in_flight`.

## Input and errors

`validate_spec` takes JSON text and decodes it strictly: no duplicate member names, no lone
surrogate escapes, no number outside the finite range, nesting of at most 128, one leading
byte-order mark. `validate_spec_bytes` refuses invalid UTF-8 rather than repairing it.
`validate_value` takes a decoded value and measures its compact JSON. All three answer
`Result<(), ValidationError>` with `path` and `message`; `$` is the document, other paths are
`root.children[1].text` or `root["a-b"]`.

A patch addresses `/data/<pointer>`, `/state/<key>` or a node by id (`replaceNode`), never
`/root`, `/window` or `/theme`. `apply_patch` returns the patched spec; validate it with
`validate_value` before showing it. A spec patched on `/state` needs a `baseRevision`
(`patch_touches_state`); `patch_data_paths` lists the paths for `data_patch_guard`.

## One data source for a list and its detail screen

A `derive` entry over a `collection` can end in `reduce: {"op": "first", "field": "title"}`: that
field of the first row left after `where`, `sort` and `limit`, as it is in the data.

```json
"derive": {
  "title": {
    "collection": {
      "of": { "data": "/orders" },
      "where": [{ "field": "id", "op": "eq", "value": { "state": "selected" } }]
    },
    "reduce": { "op": "first", "field": "title" }
  }
}
```

- `{derived:title}` reads it in text, `{"derived": "title"}` in conditions, event context and
  request values, and `format` applies.
- A field that is an array of rows can be a repeat's source: `"items": {"derived": "lines"}`.
- No matching row, or a row without the field, gives no value: empty text, no rows, and
  `{"derived": "title", "empty": true}` holds.
- It needs `prototype_derive_first_v1` (and `prototype_derive_v1`).

`testdata/prototype-spec/valid/derive-first-detail.json` is a whole example.

## The corpus

`crates/sim-prototype/testdata/prototype-spec/` is AutoMobile's shared corpus, copied at commit
`c3d9a7e29f26e7e1395431c38a91af09bd82b7b8` (`NOTICE.md` has the license), plus simee's own `derive-first-*`; `ondevice/`
links to it and to the contract, so both sides read one copy (#4056). It holds 498 valid
specs, 2203 invalid ones with the path (and for some, the message) each must be rejected at, 118
patch cases and the revision case. AutoMobile's TypeScript, Kotlin and Swift validators all run
it; this crate runs it in `tests/corpus.rs` and `tests/patch.rs`.

| Corpus | Result |
| --- | --- |
| `valid/` (498) | all accepted |
| `patch/` (118) | all behave as recorded, including the seven whose patched spec must fail validation |
| `invalid/` (2189) | 2000 rejected at the recorded path, with the recorded message where every host compares it |
| capability sets of the valid specs | the gate table names exactly the recorded set for all 498 |

No invalid spec is rejected at a different path than the corpus names: the other 189 are specs
this crate accepts because the check that rejects them is not ported yet.
`testdata/corpus-baseline.txt` lists them. It only shrinks: `tests/corpus.rs` fails on a new
mismatch and on a fixture that now matches but is still listed
(`PROTOTYPE_CORPUS_REPORT=1 cargo test -p simee-prototype --test corpus` rewrites it).

## The platform look

`theme: {"design": "platform"}` asks for the platform's own controls. `designCoverage` in
`contract/prototype-spec-contract.json` has a row for every node: `native` (the system's control),
`convention` (what the platform does where it has no such control, with the reason in `why`),
`material` (still the Material drawing) or `neutral` (nothing to choose). On iOS (#4074):

| Node | Drawn as |
| --- | --- |
| `switch` | `UISwitch`; a tap on the label toggles too |
| `segmentedButton` | `UISegmentedControl` |
| `select` | a pop-up button with the system menu |
| `checkbox` | a circle that fills with a checkmark: iOS has no checkbox |
| `listItem` | a row as high as a cell of the system's list, with a cell's tint and chevron, and the `switch` or `checkbox` above at its end; the whole row toggles it |
| `snackbar` | a floating panel, on glass since iOS 26: iOS has no snackbar |
| `tooltip` | a light bubble like the system's tips |
| `drawer` | a panel in the system's background: iOS has no drawer |
| `popover` | a glass panel beside its parent in a wide window, a sheet in a narrow one |
| `chart` | Swift Charts, under every design |
| `videoPlayer` | the controls in a dark floating capsule, like the system's player |
| `adaptive` | drawn like the system's split view and tab bar: a sidebar when wide, a floating bar when narrow, a back button with a chevron, a sheet for the supporting pane |
| `textField` | the system's bordered field, or its gray fill for `filled`, with the label above it |
| `searchBar` | drawn as the system's search field, which has no room for a spec's results and buttons |
| `iconButton` | the system's round button; there is no outlined one, so `outlined` is gray |
| `progress` | the system's bar and spinner; a bar without a value and a ring that fills are drawn |
| `chip` | a gray capsule, filled while selected: iOS has no chip |
| `card` | a rounded panel in the system's surface colors: iOS has no card |
| `fab` | the system's prominent button, round or a capsule, on glass since iOS 26 |
| `badge` | drawn like a tab's |
| `radioGroup` | rows with a checkmark after the chosen one: iOS has no radio button |
| `tabBar`, `bottomNav` | `UITabBar`; with `ios.tab.role: search` on the bar, its last tab in a circle of its own since iOS 26, and `ios.bottomAccessory` above the tabs |
| `topAppBar` | `UINavigationBar`; the title is large for `medium` and `large`, or as `ios.navigationTitle` says |
| `menu` | the system's menu, opened at its parent; before iOS 17.4 the Material one |
| `bottomSheet` | drawn as the system's sheet, which would cover a dialog opened from it and the dismiss control. On an iPad it is a card, as `ios.sheet.sizing` says: `form` (the default), `page`, or `fitted`, which takes its content's size and ignores `detents` |
| `dialog` | laid out as the system's alert, which takes no content from a spec and gives its buttons no test ids |
| `button`, `slider`, `timePicker`, `datePicker` | the system's controls under every design |

Test ids (`<tag>` and `<tag>.<value>`), labels, states and actions are the same as without it, and choosing the
option already chosen still runs `onTap`. The tag of a tab bar names the bar, and
its items go by their labels; `onScroll: minimize` leaves their icons, still named. A dialog and a sheet have the system's
surface unless `theme.colors` is set. A bar's
`ios.bottomAccessory` is any node, drawn above the tabs; it is checked like the rest of the spec, except on Android, which never
draws it. It stays above the tabs under `onScroll: minimize`, and on a node that isn't a bar it is ignored. Android's look is Material 3 either way.

Reference pictures of this look are in `ondevice/goldens/prototype/`, one folder per platform and version.
`scripts/prototype-goldens.py` shows each screen of `screens.json` on a device and compares it with its picture;
`--record` replaces them. CI doesn't run it: it needs a device.

`scroll.edgeEffect` is the system's scroll edge effect on iOS 26 and later. Before it, and on Android,
it is a gradient fade of 24 dp (`soft`) or 8 dp (`hard`) at both ends of the scroll's axis, drawn only where
there is more to scroll to; `none` draws nothing, and `fadeEdges` wins when a scroll has both.

## The `map` node on Android

iOS draws a `map` node with MapKit. On Android ProtoViewer draws it with MapLibre Native (#4098),
in a module of its own, `ondevice/android/prototype-map-maplibre`, on the owner's conditions of
2026-12-20: an optional module for ProtoViewer and apps stamped from it, never in CtrlProxy; a plain
offline style; no bundled tile source or key; the APK size recorded (below).

- **Who links it.** `protoviewer` and the `map` template of stamped apps (`prototype-app-shell/map`)
  do. `control-proxy` never does: its `:dependency_boundary` test
  (`//ondevice/android:dependency_boundaries`) fails when the app packages anything of
  `org.maplibre.gl` or the module, and `PrototypeRuntimeIsolationTest` fails if MapLibre loads in it
  or it registers `map` or advertises a `prototype_platform_map*` capability. The `base` template's
  boundary test forbids OkHttp, so MapLibre too; the `map` template's allows the HTTP artifacts
  MapLibre brings, by name, and no others (#4684).
- **What it advertises.** A host that registers `PrototypeMapModule(MapLibrePrototypeEngine())`
  advertises `prototype_platform_map_v1` and, from the module's `callCapabilities`,
  `prototype_platform_map_maplibre_v1`. They come from the registered module, so of
  `prototype-capabilities.json`'s Android lists only the `map` template's (`app_shell_map`) has them. A
  host without the module refuses a spec with a `map` node: `Unsupported capabilities: prototype_platform_map_v1`. A `backend: "google"` map is refused
  everywhere (`prototype_platform_map_google_v1`).
- **What draws what.** MapLibre draws the base map, the camera and the polylines. Compose draws each
  marker over it at the point MapLibre projects its coordinate to, so a marker is a real
  accessibility node: its title is its label, its role is button, and its test tag is
  `<node id>/marker/<marker id>`, as on iOS. A marker with `icon.asset` draws that asset, a marker with
  an icon name draws that Material icon, and one with neither draws a pin; `heading` rotates the
  icon and `animateMs` glides a moved marker. A marker outside the map is not drawn.
- **Camera and fit.** The camera is the authored `camera` or the object `/data` holds at
  `camera.data`. `fit: markers` or `route` frames those points with 32 dp of padding, at least
  0.002 degrees across, after the camera, so the fit wins as on iOS. Points on both sides of the
  antimeridian fit the short way round. Both are applied again when the map changes size. The
  contract's zoom counts 256-point tiles and MapLibre's 512-point ones, so MapLibre gets `zoom - 1`,
  and a zoom below 1 draws as 1.
- **`onCameraIdle`** (#4683). When a camera someone moved has rested for 50 ms, it is written to
  `into` as `{lat, lng, zoom, bearing, tilt}`, rounded as on iOS (6, 6, 2, 1 and 1 decimals). A camera equal to
  the last one applied from the spec or written is skipped, so the authored camera is never written
  back; where a `fit` left the map is written, as on iOS.
- **`showUserLocation`** (#4683). A dot at the location module's position, tagged `<node id>/user`,
  while the app is in the foreground and holds the location permission, one granted while the prototype
  is open included. The map never asks for it, and reading the position changes neither
  `/platform/location` nor its events.
- **In a `repeat`.** The row binds `camera.data`, `markers.path`, each `polylines[].path` and
  `onMarkerTap`; the marker's own placeholders wait for the marker's row. A marker alias with the
  repeat's name shadows it in `onMarkerTap`.
- **A marker tap.** It runs the node's `onMarkerTap`, bound to the marker's data row, and every
  `emit` it runs, nested ones in `onSuccess`, `onError` and timers included, carries
  `markerId` in its context beside the authored entries (`PrototypeMapTap.stamp`). A simulated
  `map.markerTap {markerId}` runs the spec's `platform.on["map.markerTap"]` handlers, not the node's
  `onMarkerTap`, through the same stamp; `markerId` must be a non-blank string of at most 256
  characters, else the simulation is refused. On Android `prototype {action: simulate}` talks to
  CtrlProxy, which has no map, so simee can't send one to ProtoViewer: only the unit tests simulate a tap
  so far (`PrototypeMapRuntimeTest`).
- **No network.** The style (`PlainMapStyle`) is a flat background with no source, sprite or glyph
  URL. `mapStyle: "streets"` draws the same plain style with the "Offline map" chip iOS shows without
  network consent, because the contract names no tile source and none is bundled. Two locks sit
  behind that: MapLibre is told it is offline (`MapLibre.setConnected(false)`), and its HTTP client is
  replaced by one that fails every request before a connection opens (`BlockedMapNetwork`).
- **Vulkan.** MapLibre's Android build draws with Vulkan only. On a device that doesn't report
  Vulkan 1.0 the node reads "Map unavailable: this device has no Vulkan 1.0" and the rest of the prototype
  works; ProtoViewer's manifest doesn't require the feature.
- **Lifecycle.** One native map per `map` node, built when the node enters the composition and
  released when it leaves it (a screen change, the module closing, the activity going away on
  rotation, which composes a fresh one). `PrototypeMapLifecycle` forwards the host's lifecycle to the
  `MapView` in order and ends it once: pause, stop, destroy, and nothing after.
- **License.** MapLibre Native is BSD-2-Clause, and `libmaplibre.so` is built from other projects' code:
  the ones its `LICENSES.core.md` lists, and ICU, glslang, PMTiles and others it leaves out. ProtoViewer's
  licenses screen shows every text (`protoviewer/license-config/licenses/`), `ondevice/NOTICE` names them,
  and a MapLibre bump fails the build until they are read again (`WITHIN` in `bazel/android/notices.py`).
  ProtoViewer's manifest removes the Wi-Fi state permission MapLibre asks for; an app
  that links the module and has no location module should remove the two location ones too.
- **What it pins.** MapLibre 13.8.0 asks for `androidx.fragment` 1.8.9, Gson 2.10.1 and Timber
  5.0.1. The build has one version of each artifact, so `fragment` went from 1.5.4 to 1.8.9 for every
  app that packages it.

| Measured with Gradle, `:protoviewer:assembleRelease` (R8 on, debug-signed), one ABI per build | Without | With | Grows by |
| --- | --- | --- | --- |
| arm64-v8a | 6,851,019 B (6.53 MiB) | 20,229,804 B (19.29 MiB) | +13,378,785 B (+12.76 MiB) |
| armeabi-v7a | 6,848,293 B (6.53 MiB) | 16,804,184 B (16.03 MiB) | +9,955,891 B (+9.49 MiB) |
| x86 | 6,849,373 B (6.53 MiB) | 20,593,936 B (19.64 MiB) | +13,744,563 B (+13.11 MiB) |
| x86_64 | 6,851,168 B (6.53 MiB) | 20,816,014 B (19.85 MiB) | +13,964,846 B (+13.32 MiB) |

Measured 2026-12-20 on a 4-core x86_64 Linux VM (JDK 21, Android SDK 37.1) with the Gradle build
#4732 has since removed: "without" is main at 3ab85b8b, "with" the first version of this module, MapLibre
13.8.0 as now. `libmaplibre.so` (9.6 to 13.7 MB, stored uncompressed in those APKs) is nearly all of the
growth. The growth of the Bazel build's APKs was not measured: they hold all four ABIs, so all four
libraries, and compress them. These are APK bytes, not Play's per-device download size, and
not a row of `docs/benchmarks.md`: a size, measured once, for the owner's condition.

The stamped apps' `map` template has all four ABIs too: "As an Android app of its own" above has both templates' sizes.

## The `videoPlayer` node

A `videoPlayer` node plays an uploaded MP4 inside the prototype (#4078): with Media3's ExoPlayer in CtrlProxy
and the stamped app shell, and with `AVPlayer` in the iOS agent and in stamped iOS apps. ProtoViewer has no player: it doesn't
advertise `prototype_platform_media_v1` and refuses a spec that needs it.

- **What it does.** Play, pause, seek, rate, volume, mute and loop, by the `media.*` calls, by the node's own
  controls (a play button, the time and a seek bar) or, with `autoplay: "whenVisible"`, by which player of a list
  shows most. `/platform/media/players/<id>` has the status, position and length, and `media.statusChanged`,
  `media.ended` and `media.error` fire as the contract says. `positionKey` follows the player; a value written to
  it, by a slider for one, seeks once it has rested for 250 ms.
- **Shown again.** A `show` of the prototype on screen keeps the players in `media.players` whose source stays the same:
  each keeps its position, rate, volume and captions, and goes on playing if it was. `reset: true` on `show` (`simee prototype <device> show --reset`), or another prototype in
  between, starts them over. A node with a `source` of its own starts over at every show.
- **What it plays.** Uploads, picked and captured videos, voice notes, and the media saved with a prototype that
  CtrlProxy opens from its shortcut: a source is `{asset}`, or `{data}` that names one, loaded again when a write
  to `/data` names another. A picture among the picks is `source_not_found`. Media3 is linked without an HTTP client and gets files and packaged assets only.
  iOS refuses WebM and Ogg with `unsupported_format` and says why: AVFoundation can't open them.
- **From a URL.** CtrlProxy and the prototype agent download `{url}`, or `{data}` with a URL, and then play the
  file; the player is `loading` meanwhile and remembers a `play`, a seek or a rate. The download goes the way of
  remote images: https on public addresses only, checked again at each redirect, without
  cookies. At most 64 MiB and 60 seconds; the 8 files used last stay until the process ends, and the same URL is not
  asked again. Anything else ends in `blocked_egress` or `network`, with a note that never holds the URL. Nothing
  plays before the whole file is there, so there is no streaming, HLS or DASH. Caption files are uploads only. A
  stamped app has no network and refuses a URL with `blocked_egress`.
- **Captions.** A node's `captions` are up to 8 tracks, each from an uploaded WebVTT file or a `/data` array of
  `{startMs, endMs, text}`. They start off. `media.setCaptions` turns one on by its `id`, or off with an empty
  `track`, and the built-in controls have a button that goes through the tracks and off. The text is drawn at the
  bottom, above the controls, also with `controls: "none"`; its test tag is `<tag>/caption` and the button's
  `<tag>/captions`. `captionTrack` in the player's state names the track. Styles, positions and speakers in a file
  are ignored. The text follows the position the state has, which is read every 250 ms while a video plays, so a
  line can come and go up to that much late. An unknown track fails with `invalid_args`, and one that can't be
  read with `unavailable`. Both agents read captions with code of their own (`PrototypeCaptions` in Kotlin and
  Swift), checked against the same files (`ondevice/test/fixtures/prototype-captions`).
- **Full screen.** `fullscreen: true` adds a button to the built-in controls (test tag `<tag>/fullscreen`) that puts
  the picture over everything the prototype draws, and `media.enterFullscreen` and `media.exitFullscreen` do it from
  an action. The same player goes on, one at a time fills the window, and it goes back to its place when its node
  leaves the screen or it fails. The layer (`<tag>/fullscreenVideo`) always has the built-in controls, since the
  spec's own are under it, and Back leaves it (on iOS, the accessibility escape). It fills the prototype's window: an
  app of its own hides the system bars meanwhile, and CtrlProxy's overlay cannot. Turning the device stays with the
  person. `fullscreen` in the player's state and `media.fullscreenChanged {player, fullscreen}` tell the mode. A host
  needs `prototype_platform_media_fullscreen_v1`.
- **Picture-in-picture.** `pictureInPicture: true` adds a button to the built-in controls (test tag
  `<tag>/pictureInPicture`) that puts the picture in the system's small window over other apps, and leaving the app
  while such a video plays does the same. `media.enterPictureInPicture` does it from an action; no call ends it,
  since Android gives an app none: the person opens the app again or closes the window. The small window is the
  picture alone, without the prototype's captions or controls. `pictureInPicture` in the player's state and
  `media.pictureInPictureChanged {player, pictureInPicture}` tell the mode. A host needs
  `prototype_platform_media_pip_v1`, which only a stamped app has: CtrlProxy's overlay is no window that
  could shrink, and the prototype agent is a guest in another app. A device without such windows, such as Android 7
  or an iPhone simulator (an iPad one has them), draws no button and answers the call with `unavailable`. On iOS the
  stamper adds the `audio` background mode to an app whose spec has picture-in-picture, and only such an app
  advertises the capability; its videos play with the silent switch on. The page stays usable beside the small
  window there, and a window the person closes leaves the video paused.
- **Decoders.** At most three players hold a decoder at once; another one takes the place of the one unused
  longest, which keeps its position and loads again when it is played. A player gives up its decoder and its
  surface when its node leaves the screen (a declared one when the spec drops it), when the prototype is
  dismissed or replaced, and when it fails. Players pause while the app is in the background.
- **Where it lives.** `ondevice/android/prototype-video-media3` is the only module that links Media3;
  `prototype-compose` knows an interface (`PrototypeVideoEngine`), which its tests drive with a fake. On iOS the
  same split is `PrototypeMediaModule` in the core and `AVPlayerPrototypeVideoEngine` beside the UI.
- **Simulating.** `prototype {action: simulate}` takes `media.ended` and `media.error` for a real player. It no longer
  moves a player's clock (`media.statusChanged` with `advanceMs`), and queues, which only the fake players
  had, are refused in both agents (`prototype_platform_media_queue_v1`).
- **What it adds to the apps.** CtrlProxy's APK went from 30,524,521 to 33,080,425 B (+2,555,904 B, 2.44 MiB) and
  the app shell's from 22,899,375 to 25,524,911 B (+2,625,536 B, 2.50 MiB): Media3's classes and what they bring,
  nearly all of it dex. ProtoViewer's grew by 40,960 B, the shared renderer's part without Media3. Measured
  2026-12-27 on the plain Bazel builds of this change and of f3773751d; those builds don't shrink code (R8), so a
  shrunk one would add less.
- **Not there.** The samples `tone440` and others, queues, HLS, DASH
  and a media session. The contract has no field or call for fullscreen, so there is none.

## The on-device models

After changing the contract, run `cargo xtask prototype-models`: it rewrites the Kotlin and Swift models
`ondevice/` commits (`PrototypeSpecModels.generated.kt` and `.swift`), and a test in `xtask` fails when
either is stale. `xtask/src/prototype_models/selection.rs` says which definitions become models.

What each renderer advertises is written with them, from `crates/sim-prototype/contract/prototype-capabilities.json`:
a new capability is one row there, with the renderers that have it.

## Not yet

The contract walk is complete; what is missing is the semantic modules AutoMobile runs after it
(file names are AutoMobile's, by the corpus groups they decide):

- media: `videoPlayer` plays one file ("The `videoPlayer` node" above); queues and the built-in samples don't play yet
- casting: the simulated route only ("Casting" above); no Google Cast or AirPlay sender
- strict policy: secure storage and the library boundary are ported (`policy.rs`: 20 `secure-storage-*`, 27 `strict-library-*`, 5 `share-secure-*`, `custom-shader-library`, plus 8 `realtime-review-secure-*`, 2 `realtime-review-host-*` and 2 `request-upload-secure-*`); the library's sensitive-sink taint (`sensitive_sinks.rs`, the 42 `library-sensitive/` fixtures) and sensitive platform modules (`platform.rs`, the 7 `library-modules/` fixtures) are too, the request action rules (`request_checks.rs`: URLs, forbidden and line-broken headers, bodies, `into`, `append`, keyed writes, data actions, generated values, reserved names) and the `storage.keys` cross references are ported, and the rest of `strict-*` (style polish, motion) belongs to the groups below
- the capability gate table is ported (`gates.rs`, `platform_gates.rs`: AutoMobile's 73 gates in its order, then the 40 it generates from `platformModules`; the refusal names the gate capabilities sorted, then the declared ones; 138 fixtures: 115 `strict-gate-*`, 12 `realtime-*`, 4 `routes-*`, 2 `request-upload-*`, 2 `glass-*`, `share-no-capability`, `adaptive-unsupported` and `custom-shader-without-capability`); the preflight-only capabilities (anchors, chromeless fullscreen, dead taps, the large budget) are not gates and are not computed
- platform calls are ported (`platform.rs`: the call table, declared modules, permissions and background modes, arguments, the share, `links.open` and `permissions.request` argument rules, `into`, user gestures, and the strict policy's share and map marker asset inventory; 217 fixtures: 93 `platform-*`, 43 `share-*`, 27 `notify-*`, 18 `open-*`, 12 `gesture-*` and 24 others); the platform root blocks are ported too (`platform_blocks.rs`, in AutoMobile's `ROOT_BLOCK_CHECKS` order: realtime channels with their URL, header, protocol, callback, `statusKey`, reconnect and route rules, the auth, commerce, location, sensors and notifications blocks, media players and queues, `videoPlayer`, `map`, `webView`, captions, `castButton`, `cameraPreview` and `requires`; 126 fixtures: 54 `realtime-*`, 32 `media-*`, 13 `webview-*`, 7 `camera-*`, 5 `map-*` and 15 others); so are the other platform uses (`platform.rs`, AutoMobile's `useError` in scan order: `platform.on` handlers against the module's events and the sensors block, `{platform}` reads and `{platform:/...}` placeholders against each module's state keys (realtime channels, media players, notification channels), `equals`/`notEquals` against the union of a key's per-platform values, `{event}` scope, the commerce catalog, camera preview and webView call rules, and reserved emit names; 53 fixtures: 32 `platform-*`, 5 `notify-*`, 3 `media-*`, 3 `sensors-*`, 2 `commerce-*`, 2 `realtime-*`, 2 `webview-*` and 4 others); the realtime, notifications and media call rules are too (`realtime.rs`, `notify.rs`, `media.rs`, slotted into `module_call_error`; the timer and chat scroll rules are `timers.rs` and `chat_scroll.rs`); the auth call rules are not
- state types are ported (`state_types.rs`, `check_pattern.rs`: controls against the state they bind, state actions, `setState` values against the controls a key drives, status and progress keys, validation checks and the portable pattern grammar, per repeat item; 194 fixtures: 84 `checks-*`, 21 `adaptive-*`, 11 `set-*`, 8 `text-*`, 6 `request-*`, 5 `slider-*`, 5 `bound-*` and 54 others); keys a repeat binds from a `derived` source are bound to the rows `derive` computes
- repeats and derived values are ported (`repeat.rs`, `derive.rs`, `template.rs`: placeholders against every item, bound state keys, nesting through a `field` source, sources and their item and cell limits, `repeat.key`, substituted text limits and the expanded node, image, effect, keyframe, loop and video budgets; derived reads, fraction bounds, `derived` sources and repeat `derive` name collisions; 90 fixtures: 17 `nested-*`, 11 `repeat-*`, 11 `derive-*`, 8 `substituted-*`, 7 `data-*`, 5 `linkify-*`, 5 `emit-*`, 4 `routes-*`, 4 `list-*` and 18 others); derived values are computed raw, never formatted
- the contract walk's object and table rules are ported (`object_rules.rs`, `strings.rs`: style polish v2, `tempo`, keyframe tracks, the `strings` tables, unique arrays comparing numbers by value), and so are routes (`routes.rs`: declared routes, `onBack`/`onEnter` loops, navigation params, `{route.x}` scope and pointer segments) and shared elements (`shared_element.rs`: zoom sources, `sharedKey` and `shared` pairs, repeat key templates, glass groups), after AutoMobile's bottom accessory exclusion; 121 fixtures: 32 `routes-*`, 26 `keyframes-*`, 23 `shared-*`, 18 `strings-*`, 6 `glass-*`, 6 `stack-patterns-*`, 5 `strict-style-polish-*` and 5 others
- placeholder findings are ported (`placeholders.rs`, `placeholders::lint`: a `{item.x}`, `{index}`, `{props.x}` or `{key}` in a display field the bindable-field scan does not bind, such as `textField.placeholder` and `checkbox.label`, or a `{key}` in a `chip.label`, is reported by JSON path with the reason, at most 50 and never a refusal; wiring it into `show`'s answer is not done yet, as with the accessibility lint)
- strings, links and widget checks are ported (`strings.rs`, `links.rs`, `widgets.rs`, each where AutoMobile runs it: `{t:}` placeholders against the default table, `semantics`, inbound `links` tables and their `{link}` bindings, `linkify`, bar scroll targets, lazy list nesting and end triggers, scroll linked motion, `shimmer`, attention loops, keyframe triggers, charts and tooltip anchors; 60 fixtures: 11 `strings-*`, 8 `links-*`, 8 `scroll-motion-*`, 7 `chart-*`, 5 `tooltip-*`, 5 `list-*`, 5 `bar-scroll-*`, 4 `loop-*` and 7 others)
- request and data validation is ported (`request_checks.rs`), and so are the motion rules (`motion.rs`: `press` needs a pressable node, a zoomable image has no `onDoubleTap`, stagger plus transition delays within 600 ms) and the library's secure scan budget (`policy.rs`: 4194304 expanded UTF-8 bytes); the invalid corpus is fully matched and `corpus-baseline.txt` is empty
- a device-free runtime is in (`runtime.rs`: `Runtime` shows, patches, inspects, taps by node, types and awaits events on a fake clock, with no emulator or simulator; all 11 shared action traces pass in `tests/action_traces.rs`); it refuses `request`, `platform` and `scrollTo` actions and values read from a platform, event or clock by name. `prototype_run` runs it. A `screenshot` or `tap` at a point draws the web page in an installed Chromium (#4061, "With an installed browser" above)
- component expansion (`use`), which patches refuse and `show` expands
- object key order: JSON objects here iterate sorted, AutoMobile's in authored order; it only decides which of two errors in one object is reported first. The string placeholder scan reads the spec text once more for the authored order (`order.rs`); every other check still iterates sorted, and a spec given as a decoded value has no authored order. `serde_json`'s `preserve_order` is not an option: it would reorder every JSON object the other crates write (pinned byte for byte in the API and MCP tests)

A new check goes where AutoMobile runs it (`validate.rs`, `semantic.rs`) with a unit test that fails first; the corpus baseline stays empty, so a fixture that stops matching is a regression to fix, not to list.
