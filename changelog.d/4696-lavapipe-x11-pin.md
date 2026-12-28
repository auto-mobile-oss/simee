---
kind: fixed
---
On x86_64 Linux `emu`'s default renderer needs the host's X11 and xcb libraries (#4696), and without them `emu` names the missing one and draws with SwiftShader, which is slower: `apt-get install -y libx11-6 libx11-xcb1 libxcb1 libxcb-dri3-0 libxcb-present0 libxcb-randr0 libxcb-shm0 libxcb-sync1 libxcb-xfixes0 libxshmfence1`.
