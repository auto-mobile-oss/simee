---
kind: fixed
---
`tooling_inventory` and `tooling_check {platform: ios}` give an SDK pairing only fixes that work: a point release's SDK (Xcode 26.6's iOS 26.5.1) is a `substitute` on the installed 26.5 runtime, a `match set` never names a runtime that runs a single device model, and a build Apple's catalog doesn't list has no download fix, with the reason (`tooling_inventory` doesn't ask the catalog, and marks a download it offers `fix_unverified`). `tooling_stage` with no items no longer asks xcodebuild for such a build (#6022).
