---
kind: added
---
`wear` on a Wear OS watch lists and removes: `action: list` reads the tile and complication providers, the watch faces and
their slots; `action: remove` takes a tile out, empties a complication's slot or goes back to the last face. A face or
complication the watch took and then ignored is now an error (#2523).
