---
kind: added
---
A prototype can sell its spec's products with a built-in fake store, on Android and on iOS simulators: `commerce.purchase` opens a
sheet marked "No real charge", entitlements are stored encrypted on the device, survive a relaunch and expire, and `commerce.restore`
reads them again. `prototype {action: simulate}` queues any purchase outcome, settles a pending one, and renews, refunds or ends a
subscription with `commerce.entitlementsChanged`; `clear_storage` deletes what was bought.
