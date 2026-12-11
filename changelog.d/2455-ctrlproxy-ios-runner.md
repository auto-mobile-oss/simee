---
kind: added
---
CtrlProxy's iOS XCTest runner is imported from AutoMobile into `ondevice/ios/control-proxy`, with its `sdk-wire` package (#2455): the iPhone, tvOS, visionOS and watchOS variants, same targets, bundle ids and test identifier, built by `scripts/ondevice-build.sh ios` with `xcodebuild build-for-testing` (unsigned, Xcode 26.6 or 27.2).
