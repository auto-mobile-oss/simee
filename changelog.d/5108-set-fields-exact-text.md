---
kind: fixed
---
`set_ui_state` types a text field unless it already holds exactly the value asked for, and no longer takes a changed sign, decimal point, letter case or address for the app's formatting (#5108): a field that held `15` counted as set to `1.5`.
