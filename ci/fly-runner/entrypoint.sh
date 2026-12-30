#!/usr/bin/env bash
# A Fly runner machine's main process, as root: makes the volume (/work) the `runner` user's, then
# runs the GitHub Actions runner as that user (runner.sh).
set -euo pipefail
mkdir -p /work/_work /work/home /work/tmp
# The first start, or a volume from before jobs ran as `runner`.
if [ "$(stat -c %u /work/home)" != 1001 ] || [ "$(stat -c %u /work/_work)" != 1001 ] || [ "$(stat -c %u /work/tmp)" != 1001 ]; then
  chown -R runner:runner /work
fi
chown runner:runner /work
exec setpriv --reuid=1001 --regid=1001 --init-groups env HOME=/work/home USER=runner /opt/simee/runner.sh
