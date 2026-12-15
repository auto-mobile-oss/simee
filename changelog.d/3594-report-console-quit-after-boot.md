---
kind: added
---
emu's `-report-console` and `-quit-after-boot` (#3594), as stock's: `-report-console
tcp:<port>|unix:<path>[,server][,max=<n>][,ipv6]` sends the bound console port as decimal text
before the guest starts (a failure ends the launch with stock's message), and `-quit-after-boot
<timeout>` exits 0 as soon as the guest reports boot completed. Both were ignored with a warning.
