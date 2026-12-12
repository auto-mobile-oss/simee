# Making devices trust the simee CA (#873)

HTTPS inspection (`network_inspect`, #182, #716) decrypts a device's TLS with a leaf certificate
signed by the host's simee CA. That only works when the client on the device trusts the CA. This
note records why Chrome on an Android emulator refused it, what each store is read by on each API
level and platform, and what simee does now. The code is `sim_core::ca_trust` (the per-API plan,
store paths, the no-root refusal and the manual path's notes), `sim_android::inspect` (the guest scripts) and
`sim_api::android_net` / `ios.rs` (the `network_inspect` method).

## The failure

Owner report, 2026-11-29: with inspection on, the desktop's Network pane said "on: decrypting the
device's HTTPS with this host's simee CA", Chrome showed `NET::ERR_CERT_AUTHORITY_INVALID` for
example.com, and the table showed `CONNECT example.com` failed.

Reproduced on an API 36 google_apis AVD under simee's emu (Chrome 133.0.6943.137), with
`network_inspect {on: true}` from `main` at ce0382ac:

- The CA was where simee put it: `/system/etc/security/cacerts/cb8696eb.0` existed (a tmpfs over
  the system store) and zygote64's mount namespace had the bind over
  `/apex/com.android.conscrypt/cacerts`. `/data/misc/user/0/cacerts-added` did not exist.
- Chrome showed the interstitial. `network_flows` said `CONNECT example.com`, outcome
  `failed: the app refused simee's certificate (received fatal alert: CertificateUnknown)`, and
  the host became `pinned` (later tunnels to it pass through undecrypted).

**Cause.** Chrome on Android doesn't use the platform's system store. Since Chrome 115 it verifies
with the Chrome Root Store (the rollout table in Chromium's
`net/data/ssl/chrome_root_store/faq.md`: Android, enabled by default in 115), and the only local
roots it adds are the user store's: `net/cert/internal/trust_store_android.cc` builds its store
from `GetUserAddedRoots()` and reloads it when the platform's `CertDatabase` says the trust store
changed. simee's install (#182) went to the system and APEX stores only, which is right for apps
(Conscrypt) and invisible to Chrome.

Measured on the same AVD (`/Users/jason/.claude/orchestrate/kaeawc__simee/ca873/` holds the
screenshots):

| Where the CA was | Chrome loads https://example.com |
| --- | --- |
| system store tmpfs + APEX bind (main's install) | `ERR_CERT_AUTHORITY_INVALID`, handshake refused |
| plus `/data/misc/user/0/cacerts-added/cb8696eb.0` (system:system 0644, `restorecon`), Chrome restarted | loads, flow `decrypted`, `ok` |
| user-store file added while Chrome ran, then `am broadcast -a android.security.action.TRUST_STORE_CHANGED` as root, no restart | a new host (example.net) loads decrypted; example.org, refused before the file was added, stayed pinned for that inspection run |

## Android: which store each client reads

| Store | Path | Read by | Writable how |
| --- | --- | --- | --- |
| System | `/system/etc/security/cacerts` | Conscrypt through API 33: every app's `HttpsURLConnection`, OkHttp, Cronet, WebView | read-only system partition: a tmpfs over it (root), or `adb remount` on a writable system |
| Conscrypt APEX | `/apex/com.android.conscrypt/cacerts` | Conscrypt from API 34 (Android 14 moved the roots into the updatable module) | immutable APEX: a bind mount over it in each process's mount namespace (root); zygote's namespace covers apps forked later |
| User | `/data/misc/user/<user>/cacerts-added` | Chrome (with the Chrome Root Store); apps targeting API 23 or lower; apps whose network security config has `<certificates src="user"/>` (e.g. a debug build) | Settings > "Install a certificate" > CA certificate; or root writing the file and sending `TRUST_STORE_CHANGED` |

Every API level from 24 to 37 has the user store and Chrome's rule, so the plan differs only in
the APEX store:

| API | Root (google_apis, `su 0`) | No root (google_apis_playstore, Play Store images) |
| --- | --- | --- |
| 24–33 | system tmpfs + user store | manual install (user store): Chrome only |
| 34+ | system tmpfs + APEX binds + user store | manual install (user store): Chrome only |

`sim_core::ca_trust::android_plan(api, root)` is that table, tested on the host.

**Root per image.** google_apis images are userdebug builds with `su` and `adb root`; google_play
(`google_apis_playstore`) images are user builds with neither (`adbd cannot run as root in
production builds`), so nothing outside `/sdcard` can be written. A person can still install the
CA from Settings into the user store, which is enough for Chrome. By default simee refuses
inspection there, as it did before #873, and says how to proceed: a google_apis image, or
`trust: "manual"`. With `trust: "manual"` simee leaves the certificate at
`/sdcard/Download/simee-inspection-ca.crt`, keeps inspection on, and returns
`trust: "manual: …"` and `trust_note` (also in `network_state` while on, and shown by the
desktop instead of "decrypting") with the steps. Apps other than Chrome then trust it only if
their network security config trusts user CAs. simee can't remove a CA the person installed:
off deletes only the Download copy, answers `ca_removed: false`, and its `note` says the CA stays
trusted until the person removes it (Trusted credentials > User). The manual path is opt-in so a
caller that inspects only where it works (a harness, an MCP agent) still gets the refusal rather
than a device pointed at a proxy it refuses.

**Mount namespaces.** The APEX bind must be in each app's mount namespace: zygote's (for apps
started later) and every running app's (each forked with a copy). `in_app_namespaces` walks
zygote and zygote64 and their children with `nsenter --mount`. Chrome needs no bind (it never
reads the APEX store); its sandboxed renderers don't verify certificates, the browser process does.

**Running apps.** Conscrypt's `TrustedCertificateStore` reads files on demand, but a
`TrustManager` an app already built may cache. Chrome reloads its user roots on
`TRUST_STORE_CHANGED` (a protected broadcast: root may send it, the shell can't), which simee
sends after writing and after removing the file. A host that refused the CA before is pinned by
the proxy for the rest of that inspection run: turn inspection off and on to retry it.

**Persistence.** The tmpfs and binds go with a reboot; the user-store file is on `/data` and stays
until `network_inspect {on: false}` or `network_clear` deletes it (by name, from the device's
record, from any simee process, and only while it still holds a simee CA). `network_state`'s
`stale.trusted` reads both stores, so it stays true after a reboot while that file is there.

**Sharing the stores with `cert_install`** (#685, #769). Inspection picks each file's name with
`sim_core::cert::store_name` (`<subject_hash_old>.<n>`, the first name no other CA in that store
has) and writes a store only when no file there already holds the simee CA. The device's record
lists the system and user files inspection wrote, and off removes only those, after checking each
file's SHA-256 (and, in the system store, simee's list of added names). So a CA `cert_install` or
Settings put there survives inspection on and off; a `cert_install` that finds the CA inspection
wrote takes it over (the record stops listing it). The user store also shows Android's "Network may be monitored"
notice while the file is there.

### Options considered

- **Writable system** (`-writable-system`, `adb remount`): persistent, but needs root anyway, a
  CoW layer for the system image, and does nothing for the APEX store on 34+ or for Chrome.
- **Boot-time injection by emu** (simee owns the VMM): emu could append a cpio to the guest's
  initrd at boot without touching the image on disk, e.g. Android's debug ramdisk
  (`androidboot.force_debuggable`, `/force_debuggable`, `adb_debug.prop`, the userdebug
  sepolicy) to make a Play Store image rootable, after which the runtime path above applies.
  Not built or measured: it needs the matching userdebug sepolicy per image and would change what
  a Play Store image is (Play Integrity, Play services), which the person chose that image for.
- **`network_security_config`**: the app's own choice; simee can't change an installed app's.
  Debug builds can opt in to user CAs with `<debug-overrides>`.
- **Runtime mounts plus the user store** (chosen): least invasive, nothing on disk, every
  rootable API level, Chrome included.

## iOS simulators

`simctl keychain <udid> add-root-cert <pem>` writes the certificate and a `tsettings` row (full
trust for SSL and every other policy) to the device's
`data/private/var/protected/trustd/private/TrustStore.sqlite3`; trustd reads it, so Safari and
`URLSession` trust it with no Settings > General > About > Certificate Trust Settings toggle
(that toggle is for profiles installed by hand). The row's trust settings are an empty array,
which Apple's trust settings read as "trust as a root for every policy". simee does this when inspection turns on
(`keychain_trust`, `crates/sim-api/src/ios.rs`) and deletes the row and restarts trustd when it
turns off (`keychain_distrust`), since `simctl keychain` can add a root but not remove one.
Writing `TrustStore.sqlite3` directly would work too but depends on its schema; `simctl` is the
supported path. Measured below: nothing was missing on iOS.

## Live checks

2026-11-29, Apple silicon host, release `simee --features inspect` and simee's emu; screenshots
and flow dumps in `/Users/jason/.claude/orchestrate/kaeawc__simee/ca873/`.

- **Android 16 (API 36) google_apis, Chrome 133.0.6943.137.** Before this change: the interstitial
  above (`android-before.png`). After: `network_inspect {on: true}` answered
  `trust: "system store, Conscrypt APEX store, user store (…)"`; Chrome, already running (same
  pid before and after, not restarted), loaded `https://example.com/?r=873` with no warning
  (`android-after.png`), and `network_flows` listed `GET example.com /?r=873`, status 200,
  `decrypted`. Google Play services' own requests (Conscrypt, through the APEX bind) were
  decrypted too: 20 of 22 flows `decrypted ok`. Off removed the user-store file, the system store
  tmpfs and zygote64's bind.
- **iOS 27.2 simulator (iPhone 17 Pro), Safari.** No change was needed: `simctl keychain
  add-root-cert` wrote a `tsettings` row whose trust settings are an empty array (Apple's "always
  trust as a root", for every policy), Safari loaded `https://example.com/?r=874` with no warning
  (`ios-safari.png`), and `network_flows` listed `GET example.com /?r=874` and `/s.js`, status 200,
  `decrypted`. Off deleted the row.

## Related

PR #769 (the certificates API: `certs`, `cert_install`, `cert_remove`) installs a CA in either
store on request and lists the stores; `certs` shows inspection's user-store file as a removable
simee CA. The two share `sim_core::ca_trust`'s store paths, `sim_android::inspect`'s
`valid_name`, and the rules above for who owns a file.
