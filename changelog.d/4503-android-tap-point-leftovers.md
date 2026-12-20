---
kind: fixed
---
Android stock-path `act` (#4503, leftovers of #4460): a scroll swipes inside the part of the node a finger reaches (on its display and window, off the keyboard and any window over it) instead of the whole box clipped only to its window; the covered-node error says which window covers the node, no longer that it is "drawn over all of it" when a dialog and the keyboard cover it together; and a window of one of SystemUI's siblings (`com.android.systemui.*`, such as the accessibility menu) is a `system` window that lets a tap through, as AutoMobile's prefix test has it, not an app window that covers.
