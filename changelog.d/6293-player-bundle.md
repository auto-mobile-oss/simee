---
kind: added
---
The web player plays a recording from the tar that `recording_export {format: bundle}` writes, without unpacking it: from any web server by byte ranges (`src` with `bundle: true`, or `<simee-player bundle>`), or from a file that somebody picked or dropped (`src` is the `File`). It fetches the headers and what it shows, no more. From a server without byte ranges the tar is read whole, up to 512 MiB. (#6293)
