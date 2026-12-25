---
kind: added
---
`observe` takes `stock_timeout_ms` (`simee observe --stock-timeout-ms`) on Android: how long its `uiautomator dump` may wait for a still screen before it gives up. The default stays at three tries, about 34 s on a screen that keeps moving (#4913).
