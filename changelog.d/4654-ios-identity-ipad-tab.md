---
kind: fixed
---
iOS `screen_identity` (#4654, #4617): the selected item of an iPad's floating tab bar is the tab, so an iPad app with a bare navigation bar has an identity (`medium`) instead of `null`; a selected list row elsewhere is still no tab. A real action sheet reads as `UIAlertController`, as its view is an alert's in every way the tree shows, and the docs no longer promise `UIActionSheet` for it.
