---
kind: fixed
---
On iOS with the keyboard up, `hit_test` answers what is above the keyboard instead of the keyboard's empty window. An app's keyboard is listed over the app's own alert with a text field, so its keys are found and a tap by selector on one is no longer refused as covered.

A text field under a scroll bar that iOS lists over it, as in an alert, can be tapped by selector or `act`, and `hit_test` answers the field.
