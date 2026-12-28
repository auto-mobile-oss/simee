# Metal 4 can't signal some of the Mac's shared events

Found 2026-12-25 on an M3 Max with macOS 26.6.2, looking for why API 35 devices freeze on `emu`
([#5215](https://github.com/auto-mobile-oss/simee/issues/5215)).

## What happens

An `MTLSharedEvent` has its value in a 16 KB page that every process on the Mac shares, 2,048 events to a page. A new
event gets the lowest free slot. When a Metal 4 queue is told to signal an event whose slot is in the second page
(`signalEvent:value:`), the signal never arrives: no error, no log, and work told to the same queue later goes on.
`metal4-events/lost.py`, with nothing to build:

| Page | Events kept in it | Never signaled by Metal 4 | Of those, by Metal 3 |
| --- | --- | --- | --- |
| 1 | 2023 | 0 | - |
| 2 | 2048 | 2048 | 60 of 60 tried |
| 3 | 2048 | 0 | - |
| 4 | 2048 | 0 | - |
| 5 | 2048 | 0 | - |
| 6 | 1785 | 0 | - |

It came out the same on every run that day. Setting the value from the CPU works for all of them. Whether another Mac,
another macOS or a restart changes which page is affected hasn't been checked.

In a macOS virtual machine (GitHub's `macos-26-arm64` runners) the test of this failed on both tries in both runs that
landed there, with a new process each time: the signal had not arrived after 10 s. It passes on the physical runner, and
skips in a virtual machine.

## Why it freezes a device

KosmicKrisp, the Vulkan driver of API 35 devices, is built on Metal 4 and makes a shared event for each fence and
semaphore (Mesa, `src/kosmickrisp/bridge/mtl_sync.m`), signaled from its queue. A device has about 90. Once the
Mac's processes keep 2,048 between them, the next fence is one that never signals, and the guest waits for it for ever.
MoltenVK and ANGLE use Metal 3 and are unaffected, but their events count. An API 30 device keeps one for every GL
sync its guest ever made, about 128 for each launch of Settings: the guest destroys them all, but gfxstream holds a
second reference until a goldfish sync device, which `emu` doesn't have, says the wait is over (151 made, 151 destroyed by the
guest, none freed). One had 2,340 after a run of the 40 direct calls, enough to freeze the next API 35 device alone.

With 2,200 events kept by another process, an API 35 device froze during its boot every time (2 of 2).

## What simee does

`emu-gfxstream`'s `metal4` replaces `newSharedEvent` in an `emu` process that uses KosmicKrisp. It tries the first event
of each page on a Metal 4 queue, once, and keeps the events of a page that fails, so the driver gets one from the next page.
That costs one signal per page, and about 0.1 s the first time a page is passed over. `EMU_METAL4_ANY_EVENT=1` turns it off.

## What it isn't

- **A deadlock in gfxstream.** The first reading of the thread dumps in #5215. Its threads wait for each other only because
  one waits for a fence that never signals; the driver alone, with no emulator, showed the same.
- **A hung queue or a GPU fault.** A log of every operation on a frozen device's 14 queues shows single signals missing between
  others that arrived, on five queues. Metal reports no error.
- **Too much pending work.** Thirty-two pending signals seemed to stop Metal 4 for the whole Mac, each time. There were
  about that many slots left before the second page that afternoon. With the slots free, 64 pending signals on one queue and
  32 waiting queues all finish.
