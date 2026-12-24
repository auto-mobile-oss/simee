---
kind: added
---
`ble_peripheral` (#2524) puts a simulated BLE peripheral in the radio range of an Android device simee's
emu runs: a name, services and characteristics an app can find, read, write and subscribe to. A call
changes a characteristic's value, reads the peripheral's state or stops it. The device must be booted in a
netsim group (`SIMEE_BT_NETSIM`), and every device in the group sees the peripheral.
