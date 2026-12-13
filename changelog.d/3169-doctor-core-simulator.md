---
kind: fixed
---
`doctor` compares the installed CoreSimulator with the selected Xcode's again (#3169). Xcode 26
and 27 ship CoreSimulator in `XcodeSystemResources.pkg`, not as a framework in the app, so the
Xcode side was never found and the comparison never ran; doctor now reads the version from the
pkg's `PackageInfo`, and says which side couldn't be read when one can't.
