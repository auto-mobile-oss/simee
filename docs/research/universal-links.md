# Universal links on the iOS simulator (#3052)

How an `https://` link reaches an app on the simulator without the app's
`apple-app-site-association` (AASA) server being reachable, and what `app_links` and
`open_url {route: "app"}` build on. Measured on an iPhone 17 Pro, iOS 27.2 (24B8117), Xcode 27.2,
2026-12-10, with the sample app in [`universal-links/`](universal-links/) (`build.sh <out>`: an
`applinks:example.test` app that records every URL it receives, and how, to `<tmp>/links.json`).

## Where swcd keeps the association

`swcd` (`/usr/libexec/swcd`, launchd label `com.apple.swcd`) keeps one entry per (service, app,
domain) in `swc.db`, an `NSKeyedArchiver` archive (not SQLite) in its data container:
`<device>/data/Containers/Data/InternalDaemon/<uuid>/com.apple.SharedWebCredentials/swc.db`
(`databaseVersion` 9). An entry (`SWCEntry`) holds `appID` (`<team>.<bundle id>`, or the bundle id
for some system apps), `service`, `domain` (`host`, `wildcard`, `port`, `modeOfOperation`: 1 is
`?mode=developer`), `patternList` (a binary plist of pattern blobs: a flags byte, the path, a NUL),
`lastCheckedDate`, `lastErrorJSON`, `retryCount` and `fields`, the `SWCFields` bitfield from
`swcd`'s type encoding: `userApproval` 2 bits, `siteOrFrameworkApproval` 2, `updating` 1,
`systemApplication` 1, `enabledConfiguration` 2, `enterpriseManaged` 1, `systemPlaceholder` 1,
`provenance` 3, then `relativeOrder` (unspecified 0, approved 1, denied 2 for each approval).

`swcd` registers an app's entitlement domains within seconds of an install (it reads the
entitlements from the executable's `__TEXT,__entitlements` section, as Xcode's simulator builds
carry them) and then asks Apple's CDN for the AASA file. For `example.test` the CDN refuses
(`SWCERR00202 Connections to private/reserved IP addresses are not allowed`), the entry stays
`sa = unspecified`, and `simctl openurl https://example.test/path` opens Safari.

## The candidate routes

| Route | Result |
|---|---|
| Built-in AASA JSON in the bundle (`<App>.app/Library/SharedWebCredentials/<domain>.json`, as Reminders, Maps and News ship) | Ignored for a third-party app: the entry still goes to the CDN. Only system apps' built-in files are read. |
| Developer mode (`applinks:dev.example.test?mode=developer`) | Developer mode is on by default on the simulator (`swcd` logs `Developer mode enabled: YES`), and the domain skips the CDN (`route: .wk`), but `swcd` still fetches `https://<host>/.well-known/apple-app-site-association` itself: with no DNS for the host it fails (`NSURLErrorDomain -1003`) and the link opens Safari. Useful only when the developer's server is reachable from the host. |
| Seed `swcd`'s state | Works. With `swcd` stopped (SIGKILL: on SIGTERM it saves its own copy), the entry is set to `siteOrFrameworkApproval` approved, a pattern list of one `*` path, no error, and `lastCheckedDate` `distantFuture` (what built-in entries carry, so `swcd` never checks it again); `swcd` rereads the file when launchd restarts it. `simctl openurl https://example.test/path` then makes `lsd` open the app with `UIActivityContinuationAction`: the app receives `NSUserActivityTypeBrowsingWeb` in its connection options at a cold launch and in `scene(_:continue:)` when it is running. The override survives other apps' installs and restarts of `swcd`. |
| Deliver the `NSUserActivity` directly (FrontBoard's open-application request with a continuation action) | Not built: the seeded state makes the system's own path deliver it, so nothing private is called from the host. |

Two limits seen: reinstalling (or updating) the app makes `swcd` check the entry again ("needs its
JSON updated because the app PI changed"), so an override is set after an install; and an ad-hoc
signature that claims `com.apple.developer.*` entitlements can't be spawned on the host (POSIX
162), so the sample keeps its entitlements in the section only, as Xcode does.

## What simee builds on it

- `app_links {action: get}` on iOS reads `swc.db` in process (`sim_guest::swc`) and answers in
  Android's shape: each `applinks` domain's state (`verified`, `denied` or `none`), its approvals,
  mode, last check, error and whether simee's override holds it; a domain the entitlement claims
  that `swcd` hasn't registered yet reads `registered: false`.
- `set` verified (or approved) writes the override above; denied denies the site the same way;
  selected and unselected set the user's approval; no_response, `reset` and `verify` drop the
  approvals so `swcd` checks again. `swcd` is stopped before the read and after the write.
- `open_url {route: "app", bundle_id}` sets the override for the URL's host when it isn't approved
  yet, opens the URL, and answers with the app in the foreground afterwards. `route: "browser"` is
  refused: MobileSafari ignores a URL passed at launch (it restores its last tab), and `openURL`
  sends an approved domain to its app.

Stock: `simctl` has no associated-domains command (the host's `swcutil` needs root and talks to the
host's `swcd`), so `app_links` on iOS has one path.

## Reproduce

```bash
docs/research/universal-links/build.sh /tmp/links           # LinksSample.app
xcrun simctl install <udid> /tmp/links/LinksSample.app
simee app-links <udid> dev.simee.research.links get         # example.test: none, the CDN's error
simee open-url <udid> https://example.test/path              # app: com.apple.mobilesafari
simee open-url <udid> https://example.test/path --route app --bundle-id dev.simee.research.links
cat "$(xcrun simctl get_app_container <udid> dev.simee.research.links data)/tmp/links.json"
# [{"url":"https://example.test/path","via":"continue"}]
simee app-links <udid> dev.simee.research.links reset       # back to Safari
```
