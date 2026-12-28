# CarPlay fixture

A standalone charging-category app with fixed list and grid tabs. Selecting a list item pushes a detail list. The phone scene initializes AutoMobileSDK; CarPlay connection opts in to its read-only template snapshot.

```bash
scripts/ondevice-build.sh ios:fixtures     # ondevice/out/ios/fixtures/CarPlayFixture.app, for the simulator
simee install <udid> ondevice/out/ios/fixtures/CarPlayFixture.app
simee launch <udid> dev.jasonpearson.automobile.CarPlayFixture
```

The build is ad-hoc signed and embeds the charging entitlement, without which the app installs on the
simulator but never appears on CarPlay. Device distribution requires Apple's charging entitlement
approval and a signing profile.

For interactive use on iOS 26.x, select **I/O > External Displays > CarPlay** in Simulator, then
open the fixture on the CarPlay display. iOS 27.x simulators lack CarPlay projection support.
Use the SDK route (`GET /carplay/templates`) for template snapshots there.
