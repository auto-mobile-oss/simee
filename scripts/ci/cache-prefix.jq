# The family of an Actions cache key: the key without the part that changes when its inputs do.
# Shared by cache-prune.sh (keeps the newest entry per family) and cache-usage.sh (totals per
# family), so the two agree. null for a key no family covers (golden images prune themselves).
#   v0-rust-<shared-key>-<environment hash>-<lockfile hash>        -> v0-rust-<shared-key>
#   rustup-<channel>-<host>-<hash>                                 -> rustup-<host>
#   toolchain-<OS>-<arch>[-<name>]-<hash>[-again]                  -> toolchain-<OS>-<arch>[-<name>]   (ci-setup, #4251)
#   deps-<OS>-<arch>-<name>-<hash>-<hash>-<hash>[-again]                -> deps-<OS>-<arch>-<name>          (ci-setup)
#   chrome-<OS>-<arch>-<version>                                   -> chrome-<OS>-<arch>
#   ondevice-gradle-<hash>                                         -> ondevice-gradle
#   ondevice-gradle-build-<main commit>                            -> ondevice-gradle-build   (Gradle's build cache)
#   ondevice-bazel-repo-<hash>                                     -> ondevice-bazel-repo
#   windows-sysimg-android-<api>-<tag>-<abi>-v<N>                  -> windows-sysimg-<tag>-<abi>
#   qemu-<version>-<arch>-<OS>-v<N>                                -> qemu-<arch>-<OS>
def prefix:
  if test("^v0-rust-.+-[0-9a-f]+-[0-9a-f]+$") then sub("-[0-9a-f]+-[0-9a-f]+$"; "")
  elif test("^toolchain-.+-[0-9a-f]{16,}(-again)?$") then sub("-[0-9a-f]{16,}(-again)?$"; "")
  elif test("^deps-.+(-[0-9a-f]{16,}){2,3}(-again)?$") then sub("(-[0-9a-f]{16,}){2,3}(-again)?$"; "")
  elif test("^rustup-.+-[^-]+-[^-]+-[^-]+-[0-9a-f]+$") then
    "rustup-" + capture("-(?<host>[^-]+-[^-]+-[^-]+)-[0-9a-f]+$").host
  elif test("^chrome-[^-]+-[^-]+-.+$") then capture("^(?<p>chrome-[^-]+-[^-]+)-").p
  elif test("^ondevice-gradle-build-[0-9a-f]+$") then "ondevice-gradle-build"
  elif test("^ondevice-gradle-[0-9a-f]+$") then "ondevice-gradle"
  elif test("^ondevice-bazel-repo-[0-9a-f]+$") then "ondevice-bazel-repo"
  elif test("^windows-sysimg-android-[0-9]+-.+-v[0-9]+$") then
    "windows-sysimg-" + capture("^windows-sysimg-android-[0-9]+-(?<ta>.+)-v[0-9]+$").ta
  elif test("^qemu-[0-9.]+-.+-v[0-9]+$") then
    "qemu-" + capture("^qemu-[0-9.]+-(?<a>.+)-v[0-9]+$").a
  else null end;
