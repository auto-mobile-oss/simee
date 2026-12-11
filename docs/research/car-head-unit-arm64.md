# A head unit for Android Auto on arm64 Linux

Issue [#2244](https://github.com/auto-mobile-oss/simee/issues/2244). `car_start` runs Google's
Desktop Head Unit (DHU, `extras;google;auto`), which ships for macOS, Linux x64 and Windows only,
so on arm64 Linux it fails at provisioning with an error naming the hosts that have an archive
(`crates/emu-sdk/src/dhu.rs`, `NoArchive`).

Owner decision (2026-12-07): explore simee's own head unit for arm64 first; if that is infeasible,
translate the x86_64 DHU with FEX-Emu or box64. The exploration has to settle one blocker before
any build: a head unit must present a certificate the phone's Android Auto app accepts. This page
records the questions, the exit rule and the finding on that blocker. Written 2026-12-11 from
published documentation; **nothing here was run** (this host has no phone, no KVM, no DHU).

## Questions and exit rule

1. Does the phone's Android Auto app accept a head unit whose certificate is not Google's
   (self-signed, or signed by a CA simee controls)?
2. If not, which certificates does it accept, and may simee ship, generate or reuse one?
3. If a head unit of simee's own is allowed, how much of the projection protocol (control channel,
   video, input, sensors, audio) is needed for `car_start`'s use?

Exit rule: **a head unit of simee's own is infeasible if question 1 is no and question 2 has no
certificate simee may legally ship or obtain.** Then fall back to translation (below).

## Finding

| Question | Answer | Source |
| --- | --- | --- |
| 1. Non-Google certificate | **No.** The app's trust store has one anchor, the Google Automotive Link root; a self-signed head unit is hung up on during the TLS handshake. | [AARE certificates.md](https://github.com/prototux/AARE/blob/main/docs/certificates.md) (an open phone-side implementation; **inferred** for Google's app, not run here) |
| 2. Accepted certificates | Only ones chaining to that root. The open-source head units (aasdk, OpenAuto) and the DHU ship such a certificate whose private key is published with their source or download. Google issues no certificates to third parties for emulators; using the published one is a licensing question for the owner. | same page; aasdk's `Cryptor.cpp` |
| 3. Protocol size | Not asked: question 2 has no answer simee may act on without the owner. | n/a |

Reading: the phone verifies the head unit, so simee cannot make its own certificate. A head unit of
simee's own could work only with Google's published certificate, which is Google's key material
copied from another product. That is not simee's to redistribute, and a release that revokes it
would break `car_start` without notice. By the exit rule the own-head-unit path is **infeasible
for shipping**. Whether to build it anyway for a user who supplies their own certificate is an
owner call.

## Translation (the fallback)

Run the x86_64 DHU under FEX-Emu or box64, used only when installed. Not yet tried: whether the
DHU's GL window and audio work under either, and whether the phone side (an arm64 Android image
with the Android Auto app) needs anything beyond what `car_start` sends today. The first check, on
an arm64 Linux host with FEX-Emu: provision the Linux x64 archive by hand, run `desktop-head-unit`
through `FEXInterpreter`, and connect a phone to it over `adb forward tcp:5277 tcp:5277`.

Other options (translation in detail, open-source head units, wireless, Automotive images,
containers, Car App Library tests) and a ranked recommendation:
[car-head-unit-options.md](car-head-unit-options.md).
