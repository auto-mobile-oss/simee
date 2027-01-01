# iOS CtrlProxy runner launch captures

Copied verbatim from AutoMobile (commit `70ee1eb20e`), for `ctrlproxy::ios_launch` (#3640):

- `ps-captured.txt`: `test/fixtures/ios-runner-progress/ps-captured.txt`, `ps` rows (`pid ppid time args`) from a host with an iOS 26.5 simulator booted, idle `launchd_sim` and its children included.
- `runner-output-captured.txt`: `test/fixtures/ios-runner-launch-failure/runner-output-captured.txt`, xcodebuild's `stream<TAB>chunk` output from a launch whose runner could not bind its port (2026-10-23).
