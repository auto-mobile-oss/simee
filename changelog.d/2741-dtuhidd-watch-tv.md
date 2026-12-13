---
kind: changed
---
Apple Watch and Apple TV input under Xcode 27's `dtuhidd` switch (#2741): with
`com.apple.coredevice.dtuhidd.active` set (Device Hub), a watch's taps, swipes and crown press and
a TV's keys and Siri Remote arrows go through `dtuhidd` instead of being refused, with no
`backboardd` restart. The TV remote's other buttons keep their own service; the crown's turn, watch
gestures and the remote's touch surface are still refused until `repair_input`.
