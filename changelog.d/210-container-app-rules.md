---
kind: added
---
Android in a container applies its per-app firewall (app standby, battery saver, doze, background limits) and counts each app's data
usage. Needs nftables in the host's kernel, and no root. Metered network limits, VPN lockdown and usage by traffic tag aren't there yet.
