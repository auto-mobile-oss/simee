# @simee/player

Plays recordings that [simee](https://github.com/auto-mobile-oss/simee) made of an iOS simulator or an Android emulator in a
web page: the video, the sound, and a timeline of input, logs, network flows, performance samples and markers. It reads the
recording's files from any web server; no simee runs behind it.

```sh
npm install @simee/player
```

```tsx
import { SimeePlayer } from "@simee/player/react";

<SimeePlayer src="https://example.com/recordings/checkout" style={{ height: 640 }} />
```

Without React:

```html
<script type="module">
  import { defineSimeePlayer } from "@simee/player";
  defineSimeePlayer();
</script>
<simee-player src="https://example.com/recordings/checkout" style="display: block; height: 640px"></simee-player>
```

For a dashboard with shadcn, the player's parts as source that you own:

```sh
npx shadcn add ./node_modules/@simee/player/shadcn/recording-player.json
```

How to serve a recording, the API, theming, bundlers, Content-Security-Policy, browsers and limits:
[docs/web-player.md](https://github.com/auto-mobile-oss/simee/blob/main/docs/web-player.md).

**A recording copied as simee stores it holds what was typed, and the headers of requests.** Publish a redacted export
([the recording format](https://github.com/auto-mobile-oss/simee/blob/main/docs/recording-format.md)), not the folder itself.

Apache-2.0. The licenses of the Rust crates in its WebAssembly are in `THIRD_PARTY_LICENSES.txt`.
