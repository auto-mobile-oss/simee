---
kind: fixed
---
iOS `screen_identity` (#4617): a type-5 element on an alert controller's view is a `UIActionSheet`; a permission prompt over an app whose read failed is keyed to that app, not SpringBoard; an app's alert windows are read after its other windows. A typed value that equals its placeholder reads empty, and the docs now say the data can't tell the two apart (#4503).
