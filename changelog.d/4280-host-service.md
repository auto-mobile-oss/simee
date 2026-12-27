---
kind: added
---
Run simee as a host service (#4280): `--config PATH` on `simee serve` and `simee mcp` sets a host up
from one file, `simee config check` and `simee config apply` check and apply it (SIGHUP too), `simee service
install --launchd` or `--systemd` keeps the server running, and declared pools stay warm with
no outside caller. `ready` and `GET /readyz` say whether the host can take work.
