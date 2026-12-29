---
kind: changed
---
`boot --profile slim` turns off three more iOS daemons, for Ask to Buy, iCloud notices and iCloud Keychain (#2735): about 38 MB less per device on iOS 26.5 and 10 MB on 27.2 (measured on a busy Mac). An app that tests one of those should boot without `slim`.
