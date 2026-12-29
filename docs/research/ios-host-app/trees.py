"""trees.py HOST_DIR SIM_DIR ID...: accessibility elements of each screen on the host against the simulator's.
Elements are compared by label, value, id, traits and frame (2 points of slack); prints what differs."""
import json
import os
import sys


def leaves(node, out):
    if node.get("element"):
        out.append(node)
    for child in node.get("children", []):
        leaves(child, out)


def load(path):
    out = []
    for root in json.load(open(path)):
        leaves(root, out)
    return [(n.get("label", ""), n.get("value", ""), n.get("id", ""), n.get("traits", 0), n.get("frame", [])) for n in out]


def same(a, b):
    return a[:4] == b[:4] and all(abs(x - y) <= SLACK for x, y in zip(a[4], b[4]))


SLACK = float(os.environ.get("SLACK", 2))
host, sim = sys.argv[1:3]
for name in sys.argv[3:]:
    paths = [f"{d}/{name}.json" for d in (host, sim)]
    if not all(map(os.path.exists, paths)):
        print(f"{name}: missing {[p for p in paths if not os.path.exists(p)]}")
        continue
    a, b = map(load, paths)
    extra = [x for x in a if not any(same(x, y) for y in b)]
    gone = [y for y in b if not any(same(x, y) for x in a)]
    print(f"{name}: {len(a)} host, {len(b)} simulator, {len(a) - len(extra)} same")
    for sign, xs in (("+host", extra), ("-sim ", gone)):
        for x in xs[:6]:
            print(f"    {sign} {x[0][:60]!r} {x[1][:24]!r} {x[2]!r} {x[3]} {x[4]}")
