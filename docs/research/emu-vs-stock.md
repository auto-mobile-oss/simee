# emu vs the stock Android emulator: adb transfer tail (#596) and status-bar icons (#589)

Measured 2026-11-28 on one Apple Silicon Mac. Both guests ran the same image,
`system-images;android-36;google_apis;arm64-v8a` (fingerprint
`google/sdk_gphone64_arm64/emu64a:16/BE2A.250530.026.F3/13894323:userdebug/dev-keys` on both), as fresh
AVDs: `lane-cmp-e` under simee's `emu` (main 771fe15, release build, port 5754) and `lane-cmp-s`
under the SDK's `emulator` (port 5756, `-gpu host -no-snapshot`). The host `adb` is the SDK's
platform-tools, shared by both devices.

## #596: forward/reverse transfer tail

Harness: a Python host script and the guest's `toybox nc` (`head -c N /dev/zero | toybox nc ...` to
send, `toybox nc ... | toybox wc -c` to count). Four directions x three sizes x three close modes per
emulator:

- `fwd_h2g`: `adb forward`, the host sends, the guest counts.
- `fwd_g2h`: `adb forward`, the guest sends, the host counts to EOF.
- `rev_h2g`: `adb reverse`, the host sends, the guest counts.
- `rev_g2h`: `adb reverse`, the guest sends, the host counts to EOF.

Close modes, on whichever side sends: `immediate` (`close()` right after the last write),
`shutwr` (`shutdown(SHUT_WR)` then wait for the peer; the guest uses `toybox nc -q 8`), and `linger3`
(keep the socket open 3 s, then close). Sizes 1, 10 and 100 MiB.

Result: **88 completed transfers, 0 short**. Every transfer delivered exactly `N` bytes on emu and on
stock, in every direction and close mode; 40 of them were 100 MiB. The 100 MiB `immediate` case ran
3 times per direction per emulator (24 runs), all exact.

| Emulator | Case | 1 MiB | 10 MiB | 100 MiB |
| --- | --- | --- | --- | --- |
| emu and stock | 4 directions x immediate / shutwr / linger3 | exact | exact | exact (immediate: 3 runs each) |

Seven first-pass cases failed with `Connection refused` on the host side (six on emu, one on stock).
That was the harness: the two scripts ran at once and each called `adb forward --remove-all`, which
removes forwards for every device, so one script deleted the other's forward. The scripts were
changed to remove only their own port, and those cases re-ran clean (no case is missing from the
counts above). The raw rows are one JSON object per run, kept by the lane, not in the repo.

### Verdict

Not reproduced, on either emulator. The 7 MiB loss in #596 is therefore not shown to be emu's
transport, and not shown to be adb's own behaviour either. What this rules out: a plain adb
forward/reverse between a host socket and a guest `toybox nc`, closed immediately, does not lose the
tail on emu or on stock at 1, 10 or 100 MiB. What it does not cover (still open):

- The original was a phone with `forward` and a watch with `reverse` at once (the #442 pairing
  bridge), with a Java sender, not `toybox nc`. Two devices, a bridge process in the middle and
  concurrent forwards were not part of this test.
- The Wear OS image (API 37.0 android-wear-signed) was not run; this used the phone image on both.
- No real device over USB.
- The sender here closes by exiting (`toybox nc`) or `close()`; a sender that sets `SO_LINGER` 0
  (a reset) would drop queued bytes on any stack and was not tried.

Next step if #596 stays open: reproduce with the #442 watch + phone bridge on emu first and look for
the loss there, then repeat that exact setup on the stock emulator.

## #589: light status-bar icons over a light wallpaper top

Both emulators, same default wallpaper, lock screen enabled with `locksettings set-disabled false`,
screen off then on, `screencap -p`.

- Screenshots: the lock screen on both shows the same picture: a light (near white/grey) band across
  the top over a dark body, and white status-bar icons, carrier text and date over the light band.
  Status-bar strip, top 4 % of the screenshot: median luminance 185 on both, 98th-percentile (the
  icons) 255 on both. On the home screen both likewise show white icons over the light top.
- WallpaperColors, from `dumpsys activity service SystemUIService` (`dumpsys wallpaper` prints
  `isColorExtracted=false` and no colours in this build, so it is not the source):

  ```
  system: [WallpaperColors: ff343e65 ff100f19 ffadc1e4 ff2f5269 ff524637 ff231e24 ff3c332e ffa8a298 ffc7c5c3 ff000000 h: 6]
  lock:   [WallpaperColors: ff343e65 ff100f19 ffadc1e4 ff2f5269 ff524637 ff231e24 ff3c332e ffa8a298 ffc7c5c3 ff000000 h: 6]
  ```

  Identical on emu and on stock. Hints `h: 6` = `HINT_SUPPORTS_DARK_THEME` (2) |
  `HINT_FROM_BITMAP` (4); `HINT_SUPPORTS_DARK_TEXT` (1) is not set. The primary colour is
  `ff343e65` (dark blue) and the second is `ff100f19` (near black), so the bitmap is classified as
  dark overall, and SystemUI draws light icons, including over the light strip at the top.
- `settings get secure theme_customization_overlay_packages` is null on both.

### Verdict

Android's behaviour, not simee's display path. emu and stock compute identical WallpaperColors with
no dark-text hint from the same wallpaper and draw the same light icons. The hint is computed over
the whole bitmap, not the strip behind the status bar.

Not done: a real Pixel on API 36 (the stock emulator is the comparison the issue names first), and
any change to simee's default devices. If smoke and demo recordings (#584) should be readable over a
light top, use a wallpaper whose hints carry `HINT_SUPPORTS_DARK_TEXT`, or a uniformly dark one; that
is a simee default and is not part of this research.

## Reproducing

The AVDs were created with
`emu -create-avd lane-cmp-e -sysdir system-images/android-36/google_apis/arm64-v8a -no-golden` and
`avdmanager create avd -n lane-cmp-s -k "system-images;android-36;google_apis;arm64-v8a" -d pixel_8`,
and booted on ports 5754 (emu) and 5756 (stock).
