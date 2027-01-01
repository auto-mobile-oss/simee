#!/usr/bin/env bash
# scripts/ci-scope.py's `changes` on this tree: which ci.yml jobs a path reaches. Docs, other
# workflows and macOS-only files skip the `linux` job; a docs-only change runs no scoped job; a
# script that names its repository root (`$repo/target`) isn't an unresolved name (it was, and
# every pull request ran every job); a merge queue group is scoped by its own base and head. One
# scope pass over all the paths (about ten seconds).
set -euo pipefail
command -v python3 >/dev/null 2>&1 || {
  echo "test-ci-scope: skipped: python3 not installed"
  exit 0
}
here="$(cd "$(dirname "$0")" && pwd)"
SIMEE_CI_SCOPE="$here/ci-scope.py" python3 -I -B - <<'PY'
import importlib.util, os, re, subprocess, sys
spec = importlib.util.spec_from_file_location("ci_scope", os.environ["SIMEE_CI_SCOPE"])
cs = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cs)
fails = []

def expect(what, ok):
    if not ok:
        fails.append(what)

# Only the script's own directory counts as `here`; a variable for the repository root doesn't.
here_vars = lambda text: cs.HERE.findall(text)
expect("here= is the script's directory", here_vars('  here="$(cd "$(dirname "$0")" && pwd)"\n') == ["here"])
expect("here= with ${0}", here_vars('here=$(cd "$(dirname "${0}")" && pwd)\n') == ["here"])
expect("repo= steps out of it", here_vars('repo=$(cd "$(dirname "$0")/.." && pwd)\n') == [])

# (path, jobs it needs); every other job must be false. Paths exist in this tree.
cases = [
    ("docs/roadmap-android.md", set()),
    ("AGENTS.md", set()),
    ("docs/mcp.md", {"lint", "mac", "linux"}),  # sim-mcp's tests read its tool table
    (".github/workflows/windows.yml", set()),
    (".github/workflows/cache-prune.yml", set()),
    (".github/workflows/ci.yml", set(cs.JOBS)),
    ("Cargo.lock", {"lint", "mac", "emu", "streaming", "kvm", "arm64", "linux", "desktop_mac", "streaming_mac"}),
    ("desktop/src/main.rs", {"desktop", "desktop_mac"}),
    # The CLI test that checks every `simee ...` command in shipped text reads desktop/src at run
    # time (#3951): a file that names one runs `linux` (#3945's empty_state.rs), one that doesn't doesn't.
    ("docs/android.md", {"linux"}),  # apps/emu's tests read it at run time
    ("docs/recording-format.md", {"linux"}),  # and hold its tables to the types
    ("ondevice/test/fixtures/prototype-bundle/corpus.json", {"linux", "ondevice"}),  # sim-prototype's tests
    # ondevice/ links to both (#4056).
    ("crates/sim-prototype/contract/prototype-spec-contract.json", {"lint", "mac", "desktop", "desktop_mac", "streaming", "streaming_mac", "arm64", "linux", "ondevice"}),
    ("crates/sim-prototype/testdata/prototype-spec/corpus.json", {"lint", "mac", "desktop", "desktop_mac", "streaming", "streaming_mac", "arm64", "linux", "ondevice"}),
    # Read through `format!("{}/../../ondevice/..", env!("CARGO_MANIFEST_DIR"))` (#4008), a placeholder counting its directory.
    ("ondevice/test/fixtures/ime-commit-contract.json", {"linux", "ondevice"}),
    ("ondevice/test/fixtures/pinch-golden-vectors.json", {"linux", "ondevice"}),
    ("ondevice/test/fixtures/pinch-path-golden-vectors.json", {"linux", "ondevice"}),
    ("ondevice/test/fixtures/shareSheet/android11-chooser-observe.json", {"linux", "ondevice"}),
    ("ondevice/android/auto-mobile-sdk/src/debug/kotlin/dev/jasonpearson/automobile/sdk/DebugInspectorAccess.kt", {"ondevice"}),  # source alone: no `linux` (#4008)
    ("desktop/src/a11y_audit.rs", {"desktop", "desktop_mac"}),
    ("desktop/src/empty_state.rs", {"desktop", "desktop_mac", "linux"}),  # no `linux`: the gate skips clippy and the tests for it
    ("player/core-web/src/lib.rs", set()),  # player.yml builds it
    ("player/js/src/index.ts", set()),
    ("player/Cargo.lock", {"desktop", "desktop_mac"}),  # what the scene's own steps, beside the desktop's, build with
    ("player/.config/nextest.toml", {"desktop", "desktop_mac"}),
    ("player/Cargo.toml", {"desktop", "desktop_mac"}),  # what player/scene inherits
    ("player/scene/src/lib.rs", {"desktop", "desktop_mac"}),  # the scene the desktop draws
    ("player/scene/src/gpu/compositor.rs", {"desktop", "desktop_mac"}),
    ("player/scene/Cargo.toml", {"desktop", "desktop_mac"}),
    ("player/scene-web/src/lib.rs", set()),
    ("website/src/main.rs", set()),  # nor `lint` or `linux`: a separate workspace
    ("desktop/Cargo.lock", {"desktop", "desktop_mac"}),
    ("desktop/.config/nextest.toml", {"desktop", "desktop_mac"}),
    (".config/nextest.toml", {"lint", "mac", "streaming", "streaming_mac", "linux"}),
    # The Mac's WHEP run reads the streaming crates, the modules the tests name (`sim_api::video`,
    # `sim_mcp::http`, `sim_core::stream`) and MediaMTX's config; the Linux `mediamtx` job (`streaming`)
    # reads the whole closure: a change to a crate's other files skips the Mac's run.
    ("crates/sim-encode/src/lib.rs", {"lint", "mac", "desktop", "streaming", "streaming_mac", "arm64", "linux"}),
    ("crates/sim-rtc/src/lib.rs", {"lint", "mac", "desktop", "streaming", "streaming_mac", "arm64", "linux"}),
    ("crates/sim-whep-tests/src/lib.rs", {"lint", "streaming", "streaming_mac", "linux"}),  # nothing builds on it (#4348)
    ("crates/sim-android/src/synthetic_display.rs", {"lint", "mac", "desktop", "streaming", "streaming_mac", "arm64", "linux"}),
    ("crates/sim-api/src/video.rs", {"lint", "mac", "desktop", "streaming", "streaming_mac", "arm64", "linux"}),
    ("crates/sim-mcp/src/http.rs", {"lint", "mac", "streaming", "streaming_mac", "arm64", "linux"}),
    ("crates/sim-core/src/stream.rs", {"lint", "mac", "emu", "desktop", "streaming", "streaming_mac", "arm64", "linux"}),
    ("crates/sim-api/src/methods.rs", {"lint", "mac", "desktop", "streaming", "arm64", "linux"}),
    ("crates/sim-mcp/src/tools.rs", {"lint", "mac", "streaming", "arm64", "linux"}),
    ("crates/sim-core/src/gesture.rs", {"lint", "mac", "emu", "desktop", "streaming", "arm64", "linux"}),
    # The MediaMTX step of `lint-test` runs for `lint` or `streaming_mac`: a script that reaches
    # `streaming_mac` without `lint` would run the WHEP tests with no MEDIAMTX_BIN.
    # Spelled in two parts: naming a script here would make it one CI runs.
    ("scripts/mediamtx" + ".sh", {"streaming", "streaming_mac"}),
    ("tests/mediamtx/mediamtx.yml", {"lint", "mac", "streaming", "streaming_mac", "arm64", "linux"}),
    ("ondevice/MAP.md", {"ondevice"}),
    # host_app's end-to-end tests (#4487) and the Playground they start.
    ("ondevice/android/playground/app/BUILD.bazel", {"ondevice", "host_app"}),
    ("scripts/ci/host-app.sh", {"host_app"}),
    # The network shaper host_app loads, compiled by a run and by no build (#6177).
    ("crates/sim-netshape/native/netshape_host.c", {"lint", "mac", "desktop", "desktop_mac", "streaming", "streaming_mac", "arm64", "linux", "host_app"}),
    ("apps/simee/tests/e2e_host_app.rs", {"lint", "mac", "arm64", "linux", "host_app"}),
    ("crates/sim-coresim/src/axwatch.rs", {"lint", "mac", "desktop", "desktop_mac", "streaming", "streaming_mac"}),  # macOS-only: no linux
    ("crates/sim-coresim/src/lib.rs", {"lint", "mac", "desktop", "desktop_mac", "streaming", "linux"}),  # its own #![cfg]
    ("crates/emu-kvm/src/kvm.rs", {"kvm", "arm64", "linux"}),
    ("crates/emu-kvm/src/lib.rs", {"lint", "mac", "emu", "kvm", "arm64", "linux"}),  # its slot table builds everywhere
    # `mac` is `lint` narrowed to what can differ on the Mac: a file with no cfg that differs, in a
    # crate no kept-whole crate depends on, is linted by the cross-clippy and tested on Linux.
    ("xtask/src/lib.rs", {"lint", "linux"}),
    ("crates/emu-fdt/src/lib.rs", {"lint", "emu", "arm64", "linux"}),
    ("crates/emu-vmm/src/acpi.rs", {"lint", "emu", "arm64", "linux"}),
    ("crates/emu-vmm/src/display.rs", {"lint", "emu", "arm64", "linux"}),
    ("crates/emu-vmm/src/graphics.rs", {"lint", "mac", "emu", "arm64", "linux"}),  # a cfg that differs
    ("crates/emu-vmm/Cargo.toml", {"lint", "mac", "emu", "arm64", "linux"}),
    # `sim-api` links it (`prototype`, #3330): the crates that depend on `sim-api` build and test it.
    ("crates/sim-prototype/src/lib.rs", {"lint", "mac", "desktop", "streaming", "arm64", "linux"}),
    ("scripts/ci/apt-install.sh", {"lint", "mac", "desktop", "desktop_mac", "emu", "kvm", "arm64", "linux"}),
    # No CI job runs it. Spelled in two parts: a script ci.yml runs (this one) that names another
    # makes that one a script CI runs too.
    ("scripts/parity" + ".sh", set()),
    # tear/ is built by no pull request job (#4064): `checks` runs its fmt and lockfile checks.
    ("tear/src/main.rs", set()),
    ("tear/Cargo.lock", set()),
]
for p, _ in cases:
    expect("%s exists" % p, os.path.lexists(os.path.join(cs.ROOT, p)))
need = cs.scopes([p for p, _ in cases])
unresolved = [u for u in need["lint"] if u.startswith("(unresolved")]
expect("no unresolved names: %s" % unresolved[:3], not unresolved)
for p, want in cases:
    got = {k for k in cs.JOBS if p in need[k]}
    expect("%s: want %s, got %s" % (p, sorted(want), sorted(got)), got == want)
# The change each Actions event spans (`range`): a pull request's merge commit against its first
# parent, a merge queue group's own base and head (several pull requests can be queued ahead of
# it), and everything for any other event or a payload without both SHAs.
base, head = "a" * 40, "b" * 40
expect("pull_request: the merge commit's first parent", cs.event_range("pull_request", None) == ("HEAD^1", "HEAD"))
expect("merge_group: the group's base and head",
       cs.event_range("merge_group", {"merge_group": {"base_sha": base, "head_sha": head}}) == (base, head))
expect("merge_group without a head: everything", cs.event_range("merge_group", {"merge_group": {"base_sha": base}}) is None)
expect("merge_group with no payload: everything", cs.event_range("merge_group", None) is None)
expect("merge_group with a ref, not a SHA: everything",
       cs.event_range("merge_group", {"merge_group": {"base_sha": "main", "head_sha": head}}) is None)
for ev in ("push", "schedule", "workflow_dispatch", ""):
    expect("%s: everything" % (ev or "no event"), cs.event_range(ev, None) is None)

# ci.yml scopes by job block (ci_yml_scopes): the head tree against a base tree.
import tempfile
def ci_edit(edit):
    """The scopes for ci.yml with `edit` applied to the head, or None for all of them."""
    text = open(os.path.join(cs.ROOT, cs.CI_YML), encoding="utf-8").read()
    new = edit(text)
    expect("the ci.yml edit changed something", new != text)
    with tempfile.TemporaryDirectory() as head, tempfile.TemporaryDirectory() as base:
        for d, t in ((head, new), (base, text)):
            os.makedirs(os.path.join(d, ".github/workflows"))
            with open(os.path.join(d, cs.CI_YML), "w", encoding="utf-8") as f:
                f.write(t)
        return cs.ci_yml_scopes([head, base])

def in_block(name, old, new):
    def edit(text):
        blocks = cs.ci_blocks(text)
        expect("block %s has %r" % (name, old), old in blocks[name])
        return text.replace(blocks[name], blocks[name].replace(old, new, 1), 1)
    return edit

expect("no base tree: everything", cs.ci_yml_scopes([cs.ROOT]) is None)
got = ci_edit(in_block("linux", "runs-on:", "# edited\n    runs-on:"))
expect("a Linux-job edit sets only linux, got %s" % got, got == {"linux"})
got = ci_edit(in_block("kvm-arm64-smoke", "runs-on:", "# edited\n    runs-on:"))
expect("a kvm-arm64-smoke edit sets only arm64, got %s" % got, got == {"arm64"})
expect("a lint-test edit: everything", ci_edit(in_block("lint-test", "runs-on:", "# edited\n    runs-on:")) is None)
expect("a mac-route edit: everything", ci_edit(in_block("mac-route", "runs-on:", "# edited\n    runs-on:")) is None)
expect("a runner-scope edit: everything", ci_edit(in_block("runner-scope", "runs-on:", "# edited\n    runs-on:")) is None)
expect("a ci-ok edit: everything", ci_edit(in_block("ci-ok", "runs-on:", "# edited\n    runs-on:")) is None)
expect("a workflow-level env edit: everything", ci_edit(lambda t: t.replace("RUST_BACKTRACE: short", "RUST_BACKTRACE: full", 1)) is None)
expect("a YAML anchor in a Linux job: everything",
       ci_edit(in_block("linux", "runs-on:", "# &shared\n    runs-on:")) is None)

# The Mac's job reads the narrow scopes for its desktop and WHEP steps, never the wide ones (the
# Linux jobs' `desktop` and `streaming`): a step switched back would run on every desktop change.
mac_job = cs.ci_blocks(open(os.path.join(cs.ROOT, cs.CI_YML), encoding="utf-8").read())["lint-test"]
for wide in ("desktop", "streaming"):
    expect("lint-test reads %s_mac, not %s" % (wide, wide), "outputs.%s ==" % wide not in mac_job and "outputs.%s_mac ==" % wide in mac_job)

# Every step the WHEP tests need is gated on a scope the WHEP step implies: the MediaMTX fetch
# (MEDIAMTX_BIN) must run when `streaming_mac` does, whatever `lint` says.
fetch = mac_job.split("- name: MediaMTX", 1)[1].split("run:", 1)[0]
expect("the MediaMTX step runs for streaming_mac", "outputs.streaming_mac == 'true'" in fetch)

# `lint-test` starts on `mac` (not `lint`) or a narrow Mac scope, and `ci-ok`'s plan wants
# it exactly when those same four scopes say a macOS job was needed.
ci_text = open(os.path.join(cs.ROOT, cs.CI_YML), encoding="utf-8").read()
run_if = next(l for l in mac_job.splitlines() if l.strip().startswith("if:"))
scopes_of = lambda t: sorted(set(re.findall(r"needs\.runner-scope\.outputs\.(\w+)", t)))
# A push to main never starts it here: post-merge-mac.yml runs it (#4289), scoped by push-mac-scope.sh.
expect("lint-test starts on mac, desktop_mac, streaming_mac or ondevice (and pr_mac, #4220), never on a push: %s" % run_if,
       scopes_of(run_if) == ["desktop_mac", "mac", "ondevice", "pr_mac", "streaming_mac"] and "github.event_name != 'push'" in run_if)
# ci-ok wants lint-test for the same scopes through the plan (scripts/ci/ci-plan.sh, tested by scripts/ci/test-ci-plan.sh).
# The wasm check (#3918) runs for a change that reaches simee-core, simee-body or simee-recording, and gates ci-ok.
wasm_job = cs.ci_blocks(ci_text)["wasm"]
# The rule is in scripts/ci/job-scope.sh (tested by scripts/ci/test-job-scope.sh): wasm's first step runs it.
expect("wasm decides in its first step, by job-scope.sh", "job-scope.sh wasm" in wasm_job)
js = open(os.path.join(cs.ROOT, "scripts/ci/job-scope.sh"), encoding="utf-8").read()
expect("wasm runs when the change reaches simee-core, simee-body or simee-recording", all(t in js for t in ("reaches simee-core", "reaches simee-body", "reaches simee-recording", '$tests == all')))
expect("wasm checks the website's target", "cargo check --locked -p simee-core -p simee-body -p simee-recording --target wasm32-unknown-unknown" in wasm_job)
expect("ci-ok waits for wasm", " wasm," in next(l for l in cs.ci_blocks(ci_text)["ci-ok"].splitlines() if l.strip().startswith("needs:")))
expect("ci-ok judges the jobs against runner-scope's plan", "ci-verdict" in cs.ci_blocks(ci_text)["ci-ok"] and "outputs.plan" in cs.ci_blocks(ci_text)["ci-ok"])

# `mac-filter`: the nextest filterset that keeps, on a pull request's macOS run, the tests that can
# behave differently there. Over a synthetic workspace: one crate with a macOS-only module, one
# with a module declared once per platform (sim-api's `ios` / `ios_unavailable`), a cfg-neutral
# crate, and an integration test with a cfg of its own.
def write(root, rel, text):
    path = os.path.join(root, rel)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        f.write(text)

MAC_CFG = '#[cfg(target_os = "macos")]'
NOT_MAC_CFG = '#[cfg(not(target_os = "macos"))]'
with tempfile.TemporaryDirectory() as root:
    write(root, "Cargo.toml", '[workspace]\nmembers = ["crates/*"]\n')
    def crate(name, lib, files=None, tests=None):
        write(root, "crates/%s/Cargo.toml" % name, '[package]\nname = "%s"\n' % name)
        write(root, "crates/%s/src/lib.rs" % name, lib)
        for rel, text in (files or {}).items():
            write(root, "crates/%s/src/%s" % (name, rel), text)
        for rel, text in (tests or {}).items():
            write(root, "crates/%s/tests/%s" % (name, rel), text)
    # A macOS-only module and a cfg-neutral one: only the first one's tests are kept.
    crate("mixed", "mod plat;\nmod neutral;\nmod nested;\n",
          {"plat.rs": '#![cfg(target_os = "macos")]\n#[test] fn t() {}\n',
           "neutral.rs": "#[test] fn t() {}\n",
           "nested.rs": "mod tests;\n", "nested/tests.rs": '#[test] fn t() { if cfg!(target_os = "macos") {} }\n'})
    # sim-api's shape: `ios` is one module on macOS and another elsewhere, and a cfg-neutral
    # module's tests call through it.
    crate("dispatch", 'mod methods;\n%s\nmod ios;\n%s\n#[path = "ios_unavailable.rs"]\nmod ios;\n' % (MAC_CFG, NOT_MAC_CFG),
          {"methods.rs": "#[test] fn calls_ios() {}\n", "ios.rs": "#[test] fn t() {}\n",
           "ios_unavailable.rs": "#[test] fn t() {}\n"})
    crate("plain", "mod a;\n", {"a.rs": "#[test] fn t() {}\n"},
          {"cfg_free.rs": "#[test] fn t() {}\n", "differs.rs": MAC_CFG + "\n#[test] fn t() {}\n",
           "dir/main.rs": MAC_CFG + "\nfn x() {}\n"})
    crate("simee-coresim", '#![cfg(target_os = "macos")]\nmod a;\n', {"a.rs": "#[test] fn t() {}\n"})
    def mf(names):
        return cs.at_root(root, lambda: cs.mac_filter(cs.workspace(), names))
    filt, why = mf(["mixed"])
    expect("mac-filter: a macOS-only module's tests are kept: %s" % filt, "plat" in filt and "nested::tests" in filt)
    expect("mac-filter: a cfg-neutral module's tests are not: %s" % filt, "neutral" not in filt)
    filt, why = mf(["dispatch"])
    expect("mac-filter: a module declared once per platform keeps the whole crate: %s" % filt,
           filt == "package(=dispatch)" and "once per platform" in why["dispatch"])
    filt, why = mf(["plain"])
    expect("mac-filter: an integration test with a cfg of its own is kept whole, the others are not: %s" % filt,
           "binary_id(=plain::differs)" in filt and "binary_id(=plain::dir)" in filt and "cfg_free" not in filt and "plain::a" not in filt)
    filt, why = mf(["simee-coresim"])
    expect("mac-filter: a macOS-only crate is kept whole: %s" % filt, filt == "package(=simee-coresim)")
    filt, why = mf(["mixed", "plain"])
    expect("mac-filter: the filter unions the crates: %s" % filt, filt.count(" | ") == 2)
    # A crate listed only because it depends on one with macOS code keeps every test.
    write(root, "crates/mixed/Cargo.toml", '[package]\nname = "mixed"\n[target.\'cfg(target_os = "macos")\'.dependencies]\nx = "1"\n')
    crate("downstream", "mod a;\n", {"a.rs": "#[test] fn t() {}\n"})
    filt, why = mf(["downstream"])
    expect("mac-filter: a crate with no macOS code of its own keeps every test: %s" % filt, filt == "package(=downstream)")
    filt, _ = cs.at_root(root, lambda: cs.mac_filter(cs.workspace(), []))
    expect("mac-filter: no crates, no tests: %s" % filt, filt == "none()")

# windows-desktop-smoke.yml's push paths hold every crate the desktop builds, and no crate that is gone.
smoke_crates = cs.at_root(cs.ROOT, cs.workspace)
smoke_local = cs.desktop_deps(smoke_crates)
smoke = cs.read(cs.DESKTOP_SMOKE)
line = '      - "crates/sim-core/**"\n'
expect("desktop smoke: the paths are complete", cs.desktop_smoke_errors(smoke_crates, smoke_local, smoke) == [])
expect("desktop smoke: a missing crate is named", smoke.count(line) == 1 and
       ["crates/sim-core;" in e for e in cs.desktop_smoke_errors(smoke_crates, smoke_local, smoke.replace(line, ""))] == [True])
expect("desktop smoke: a crate that is gone is named",
       ["crates/gone," in e for e in cs.desktop_smoke_errors(smoke_crates, smoke_local, smoke.replace(line, line + line.replace("sim-core", "gone")))] == [True])

for path in ("player/Cargo.toml", "player/scene/**"):
    expect("desktop smoke: the 3D scene's %s is named" % path, [("add %s to" % path) in e for e in cs.desktop_smoke_errors(
        smoke_crates, smoke_local, smoke.replace('      - "%s"\n' % path, ""))] == [True])
with tempfile.TemporaryDirectory() as root:
    # What the desktop builds only through the 3D scene of the player's workspace counts.
    write(root, "Cargo.toml", '[workspace]\nmembers = ["crates/*"]\n')
    for name in ("app", "drawn", "below", "web"):
        write(root, "crates/%s/Cargo.toml" % name, '[package]\nname = "simee-%s"\n' % name)
        write(root, "crates/%s/src/lib.rs" % name, "")
    write(root, "crates/drawn/Cargo.toml", '[package]\nname = "simee-drawn"\n[dependencies]\nsimee-below = { path = "../below" }\n')
    write(root, "player/Cargo.toml", '[workspace]\nmembers = ["scene"]\n[workspace.dependencies]\ndrawn = { package = "simee-drawn", path = "../crates/drawn" }\n'
          'web = { package = "simee-web", path = "../crates/web" }\n')
    write(root, "player/scene/Cargo.toml", '[package]\nname = "simee-scene"\n[dependencies]\ndrawn.workspace = true\n')
    desktop = '[package]\nname = "desktop"\n[dependencies]\nsimee-app = { path = "../crates/app" }\n'
    write(root, "desktop/Cargo.toml", desktop)
    got = cs.at_root(root, lambda: cs.desktop_deps(cs.workspace()))
    expect("desktop: without the scene, its own crates: %s" % sorted(got), got == {"simee-app"})
    write(root, "desktop/Cargo.toml", desktop + 'simee-scene = { path = "../player/scene", features = ["compose"] }\n')
    got = cs.at_root(root, lambda: cs.desktop_deps(cs.workspace()))
    expect("desktop: the scene's crates count: %s" % sorted(got), got == {"simee-app", "simee-drawn", "simee-below"})

# player.yml's push paths hold every crate the web player builds, whichever of its manifests names it.
player_yml = cs.read(cs.PLAYER_YML)
def player_errors(text):
    return cs.push_path_errors(cs.PLAYER_YML, "the web player", smoke_crates, cs.player_deps(smoke_crates), text)
expect("player: the paths are complete", player_errors(player_yml) == [])
expect("player: a missing crate is named",
       ["crates/sim-body;" in e for e in player_errors(player_yml.replace('      - "crates/sim-body/**"\n', ""))] == [True])
expect("player: a change to how CI builds it runs it, on a pull request too",
       all(player_yml.count('      - "%s"\n' % p) == 2 for p in (".github/actions/rust-toolchain/**", ".cargo/config.toml")))
with tempfile.TemporaryDirectory() as root:
    write(root, "Cargo.toml", '[workspace]\nmembers = ["crates/*"]\n')
    for name in ("one", "two", "three", "four", "below", "unused"):
        write(root, "crates/%s/Cargo.toml" % name, '[package]\nname = "simee-%s"\n' % name)
        write(root, "crates/%s/src/lib.rs" % name, "")
    write(root, "crates/two/Cargo.toml", '[package]\nname = "simee-two"\n[dependencies]\nsimee-below = { path = "../below" }\n')
    write(root, "player/Cargo.toml", '[workspace]\nmembers = ["web"]\n[workspace.dependencies]\none = { package = "simee-one", path = "../crates/one" }\n')
    write(root, "player/web/Cargo.toml", '[package]\nname = "web"\n[dependencies]\none.workspace = true\ntwo = { package = "simee-two", path = "../../crates/two" }\n'
          "[target.'cfg(not(target_family = \"wasm\"))'.dependencies]\nthree = { package = \"simee-three\", path = \"../../crates/three\" }\n"
          '[dev-dependencies.simee-four]\npath = "../../crates/four"\n')
    got = cs.at_root(root, lambda: cs.player_deps(cs.workspace()))
    expect("player: its crates' own manifests count: %s" % sorted(got), got == {"simee-" + n for n in ("one", "two", "three", "four", "below")})

# `mac`: `lint` narrowed to what the Mac can tell apart from Linux. Over a synthetic workspace: `base`
# is depended on by `dispatch` (a module declared once per platform, so the Mac keeps all its
# tests); `leaf` and `other` have no kept-whole dependent.
with tempfile.TemporaryDirectory() as root:
    write(root, "Cargo.toml", '[workspace]\nmembers = ["crates/*"]\n')
    write(root, "desktop/Cargo.toml", '[package]\nname = "desktop"\n')
    write(root, ".config/macos-tests.txt", "dispatch  # a module per platform\nleaf  # has a cfg\n")
    def mcrate(name, lib, files=None, deps=""):
        write(root, "crates/%s/Cargo.toml" % name, '[package]\nname = "%s"\n[dependencies]\n%s' % (name, deps))
        write(root, "crates/%s/src/lib.rs" % name, lib)
        for rel, text in (files or {}).items():
            write(root, "crates/%s/%s" % (name, rel), text)
    mcrate("base", "mod a;\n", {"src/a.rs": "pub fn f() {}\n"})
    mcrate("dispatch", 'mod ios;\n%s\nmod ios;\n%s\n#[path = "ios_unavailable.rs"]\nmod ios;\n' % (MAC_CFG, NOT_MAC_CFG),
           {"src/ios.rs": "", "src/ios_unavailable.rs": ""}, 'base = { path = "../base" }\n')
    mcrate("leaf", "mod neutral;\nmod plat;\n", {"src/neutral.rs": "pub fn f() {}\n", "src/plat.rs": '#![cfg(target_os = "macos")]\n',
           "build.rs": "fn main() {}\n", "data.json": "{}\n"})
    mcrate("other", "mod a;\n", {"src/a.rs": "pub fn f() {}\n"})
    def mac_of(*paths):
        need, _ = cs.at_root(root, cs.tree_scopes, list(paths))
        return {k: bool(need[k]) for k in ("lint", "mac")}
    both = {"lint": True, "mac": True}
    expect("mac: a neutral file with no kept-whole dependent skips the Mac",
           mac_of("crates/other/src/a.rs") == {"lint": True, "mac": False})
    expect("mac: a neutral file of a crate the Mac keeps whole's dependency reaches it",
           mac_of("crates/base/src/a.rs") == both)
    expect("mac: a neutral file of a listed crate with a differing module of its own skips it",
           mac_of("crates/leaf/src/neutral.rs") == {"lint": True, "mac": False})
    expect("mac: a file Linux doesn't compile reaches it", mac_of("crates/leaf/src/plat.rs") == both)
    expect("mac: a build script reaches it", mac_of("crates/leaf/build.rs") == both)
    expect("mac: a Cargo.toml reaches it", mac_of("crates/other/Cargo.toml") == both)
    expect("mac: a non-Rust file of a crate reaches it", mac_of("crates/other/Cargo.toml", "crates/leaf/data.json")["mac"])
    expect("mac: a path no tree has reaches it", cs.scopes(["crates/other/src/gone.rs"], [root])["mac"] == ["crates/other/src/gone.rs"])

# On this tree: sim-api's `ios::tests` (the one macOS-only failure the filter has to keep) and the
# dispatcher tests that reach `ios.rs` instead of `ios_unavailable.rs` are in the filter; the crates
# whose tests no macOS cfg reaches are not.
real, why = cs.mac_filter(cs.workspace(), ["simee-api", "simee-body", "simee-coresim", "simee-emu-hvf", "simee-audio", "simee-emu-gfxstream"])
for n in ("simee-api", "simee-coresim", "simee-emu-hvf", "simee-audio", "simee-emu-gfxstream"):
    expect("mac-filter: %s runs every test: %s" % (n, why[n]), "package(=%s)" % n in real)
# A change only in sim-mcp or only in sim-recording reaches no macOS code of its own: its crate (in the
# tests set through a dependency) keeps every test, so the macOS run is never empty.
for n in ("simee-mcp", "simee-recording", "simee-body", "simee-bundle"):
    f, w = cs.mac_filter(cs.workspace(), [n])
    expect("mac-filter: %s alone selects all its tests: %s" % (n, f), f == "package(=%s)" % n)
expect("mac-filter: the tool's own output parses", real == cs.mac_filter(cs.workspace(), sorted(["simee-api", "simee-body", "simee-coresim", "simee-emu-hvf", "simee-audio", "simee-emu-gfxstream"]))[0])

# The Rust scanner's comment stripper (it read every file a character at a time, most of the scope
# pass's time): comments blank to spaces with their newlines kept, strings and raw strings stay,
# `'a` lifetimes and char literals don't open a string, and an identifier ending in r isn't a raw string.
src = 'let a = "x // y"; // c\nlet b = r#"p /* q */"#; /* m /* n */ o */ x\nfor"z";\nlet c = \'"\'; let d: &\'a str; // e'
want = 'let a = "x // y";     \nlet b = r#"p /* q */"#;                   x\nfor"z";\nlet c = \'"\'; let d: &\'a str;     '
expect("strip_comments: %r" % cs.strip_comments(src), cs.strip_comments(src) == want)
expect("strip_comments keeps every offset", len(cs.strip_comments(src)) == len(src))
expect("strip_comments: an open comment runs to the end", cs.strip_comments("a /* b\nc") == "a     \n ")

# `--base <rev>` unpacks a tree with symlinks (the crates' LICENSE links): some Python releases'
# tar `data` filter refuse them and the run scoped everything.
with tempfile.TemporaryDirectory() as dest:
    tree = cs.extract("HEAD", dest)
    expect("extract: the tree at HEAD unpacks", os.path.isfile(os.path.join(tree, "Cargo.toml")))

# The `tests_linux=` line scripts/check.sh and `cargo xtask check` narrow a Linux host's tests step by
# (a Mac reads `tests=`; xtask's `Scope::parse`, `lanes::narrow_tests`): a crate list narrows; `all`, or an
# empty list while `linux` is open, runs the whole workspace; a closed `linux` runs no tests step.
# `tests=` follows a change only when it reaches `lint`, so a Linux-only crate (emu-kvm, sim-camera's
# v4l2.rs) beside another crate's change would drop out of it: `tests_linux=` says `all` then.
# (paths, linux=, tests_linux=); a trailing "+" lists crates that must be there (dependents come and go).
tests_rows = [
    (["docs/build.md"], False, []),
    (["crates/emu-kvm/src/kvm.rs"], True, ["all"]),
    (["crates/emu-whpx/src/lib.rs"], True, ["all"]),
    (["crates/sim-winpipe/src/lib.rs"], True, ["all"]),
    (["scripts/check.sh"], True, ["all"]),
    ([".config/nextest.toml"], True, ["all"]),
    (["Cargo.lock"], True, ["all"]),
    (["xtask/src/lib.rs"], True, ["xtask"]),
    (["crates/sim-prototype/src/contract.rs"], True, ["simee-prototype", "+"]),
    # A Linux-only change paired with another crate's: the pair must not select a short list.
    (["crates/emu-kvm/src/kvm.rs", "crates/sim-prototype/src/contract.rs"], True, ["all"]),
    (["crates/sim-camera/src/v4l2.rs", "crates/sim-prototype/src/contract.rs"], True, ["all"]),
]
for paths, linux, want in tests_rows:
    for p in paths:
        expect("%s exists" % p, os.path.lexists(os.path.join(cs.ROOT, p)))
    got = cs.scopes(paths)
    seen = [cs.ALL] if cs.ALL in got[cs.TESTS_LINUX] else sorted(set(got[cs.TESTS_LINUX]))  # `all` wins, as printed
    ok = set(want[:-1]) <= set(seen) and cs.ALL not in seen if want[-1:] == ["+"] else seen == want
    expect("tests_linux= for %s: %r, want %r" % (paths, got[cs.TESTS_LINUX], want), ok)
    expect("linux= for %s is %s" % (paths, linux), bool(got["linux"]) == linux)
# The pair that `tests=` alone under-tests on Linux: it lists neither emu-kvm's nor sim-camera's crates.
pair = cs.scopes(["crates/emu-kvm/src/kvm.rs", "crates/sim-prototype/src/contract.rs"])
expect("tests= is the short list for emu-kvm + sim-prototype (the Mac's): %r" % pair[cs.TESTS], cs.ALL not in pair[cs.TESTS])
core = cs.scopes(["crates/sim-core/src/lib.rs"])[cs.TESTS_LINUX]
expect("a sim-core change reaches its dependents (about two dozen), not all: %d" % len(core), cs.ALL not in core and 10 < len(set(core)) < len(cs.workspace()))
out = subprocess.run(["python3", "-I", os.environ["SIMEE_CI_SCOPE"], "changes", "--all"], input="", capture_output=True, text=True).stdout
expect("changes prints tests_linux=: %r" % out[-80:], re.search(r"^tests_linux=all$", out, re.M) is not None)

# gated_spans, includes and Crate.deps keep what they computed: a changed text, target, override,
# `[workspace.dependencies]` rename or dependency table must never get an earlier answer, and no
# caller can edit a kept answer.
gate = '#[cfg(target_os = "macos")]\nmod a { fn f() {} }\n#[cfg(test)]\nmod t { }\n'
mac_spans, linux_spans = cs.gated_spans(gate, cs.MAC), cs.gated_spans(gate, cs.LINUX)
expect("gated_spans: macOS gates off nothing, Linux the macOS module: %r %r" % (mac_spans, linux_spans), len(mac_spans) == 0 and len(linux_spans) == 1)
expect("gated_spans: `test` is open without an override, off with one", len(cs.gated_spans(gate, cs.LINUX)) == 1 and len(cs.gated_spans(gate, cs.LINUX, {"test": False})) == 2)
moved = dict(cs.MAC)
expect("gated_spans: macOS env", len(cs.gated_spans(gate, moved)) == 0)
moved["target_os"] = "linux"  # the same dict object, other contents
expect("gated_spans: an env edited in place is a new key", len(cs.gated_spans(gate, moved)) == 1)
expect("gated_spans: another text gets its own spans", len(cs.gated_spans("#[cfg(windows)]\nmod w { }\n", cs.LINUX)) == 1 and len(cs.gated_spans("mod w { }\n", cs.LINUX)) == 0)
expect("gated_spans: the kept answer is immutable", isinstance(linux_spans, tuple) and all(isinstance(x, tuple) for x in linux_spans))

def write(root, rel, text):
    os.makedirs(os.path.dirname(os.path.join(root, rel)), exist_ok=True)
    with open(os.path.join(root, rel), "w") as fh:
        fh.write(text)

with tempfile.TemporaryDirectory() as tmp:
    root_toml = lambda pkg: '[workspace]\nmembers = ["c"]\n[workspace.dependencies]\nfoo = { package = "%s" }\n' % pkg
    write(tmp, "Cargo.toml", root_toml("one"))
    write(tmp, "c/Cargo.toml", '[package]\nname = "c"\n[dependencies]\nfoo.workspace = true\n[dev-dependencies]\nd = "1"\n')
    write(tmp, "c/src/lib.rs", 'const A: &str = include_str!("a.txt");\n#[cfg(target_os = "macos")]\nconst B: &str = include_str!("b.txt");\n')
    def read_back():
        crate = cs.workspace()["c"]
        return crate, crate.deps(), crate.deps(dev=True), cs.includes("c/src/lib.rs", cs.LINUX), cs.includes("c/src/lib.rs", cs.MAC)
    crate, deps, dev, lin, mac = cs.at_root(tmp, read_back)
    expect("deps: a workspace rename resolves: %r" % (deps,), deps == (("one", None),))
    expect("deps: dev adds the dev section: %r" % (dev,), dev == (("one", None), ("d", None)))
    expect("includes: macOS reads both files, Linux the first: %r %r" % (mac, lin), [p for p, _ in lin] == ["c/src/a.txt"] and [p for p, _ in mac] == ["c/src/a.txt", "c/src/b.txt"])
    expect("deps and includes: kept answers are immutable", all(isinstance(v, tuple) for v in (deps, dev, lin, mac)))
    # The same tree path, rewritten: a new rename, a new dependency table, another source.
    write(tmp, "Cargo.toml", root_toml("two"))
    write(tmp, "c/Cargo.toml", '[package]\nname = "c"\n[dependencies]\nfoo.workspace = true\ne = "1"\n')
    write(tmp, "c/src/lib.rs", 'const A: &str = include_str!("z.txt");\n')
    cs._WORKSPACE_PACKAGES.pop(tmp, None)
    crate2, deps2, dev2, lin2, mac2 = cs.at_root(tmp, read_back)
    expect("deps: a rewritten manifest and rename give new deps: %r" % (deps2,), deps2 == (("two", None), ("e", None)))
    expect("includes: a rewritten source gives its new reads: %r" % (lin2,), [p for p, _ in lin2] == ["c/src/z.txt"] and [p for p, _ in mac2] == ["c/src/z.txt"])
    # The same Crate object, its root's renames changed under it.
    write(tmp, "Cargo.toml", root_toml("three"))
    cs._WORKSPACE_PACKAGES.pop(tmp, None)
    expect("deps: a Crate read before a rename change follows it", cs.at_root(tmp, lambda: crate2.deps()) == (("three", None), ("e", None)))

for f in fails:
    print("test-ci-scope: FAIL: " + f, file=sys.stderr)
if fails:
    sys.exit(1)
print("test-ci-scope: %d paths scoped as expected" % len(cases))
PY
