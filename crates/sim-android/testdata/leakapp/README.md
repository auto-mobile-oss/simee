# leakapp

A debuggable test app for `mem_leaks` with allocation stacks (#697). On start, its JNI library
leaks 50 allocations of 4 KiB from `leakA` and 30 of 8 KiB from `leakB`, dropping every pointer.

Build with `./build.sh` (writes `leak.apk` here; `out/` and `leak.apk` are ignored), then:

```bash
adb -s emulator-5554 install -r leak.apk
simee launch <avd> com.rl01.leak --malloc-stack-logging
simee call mem_leaks '{"device":"<avd>","bundle_id":"com.rl01.leak","stacks":true}'
```

`mem_leaks-stacks-api35.json` is that call's answer on an API 35 `google_apis` userdebug image:
86 leaks, 9 groups, the 4096-byte group's stack naming `Java_com_rl01_leak_MainActivity_leakA` in
`libleak.so`, and the 8192-byte group naming `leakB` (29 of 30 counted; one stays reachable).
Counts and addresses vary per run; a test asserts on groups and frame names, not exact numbers.
