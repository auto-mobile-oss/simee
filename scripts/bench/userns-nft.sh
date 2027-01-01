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
echo "early demux: $(cat /proc/sys/net/ipv4/ip_early_demux)"
nft -f - <<'RULES'
table inet simee {
  set blocked { type uid; elements = { 10123 }; }
  set out { typeof meta skuid . meta oif; flags dynamic; counter; size 65535; }
  set in { typeof meta mark . meta iif; flags dynamic; counter; size 65535; }
  set in_skuid { typeof meta skuid . meta iif; flags dynamic; counter; size 65535; }
  # Whose connection it is: proto, far address and port, near address and port.
  map flow4 { typeof meta l4proto . ip daddr . th dport . ip saddr . th sport : meta mark; flags dynamic,timeout; timeout 10m; size 65535; }
  map flow6 { typeof meta l4proto . ip6 daddr . th dport . ip6 saddr . th sport : meta mark; flags dynamic,timeout; timeout 10m; size 65535; }
  chain output { type filter hook output priority 0;
    meta skuid @blocked drop
    add @out { meta skuid . meta oif }
    meta l4proto { tcp, udp } meta nfproto ipv4 update @flow4 { meta l4proto . ip daddr . th dport . ip saddr . th sport : meta skuid }
    meta l4proto { tcp, udp } meta nfproto ipv6 update @flow6 { meta l4proto . ip6 daddr . th dport . ip6 saddr . th sport : meta skuid }
  }
  chain input { type filter hook input priority 0;
    add @in_skuid { meta skuid . meta iif }
    meta nfproto ipv4 meta mark set meta l4proto . ip saddr . th sport . ip daddr . th dport map @flow4
    meta nfproto ipv6 meta mark set meta l4proto . ip6 saddr . th sport . ip6 daddr . th dport map @flow6
    add @in { meta mark . meta iif }
  }
}
RULES
d=$(mktemp -d); head -c 100000 /dev/zero >"$d/f"; chmod -R a+rX "$d"
python3 -m http.server --bind 127.0.0.1 --directory "$d" 8099 >/dev/null 2>&1 &
server=$!; python3 -m http.server --bind ::1 --directory "$d" 8096 >/dev/null 2>&1 &
server6=$!; trap 'kill $server $server6' EXIT
for _ in $(seq 50); do curl -s -o /dev/null http://127.0.0.1:8099/ && break; sleep 0.1; done
as() { setpriv --reuid "$1" --regid "$1" --clear-groups curl -sS -m 3 -o /dev/null -w "uid $1: http %{http_code}, %{size_download} bytes\n" http://127.0.0.1:8099/f || echo "uid $1: curl exit $?"; }
as 10123; as 10124
nft delete element inet simee blocked '{ 10123 }'
echo "rule removed:"; as 10123
udp='import socket,threading
a=socket.socket(socket.AF_INET,socket.SOCK_DGRAM);a.bind(("127.0.0.1",8053))
import os
def serve():
    for _ in range(5): a.sendto(b"y"*1000,a.recvfrom(99)[1])
t=threading.Thread(target=serve);t.start()
c=os.fork()
if c==0:
    os.setresuid(10125,10125,10125)
    s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM);s.settimeout(3)
    print("udp uid 10125 got",sum(len((s.sendto(b"x",("127.0.0.1",8053)),s.recv(2000))[1]) for _ in range(5)),flush=True);os._exit(0)
os.waitpid(c,0);t.join()'
python3 -c "$udp"
setpriv --reuid 10126 --regid 10126 --clear-groups curl -sS -m 3 -o /dev/null -w "uid 10126 over IPv6: http %{http_code}, %{size_download} bytes\n" "http://[::1]:8096/f"
echo "want in: 10123 and 10124 over 100000 (the unblocked fetch), 10125 over 5000, 10126 over 100000"
for s in out in in_skuid; do echo "== $s"; nft list set inet simee $s | grep -E "counter packets"; done
