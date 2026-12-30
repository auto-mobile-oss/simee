# android_test: an androidTest suite on several devices at once

`android_test` (#5475) takes an app APK and its test APK, runs the suite on the running devices you
name, and answers with one report in [`host_test`](host-test.md)'s shape.

```bash
simee android-test Pixel_9 Pixel_8 Pixel_7 --app app-debug.apk --test app-debug-androidTest.apk
simee android-test Pixel_9 --app app.apk --test test.apk --filter 'com.example.*Test#opens*' --test-timeout-s 60
```

The command prints each test that didn't pass, the summary line and what each device ran. It exits
non-zero unless every test ran and passed.

## How the tests are shared

- Both APKs are installed on every device, and stay there. The runner is the one the test APK's
  manifest declares.
- The first device lists the suite without running it. Each device then takes the next class when
  it is free, so a slow class holds one device and not the run.
- Each class runs in an `am instrument` of its own, so a class never sees what another left in
  the process. What it left on the device, such as files and preferences, stays.
- Results are ordered by class and test name, so the report doesn't depend on which device ran what.

## A test that doesn't come back

| What happened | In the report |
|---|---|
| The app's process died | An `error` of the test it was in, with the end of the device's crash log |
| The test said nothing for `test_timeout_s` (300 by default) | An `error`, and the app is stopped |
| The device went away | No result. Its tests go to another device, and `devices` says why it is `lost` |
| No device was left | An `error` for each test that never ran |

After a crash or a hang, the tests of that class that hadn't run yet go on, on the next free device.
No test is ever left out of the report or counted as passed without a result.

## Backends

Both run the same `am instrument` commands. Native uses simee's own adb client, for devices simee's
emulator runs. Stock uses the `adb` binary, for any device it lists.

## Limits

- Devices must be running already: `simee boot-many` starts several.
- Each class starts the app again, which a suite of many short classes notices.
- The tests see a device that other classes ran on. A suite that needs clean app data has to clear it.
