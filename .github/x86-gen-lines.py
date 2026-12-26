"""x86-gen-lines.py BINARY: reads addresses (hex, one a sample) from stdin; where the time went, by the innermost source line and
by every function on the way there, inlined ones included."""
import collections, json, re, subprocess, sys
ips = collections.Counter(l.strip() for l in sys.stdin if l.strip())
total = sum(ips.values())
tool = sorted(subprocess.run("ls /usr/bin/llvm-symbolizer-* /usr/lib/llvm-*/bin/llvm-symbolizer 2>/dev/null", shell=True, capture_output=True, text=True).stdout.split())[-1]
out = subprocess.run([tool, "--obj=" + sys.argv[1], "--output-style=JSON", "--inlines", "--demangle"], input="\n".join("0x" + i for i in ips) + "\n", capture_output=True, text=True, check=True).stdout
short = lambda f: re.sub(r"::h[0-9a-f]{16}$", "", f)
place = lambda f: "/".join(f.split("/")[-3:])
self_, incl, lines, own = (collections.Counter() for _ in range(4))
rows = []
for (ip, n), line in zip(ips.items(), out.splitlines()):
    chain = [(short(s["FunctionName"]), place(s["FileName"]), s["Line"]) for s in json.loads(line).get("Symbol", [])]
    if not chain:
        self_["?"] += n
        continue
    rows.append([ip, n, chain])
    self_[chain[0][0]] += n
    for f in {c[0] for c in chain}:
        incl[f] += n
    # The line of our own code that the time is for, whatever of the standard library was inlined there.
    ours = next((c for c in chain if "emu-x86" in c[1] or "src/" in c[1] and "library" not in c[1] and "core/" not in c[1] and "alloc/" not in c[1]), chain[-1])
    own[f"{ours[1]}:{ours[2]}  {ours[0][-70:]}"] += n
for name, c, k in (("INCLUSIVE, with what is inlined", incl, 90), ("SELF, inlined functions as their own", self_, 60), ("LINES of ours", own, 130)):
    print(f"=== {name} ({total} samples)")
    for f, n in c.most_common(k):
        print(f"{100 * n / total:6.2f}%  {f[:170]}")
json.dump(rows, open("rows.json", "w"))
