---
kind: added
---
Prototypes have a Bluetooth Low Energy module, `ble`: scan, connect, read, write and subscribe, with notifications landing in `/data`. There is no
radio behind it yet, so the calls answer `unavailable`, until `prototype {action: simulate, event: ble.adapter}` describes peripherals; from then
on they answer the same way on Android and iOS, and the host can send notifications, drop a link or turn Bluetooth off.
