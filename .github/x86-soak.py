#!/usr/bin/env python3
"""The jobs of `.github/workflows/x86-soak.yml`, whose header says how to start it.

  plan   the settings in $MESSAGE, checked, as job outputs
  run    one job of the plan, $RUN, in the current directory: bin/ has emu, out/ gets the logs

Settings, a line each:

  what: soak               or `images`: one boot of each image
  ref: work/4830-seam      the branch or commit emu is built from. Every arm asks for Android's timeouts stretched ten times;
                           until the seam does that on simee's own board, x86-soak-ref/timeouts is that seam with it
  arms: soft kvm           `soft` is the translator; also `interpreter`, `check` (every block compared with the
                           interpreter), `check@3` (of each block, only its first 3 runs), `qemu`, the patched one without
                           KVM, the control that is as slow, and `kvm@12`,
                           KVM with 12% of a CPU for each vCPU: harsher than the translator, for the guest's kernel stalls
                           `+1cpu` after one gives its guest so many CPUs, `+1536mb` after that so much RAM, and `+ref2` takes the emu of the second of `refs`
  renderers:               runs of auto-mobile-oss/gfxstream that built its library: `kvm+fork1` draws with the first one's
                           in place of the renderer that emu pins
  refs:                    further branches or commits to build, for arms with `+ref2`, `+ref3` and so on
  cores: 1                 the guest's CPUs
  memory: 4096             its RAM in MiB; with `qemu`, 2048: API 36 had no display there in the one run with 4096
  jobs: 3                  how many run at once: these runners are shared with every pull request

For a soak:
  minutes: 20              or `boots: 200`: how much each arm does in all
                           `turns: 2` has the arms in turn, twice, each half the time and from a fresh disk each time
  controls: 100            percent of that for each of KVM and QEMU
                           or `tries: 30`: the app's WebView page alone, so often on each arm, `each: 15` a job, on one boot
                           each, with `wait: 90` seconds for a page; what a page that hangs waits for is looked into,
                           for the first `looks: 100` of an arm on a boot; `turns: 2` has the arms in turn, twice, each half the tries;
                           `slow: 30` gives the arms without KVM that percent of the tries;
                           `kvm@10` brakes the vCPUs then, after the boot, and `kvm@10all` all of emu to as much in all
                           or `rounds: 8`: what another emu or renderer costs (`arms: kvm kvm+fork1`), boots, swipes and pages of every
                           arm in every round, one job (scripts/ci/x86-soak-cost.py)
  shard: 240               minutes that one job may take, which runs every arm on its one host; more than that in all is
                           several jobs, each on a host of its own
  image: 36:default        <api>:<tag>; several take turns, a job each, and one that is there twice gets twice as many
  store: on                `off` turns Google's store off on the images that have it: it replaces itself and Play services in mid-run
  pressure: off            `on` keeps apps open while the app's page, ART's collector and one that takes all memory run
  crash: 0                 jobs, the first ones, whose app crashes once more than it owns up to: they have to fail, and stop
                           those that haven't started
  stop: 2                  once so many jobs have failed, those that haven't started yet don't; 0 for never

For images:
  images: 36:default ...   without it, every image that boots on KVM; images joined by a comma share a job
  limit: 1500              seconds that a boot on the translator may take
"""

import json
import os
import re
import subprocess
import sys

DEFAULTS = {
    "what": "soak",
    "ref": "work/4830-seam",
    "arms": "soft kvm",
    "cores": "1",
    "memory": "4096",
    "jobs": "3",
    "minutes": "",
    "boots": "",
    "tries": "",
    "rounds": "",
    "each": "15",
    "wait": "90",
    "refs": "",
    "renderers": "",
    "slow": "100",
    "turns": "1",
    "looks": "100",
    "crash": "0",
    "store": "on",
    "pressure": "off",
    "shard": "240",
    "controls": "100",
    "image": "36:default",
    "stop": "2",
    "limit": "1500",
    # What scripts/ci/x86-image-boots.sh boots on KVM (x86-images.yml). The last job's images draw with the host's GL,
    # which emu has none of on Linux (#2239): it turns them down before there is a CPU.
    "images": "35:default 36:default 37.0:default 37.2:default 35:google_apis 36:google_apis 37.2:google_apis"
    " 35:google_apis_playstore 36:google_apis_playstore 37.2:google_apis_playstore 37.2:google_apis_ps16k 36:google_atd"
    " 36:android-tv 36:google-tv 36:android-wear-signed 37.2:android-wear-signed 35-ext15:android-automotive"
    " 36.1:android-automotive 34:google-xr 37.0:android-desktop"
    " 34:default,34:google_apis,34:android-wear,33:android-automotive",
}
ARM = re.compile(
    r"(?:soft|interpreter|check(?:@(?:[2-9]|[1-9]\d))?|qemu|kvm(?:@[1-9]\d?(?:all)?)?)"
    r"(?:\+(?P<cpu>[1-8])cpu)?(?:\+(?P<mb>\d{4,5})mb)?(?:\+ref(?P<ref>[2-9]))?(?:\+fork(?P<fork>[1-9]))?"
)
IMAGE = re.compile(r"\d+(\.\d+)?(-ext\d+)?:[a-z][a-z0-9_-]*")
# A boot of the translator and its stop, with room: no shard may end by the runner's clock.
BOOT_MINUTES = {"kvm": 1.5, "slow": 6}


def settings(message):
    found = dict(DEFAULTS)
    for line in message.splitlines()[1:]:
        key, colon, value = line.partition(":")
        if not line.strip():
            continue
        if not colon or key.strip() not in DEFAULTS:
            sys.exit(f"not a setting: {line!r}")
        found[key.strip()] = value.strip()

    def number(key, least, most):
        if not found[key].isdigit() or not least <= int(found[key]) <= most:
            sys.exit(f"{key}: {least} to {most}")
        found[key] = int(found[key])

    if found["what"] not in ("soak", "images"):
        sys.exit("what: soak or images")
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._/-]*", found["ref"]) or ".." in found["ref"]:
        sys.exit(f"not a branch or commit: {found['ref']!r}")
    refs = found["refs"].split()
    if len(refs) > 8 or not all(re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._/-]*", r) and ".." not in r for r in refs):
        sys.exit("refs: branches or whole commits, eight at most")
    if any((m := ARM.fullmatch(a)) and m["ref"] and int(m["ref"]) > len(refs) + 1 for a in found["arms"].split()):
        sys.exit("arms: a +ref that isn't in refs")
    if not re.fullmatch(r"(\d{6,15}( |$)){0,9}", " ".join(found["renderers"].split())):
        sys.exit("renderers: ids of runs, nine at most")
    if any((m := ARM.fullmatch(a)) and m["fork"] and int(m["fork"]) > len(found["renderers"].split()) for a in found["arms"].split()):
        sys.exit("arms: a +fork that isn't in renderers")
    if not found["arms"].split() or not all(ARM.fullmatch(a) for a in found["arms"].split()):
        sys.exit("arms: soft, interpreter, check, check@<runs, 2 at least>, qemu, kvm or kvm@<percent>")
    if found["what"] == "images" and re.search("[@+]", found["arms"]):
        sys.exit("kvm@<percent>, +1cpu, +ref2 and +fork1 are for a soak")
    if sum(bool(found[u]) for u in ("minutes", "boots", "tries", "rounds")) > 1:
        sys.exit("one of minutes, boots, tries and rounds")
    if found["rounds"]:
        number("rounds", 1, 50)
        if re.search(r"@|cpu", found["arms"]):
            sys.exit("rounds: for whole arms, +ref2 and +fork1")
    if found["tries"]:
        number("tries", 1, 300)
        number("each", 1, 100)
        number("wait", 10, 900)
        number("turns", 1, 10)
        number("slow", 1, 100)
        number("looks", 0, 100)
    elif not found["boots"]:
        found["minutes"] = found["minutes"] or "20"
        number("minutes", 5, 6000)
        number("turns", 1, 10)
    else:
        number("boots", 1, 2000)
    if found["store"] not in ("on", "off"):
        sys.exit("store: on or off")
    if found["store"] == "off" and (found["what"] == "images" or found["rounds"]):
        sys.exit("store: for a soak without rounds")
    if found["pressure"] not in ("on", "off") or (found["pressure"] == "on" and not found["minutes"]):
        sys.exit("pressure: on or off, and for a soak of minutes")
    if any(m["mb"] and not 1024 <= int(m["mb"]) <= 12288 for a in found["arms"].split() if (m := ARM.fullmatch(a))):
        sys.exit("arms: 1024 to 12288 MiB")
    number("cores", 1, 8)
    number("memory", 1024, 12288)
    number("jobs", 1, 20)
    number("shard", 10, 300)
    number("controls", 1, 100)
    number("limit", 60, 15000)
    number("stop", 0, 256)
    number("crash", 0, 256)
    if not found["image"].split():
        sys.exit("image: <api>:<tag>")
    for image in [*found["image"].split(), *found["images"].replace(",", " ").split()]:
        if not IMAGE.fullmatch(image):
            sys.exit(f"not an image: {image!r}")
    return found


def shares(whole, most):
    """`whole` in as few parts of at most `most` as it takes, as even as they get."""
    n = -(-whole // most)
    return [whole // n + (i < whole % n) for i in range(n)]


def runs(found):
    arms = found["arms"].split()
    if found["what"] == "images":
        return [
            {"name": images.split(",")[0].replace(":", "-"), "images": images.split(","), "arms": arms, "cores": found["cores"], "memory": found["memory"], "limit": found["limit"]}
            for images in found["images"].split()
        ]
    # Every arm on one host, one after the other: runners have different CPUs, and a job can't choose.
    part = {a: found["controls"] / 100 if a.startswith(("kvm", "qemu")) else 1 for a in arms}
    if 1 not in part.values():
        part = dict.fromkeys(arms, 1)
    unit = "boots" if found["boots"] else "minutes"
    weight = sum(p * (BOOT_MINUTES["kvm" if a == "kvm" else "slow"] if found["boots"] else 1) for a, p in part.items())
    images, out = found["image"].split(), []
    if found["rounds"]:
        shape = {k: found[k] for k in ("cores", "memory", "rounds")}
        return [{"name": "host-1", "arms": arms, "image": images[0], **shape}]
    if found["tries"]:
        # As long as each may take for all of them to end within a job.
        most = 320 // (len(arms) * found["turns"])
        for n, much in enumerate(shares(found["tries"], found["each"]), 1):
            rest = {"most": most, "wait": found["wait"], "looks": found["looks"]}
            parts = []
            for turn, now in enumerate(shares(much, -(-much // found["turns"])), 1):
                # There and back: what a host is like later is every arm's.
                for a in arms if turn % 2 else arms[::-1]:
                    parts.append({"arm": a, "tries": now if a.startswith("kvm") else -(-now * found["slow"] // 100), "turn": turn, **rest})
            shape = {"cores": found["cores"], "memory": found["memory"], "stop": found["stop"], "crash": False}
            out.append({"name": f"host-{n}", "shard": n, "parts": parts, "image": images[(n - 1) % len(images)], **shape})
        return out
    for n, much in enumerate(shares(found[unit], max(int(found["shard"] / weight), 1)), 1):
        # Another arm first each time: a host's first hour isn't its last.
        first = (n - 1 + (n - 1) // len(images)) % len(arms)
        turn = arms[first:] + arms[:first]
        turns = found["turns"] if found["minutes"] else 1
        parts = [
            {"arm": a, unit: max(round(much * part[a] / turns), 1 if found["boots"] else 5)} | ({"turn": n} if turns > 1 else {})
            for n in range(1, turns + 1)
            for a in turn
        ]
        image = images[(n - 1) % len(images)]
        out.append({"name": f"host-{n}", "shard": n, "parts": parts, "image": image, "stop": found["stop"], "crash": n <= found["crash"], "cores": found["cores"], "memory": found["memory"]})
    return out


def plan():
    found = settings(os.environ["MESSAGE"])
    jobs = [{**run, "store": found["store"], "pressure": found["pressure"] == "on"} if "parts" in run else run for run in runs(found)]
    if len(jobs) > 256:
        sys.exit(f"{len(jobs)} jobs: GitHub starts 256 at most")
    with open(os.environ["GITHUB_OUTPUT"], "a") as out:
        out.write(f"settings={json.dumps(found)}\nruns={json.dumps(jobs)}\njobs={found['jobs']}\n")
    print(json.dumps({"settings": found, "runs": jobs}, indent=2))


def commands(run):
    if "images" in run:
        specs = [f"{image}:{run['cores']}x{run['memory']}" for image in run["images"]]
        env = {"ARMS": " ".join(run["arms"]), "BOOT_LIMIT": str(run["limit"])}
        return [["scripts/ci/x86-image-boots.sh", "bin/emu", "out", *specs]], env
    if "rounds" in run:
        args = [x for key in ("image", "cores", "memory", "rounds") for x in (f"--{key}", str(run[key]))]
        cost = [sys.executable, "-I", "scripts/ci/x86-soak-cost.py", "run", "--emu", "bin/emu", "--app", "bin/soak.apk"]
        return [[*cost, "--out", "out", "--arms", " ".join(run["arms"]), *args]], {}
    out = []
    for part in run["parts"]:
        much = next([f"--{unit}", str(part[unit])] for unit in ("minutes", "boots", "tries") if unit in part)
        much += ["--most", str(part["most"]), "--wait", str(part["wait"]), "--looks", str(part["looks"]), "--sleepers", "bin/sleepers"] if "most" in part else []
        shape, (cpus, mb, ref) = {k: str(run[k]) for k in ("image", "cores", "memory", "shard")}, ARM.fullmatch(part["arm"]).group("cpu", "mb", "ref")
        shape |= {"cores": cpus} if cpus else {}
        shape |= {"memory": mb} if mb else {}
        # On the translator, or where a job has none, on its first arm.
        soft = "soft" if any(p["arm"] == "soft" for p in run["parts"]) else run["parts"][0]["arm"]
        much += ["--crash"] if run.get("crash") and part["arm"] == soft else []
        much += ["--pressure"] if run.get("pressure") else []
        args = ["--arm", part["arm"], "--out", f"out/{part['arm'].replace('@', '-')}" + (f".{part['turn']}" if part.get("turn", 1) > 1 else ""), *much]
        args += ["--store", run.get("store", "on")]
        args += [x for key, value in shape.items() for x in (f"--{key}", value)]
        out.append([sys.executable, "-I", "scripts/ci/x86-soak.py", "--emu", f"bin/ref{ref}/emu" if ref else "bin/emu", "--app", "bin/soak.apk", *args])
    # Its own verdict is the job's: what `stop` counts.
    out.append(["bash", "-c", f'mkdir -p logs && ln -sfn ../out logs/logs-{run["name"]} && python3 -I scripts/ci/x86-soak-check.py soak --runs "[$RUN]" logs/* | tee -a "$GITHUB_STEP_SUMMARY"; exit "${{PIPESTATUS[0]}}"'])
    return out, {}


def failed_before(run):
    """How many jobs of this run have failed, or 0 where GitHub doesn't say."""
    of = f"repos/{os.environ['GITHUB_REPOSITORY']}/actions/runs/{os.environ['GITHUB_RUN_ID']}/jobs?per_page=100"
    names = '.jobs[] | select(.conclusion == "failure") | .name'
    got = subprocess.run(["gh", "api", "--paginate", of, "--jq", names], capture_output=True, text=True)
    if got.returncode:
        print(f"can't tell whether other jobs failed: {got.stderr.strip()[:200]}")
    return len([name for name in got.stdout.split() if name.startswith("host-")])


if __name__ == "__main__":
    match sys.argv[1:]:
        case ["plan"]:
            plan()
        case ["run"]:
            # What it starts deletes system images and AVDs, which on anybody's own machine aren't its own.
            if os.environ.get("GITHUB_ACTIONS") != "true":
                sys.exit("only on a runner")
            run = json.loads(os.environ["RUN"])
            if run.get("stop") and (failed := failed_before(run)) >= run["stop"]:
                print(f"{failed} jobs have failed: this one doesn't start")
                os.makedirs("out", exist_ok=True)
                with open("out/not-started", "w") as f:
                    f.write(f"{failed} jobs had failed\n")
                sys.exit(0)
            cmds, env = commands(run)
            codes = []
            for cmd in cmds:
                print(*(f"{k}={v}" for k, v in env.items()), *cmd, flush=True)
                codes.append(subprocess.run(cmd, env={**os.environ, **env}).returncode)
            sys.exit(max(map(abs, codes)))
        case _:
            sys.exit(__doc__)
