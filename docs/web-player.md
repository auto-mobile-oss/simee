# The web player

`@simee/player` plays a recording that simee made in any web page: the video, the sound, the device in 3D, and a timeline
of input, logs, network flows, performance samples and markers. It reads the recording's files from a web server. There is no
simee behind it, and a page that uses it needs no Rust.

How it is built: [player/MAP.md](../player/MAP.md). What is in a recording: [recording-format.md](recording-format.md).

## Install

```sh
npm install @simee/player
```

With React 18 or later:

```tsx
import { SimeePlayer } from "@simee/player/react";

export function Run() {
  return <SimeePlayer src="/recordings/checkout" style={{ height: 640 }} />;
}
```

Without React, as a custom element:

```html
<script type="module" src="page.js"></script>
<simee-player src="/recordings/checkout"></simee-player>
```

```js
// page.js
import { defineSimeePlayer } from "@simee/player";
defineSimeePlayer();
```

The element takes the attributes `src`, `bundle`, `view` (`auto`, `2d`, `3d`) and `muted`, and its `player` property is the
[player](#the-api). Give it a width and a height with CSS. Both pages are in [player/consumer](../player/consumer), and CI plays a
recording in each, from the packed package.

Importing the package touches no browser API, so a server can render a page that has it. `@simee/player/react` begins with
`"use client"`.

### In a shadcn dashboard

The package also has the player's visible parts as source, which your project copies and then owns: the picture, the controls, the timeline, the
chosen row, in your theme. They need Tailwind CSS 4.1 or later and shadcn's components for Tailwind 4.

```sh
npx shadcn add ./node_modules/@simee/player/shadcn/recording-player.json         # styles on Base UI, shadcn's default
npx shadcn add ./node_modules/@simee/player/shadcn/recording-player-radix.json   # styles on Radix
```

```tsx
import { RecordingPlayer } from "@/components/recording-player/recording-player";

<RecordingPlayer src="/recordings/checkout" />
```

[player/example](../player/example) is a page built around them. An update of the package doesn't change your copy.

### Bundlers

The package has two WebAssembly files, and its code finds each with `new URL("….wasm", import.meta.url)`.

| | What to do |
| --- | --- |
| Vite 8 | nothing, in development and in a build (checked in CI) |
| webpack 5 | nothing (its output has both files; checked by hand on 2026-12-31) |
| esbuild, Rollup without a plugin | copy `node_modules/@simee/player/wasm/core/core_web_bg.wasm` and `…/scene/scene_web_bg.wasm` beside the script that the bundler wrote |
| none | serve the package's folder as it is, and import its `dist/index.js` |

Serve `.wasm` files as `application/wasm`.

### Content-Security-Policy

The player needs `script-src 'self' 'wasm-unsafe-eval'` and the recordings' host in `connect-src`. It has no inline script and no inline
style, no worker, no font and no image of its own. CI plays it under `default-src 'none'` with just those and the page's own style sheet.

### What it downloads

Its own WebAssembly, and the recording's files from `src`. Nothing else: no analytics, no CDN. The 3D module is fetched only when 3D
is about to show. `player/size.json` holds the most that each part may weigh, gzipped, and CI refuses a build that is over:
250,000 bytes for the reader, 320,000 for 3D and 95,000 for all JavaScript.

## Serving a recording

> **Treat a recording, and any page that embeds it, as holding whatever the app sent, secrets included.** The player hands its
> rows (network, logs) to the page as they were recorded, with headers, URLs and log text. Nothing redacts the video and sound.
> Put a recording only where everybody who can open the page may see all of that.

`src` is one of:

- the address of a recording's folder, unpacked: `/recordings/checkout`, without `manifest.json`
- the address of a bundle, with `bundle` set: the tar that the export wrote, as it is
- a `File` or `Blob` of a bundle that somebody picked
- an object with `read(path, range, signal)` that answers with a `Response`, for files that come from elsewhere

The server needs:

- **Range requests** (`206` with `Content-Range`). Without them the player fetches whole files, up to 512 MiB each.
- **For another origin, CORS:** `Access-Control-Allow-Origin`, and `Access-Control-Expose-Headers: Content-Range, ETag`. Without
  the exposed `Content-Range` the player stops with the error `fetch`.
- **An `ETag`**, so that the player notices a file that was replaced while it plays.
- **No compression** (`Content-Encoding`) of the video, the sound or a bundle: ranges count the file's own bytes.

### Behind a sign-in

Cookies go to the page's own origin. For another one, or for a header, give the player the page's own `fetch`:

```tsx
const signedIn: typeof fetch = (url, o) => fetch(url, { ...o, credentials: "include" });

<SimeePlayer src="https://files.example.com/checkout" fetch={signedIn} />
```

A header such as `Authorization` makes the browser ask the other origin first (`OPTIONS`): it must allow the header, and `Range`.

For a private bucket, `signedSource` takes a function that signs one file's address. It is asked again when the host answers
403, as it does once an address has run out. In React, make it once and not in every render:

```ts
import { signedSource } from "@simee/player";

const src = signedSource(async (path) => (await fetch(`/sign?file=${encodeURIComponent(`checkout/${path}`)}`)).text());
```

## The API

`mountPlayer(host, options)` puts the picture, the timeline and plain controls into an element, as `SimeePlayer` and the custom
element do. `createPlayer(options)` gives a page that lays them out itself the picture (`stage`) and the `timeline` as elements. In
React, `usePlayer(options)` does that, `usePlayerState(player)` follows the state, and `useTick(player, f)` runs in every frame.

| Option | |
| --- | --- |
| `src`, `bundle`, `fetch` | [above](#serving-a-recording) |
| `view` | `auto` (3D where a graphics card draws it), `3d` or `2d` |
| `camera`, `cameraScript` | where the 3D camera is, or a script in `scene_record`'s form |
| `theme` | [below](#colors) |
| `muted`, `volume` | sound begins with `play()`, as far as the browser lets it |

Times are nanoseconds from the recording's start.

| Player | |
| --- | --- |
| `play()`, `pause()`, `setRate(0.25 to 4)` | |
| `seek(tNs)`, `step(1 or -1)` | `seek` resolves with the time of the frame once it is on screen |
| `setView()`, `setCamera()`, `setVolume()`, `setMuted()`, `setTheme()` | as the options |
| `zoomTimeline(t0, t1)`, `zoomBy(factor)`, `selectRange()`, `setLoop()`, `hideLanes()` | the timeline |
| `select({ track, row })`, `rowAt(track, tNs)` | the rows |
| `getState()`, `subscribe(f)`, `onTick(f)`, `onHover(f)` | what shows now |
| `on(event, f)` | `ready`, `timeupdate`, `select`, `viewchange`, `camerachange`, `error` |
| `dispose()` | frees everything; the React parts and the element call it themselves |

```ts
const player = mountPlayer(document.getElementById("host")!, { src: "/recordings/checkout" });
player.on("ready", () => void player.seek(2.5e9));
player.on("select", (row) => console.log(row?.track, row?.summary));
```

`select` hands over the whole row that was chosen, or `null`. What your own program added to the recording is there too: each of its
tracks is a lane called `client:<name>`, with the label and the color that it gave, and its rows also have a `kind` and the `client`.

`error` has a `code`: `missing` (no such file), `fetch`, `format` (damaged), `version` (a newer simee made the recording, or the page mixes
two versions of the package), `decode`, `limit`, `gpu`. A recording whose video alone can't be shown is still `ready`, with its
timeline, and has the error in `getState().error`.

The package's types have a comment for each of these. Until version 1.0 a minor version may change them; the
[changelog](../CHANGELOG.md) says so.

## Colors

The player takes shadcn's CSS variables from the element it is in: `--background`, `--foreground`, `--muted`, `--muted-foreground`,
`--border`, `--primary`, `--destructive` and `--chart-1` to `--chart-5`. It reads them again when the class, `style` or `data-theme` of
`html` or `body` changes. A page without them gets a light or dark theme by `prefers-color-scheme`. `theme` sets all of them at once.

## Versions

Each simee release has a player with the same version. A player reads recordings of its own simee and of older ones
([the format's promise](recording-format.md)), so update the player before you make recordings with a newer simee.

## Browsers

The video needs WebCodecs, and recordings that weren't transcoded need its H.264 decoder. 3D needs WebGPU; without it the picture is flat, and
`getState().flat` says why. Tested: Chrome 158, in CI on Linux and by hand on macOS. **Safari, Firefox and phones are not tested yet**
([#6366](https://github.com/auto-mobile-oss/simee/issues/6366)).

## Limits

- It is tuned for recordings up to 30 minutes with about 100,000 rows.
- No rate but 1 has sound.
- One file that is read whole may have 64 MiB, and 512 MiB from a server without range requests.
- A Content-Security-Policy without `'wasm-unsafe-eval'` can't run it.
- A bundle that another tar program packed again may be refused ([#6479](https://github.com/auto-mobile-oss/simee/issues/6479)).
- A bundle from a server without range requests may have 512 MiB.
- A redacted bundle has no signposts: they come from an attachment, which the export leaves out.
