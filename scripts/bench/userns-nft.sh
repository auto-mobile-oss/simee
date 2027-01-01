#!/usr/bin/env bash
# Spike for #210: can a user namespace without host root block and count traffic per uid with nftables?
# Run as an ordinary user; runs itself again as root of a new user and network namespace.
set -euo pipefail
if [ "${1:-}" != inside ]; then
  echo "kernel $(uname -r), nft $(nft --version)"
  echo "loaded before: $(lsmod | awk '/^nf|^nft/{printf "%s ", $1}')"
  unshare --user --map-root-user --map-auto --net "$0" inside
  echo "loaded after: $(lsmod | awk '/^nf|^nft/{printf "%s ", $1}')"
  exit
fi
echo "id map:"; cat /proc/self/uid_map
ip link set lo up
nft -f - <<'RULES'
table inet simee {
  set blocked { type uid; elements = { 10123 }; }
  set out { typeof meta skuid . meta oif; flags dynamic; counter; size 65535; }
  set in { typeof meta skuid . meta iif; flags dynamic; counter; size 65535; }
  chain output { type filter hook output priority 0;
    meta skuid @blocked drop
    add @out { meta skuid . meta oif }
  }
  chain input { type filter hook input priority 0;
    meta skuid @blocked drop
    add @in { meta skuid . meta iif }
  }
}
RULES
d=$(mktemp -d); head -c 100000 /dev/zero >"$d/f"; chmod -R a+rX "$d"
python3 -m http.server --bind 127.0.0.1 --directory "$d" 8099 >/dev/null 2>&1 &
server=$!; trap 'kill $server' EXIT
for _ in $(seq 50); do curl -s -o /dev/null http://127.0.0.1:8099/ && break; sleep 0.1; done
as() { setpriv --reuid "$1" --regid "$1" --clear-groups curl -sS -m 3 -o /dev/null -w "uid $1: http %{http_code}, %{size_download} bytes\n" http://127.0.0.1:8099/f || echo "uid $1: curl exit $?"; }
as 10123; as 10124
nft delete element inet simee blocked '{ 10123 }'
echo "rule removed:"; as 10123
nft list set inet simee out; nft list set inet simee in
