# Third-party notices: the desktop's bundled assets

## Fluent UI System Icons

`assets/icons/fluent/*.svg` are the 20-px Regular icons simee uses from
[microsoft/fluentui-system-icons](https://github.com/microsoft/fluentui-system-icons)
(commit `a3de63245b4fa49c30e20d9838593a105affe774`), Copyright (c) 2020 Microsoft Corporation,
MIT License: [assets/icons/fluent/LICENSE](icons/fluent/LICENSE). Each file's fills were rewritten
from the upstream color to `currentColor`, so the icon takes the tint of the element that draws it;
the paths are unchanged. The file `<name>.svg` is upstream's `ic_fluent_<name>_20_regular.svg`, except `circle_filled.svg` and `stop_filled.svg`, which are the `_20_filled` files (the record button's dot and stop square are solid).
`src/icons.rs`'s `fluent!` table says which simee icon uses which file.

## Selawik

`assets/fonts/selawik/selawk.ttf` (Regular) and `selawksb.ttf` (Semibold) are from the
[Selawik 1.01 release](https://github.com/microsoft/Selawik/releases/tag/1.01), Copyright 2015
Microsoft Corporation, with Reserved Font Name Selawik, under the SIL Open Font License 1.1:
[assets/fonts/selawik/LICENSE.txt](fonts/selawik/LICENSE.txt). The files are unmodified. The OFL
allows bundling and redistribution with software, provided the license travels with the fonts and
they aren't sold on their own. They are compiled in for every build: a reel take (a
`--scene-script` run) draws sans in Selawik on any host, and tests and `tooling` builds use it as
the stand-in for Segoe UI under the Windows look (`src/type_ramp.rs`).

## Cascadia Mono

`assets/fonts/cascadia-mono/CascadiaMono-Regular.ttf` is from the
[Cascadia Code v2407.24 release](https://github.com/microsoft/cascadia-code/releases/tag/v2407.24)
(`ttf/static/`), Copyright (c) 2019 - Present Microsoft Corporation, with Reserved Font Name
Cascadia Code, under the SIL Open Font License 1.1:
[assets/fonts/cascadia-mono/LICENSE.txt](fonts/cascadia-mono/LICENSE.txt). The file is unmodified.
It is compiled in for every build as the mono font of a reel take (`src/type_ramp.rs`); the same
OFL terms apply as for Selawik.

## Not bundled

Segoe UI, Segoe UI Variable and Segoe Fluent Icons are Microsoft's and are not redistributable.
The Windows look names the first two as system fonts and bundles no copy of any.
