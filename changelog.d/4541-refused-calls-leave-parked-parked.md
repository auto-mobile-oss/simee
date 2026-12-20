---
kind: changed
---
A call simee refuses for its parameters alone no longer wakes a parked device (#4541). Before `ensure_unparked` unparks a parked iOS or Android device, the call's method makes the refusals its parameters decide (`tap` with no `y`, `type` text that has no key, `select` with an unknown extent, `launch` with an iOS-only or Android-only parameter, `location` out of range, a `settings` request that doesn't parse, and the rest of `android::EARLY` and `refuse_early::IOS`): the error is the one a device that isn't parked gives, the park record stays, and the result never says `unparked`. A refusal that needs the running device still unparks first. Methods not covered yet are listed in `crates/sim-api/src/refuse_early_later.txt`, which only shrinks.
