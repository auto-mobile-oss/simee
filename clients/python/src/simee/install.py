"""Finding the `simee` executable, and installing a release of it when the program asks for that.

`find_simee` never downloads anything. `install_simee` puts a GitHub release's archive, checked against
its SHA-256, into a directory (docs/clients.md "Find, install and start simee").
"""

import contextlib
import hashlib
import http.client
import ipaddress
import os
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.error
import urllib.parse
import urllib.request
import zlib
from collections.abc import Iterator
from gzip import GzipFile
from typing import IO, Any, Callable, NamedTuple, Optional, Union

from .errors import ChecksumMismatch, DownloadFailed, InstallError, NotInstalled, OtherVersionInstalled, UnsupportedHost

# The release this client was made for. scripts/release.sh bumps it with the workspace's version.
VERSION = "0.6.0"

RELEASES = "https://github.com/auto-mobile-oss/simee/releases/download"

# What there are builds for, by `platform.system()` and machine.
TARGETS = {
    ("Darwin", "arm64"): "aarch64-apple-darwin",
    ("Darwin", "x86_64"): "x86_64-apple-darwin",
    ("Linux", "arm64"): "aarch64-unknown-linux-gnu",
    ("Linux", "x86_64"): "x86_64-unknown-linux-gnu",
}

# The loader a Linux build names: without it (musl) the kernel can't run one.
_GLIBC = {"arm64": "/lib/ld-linux-aarch64.so.1", "x86_64": "/lib64/ld-linux-x86-64.so.2"}

# Far above a release (15 MB packed, 40 MB unpacked), so that a wrong answer can't fill the disk.
_MAX_ARCHIVE = 512 << 20
_MAX_UNPACKED = 1 << 30
_MAX_ENTRIES = 4096

# How long a server may stay silent, and how long `simee --version` may take (macOS checks a new program first).
_SILENCE_S = 30.0
_RUN_S = 30.0

# In the archive for people, and not installed, as scripts/release/install.sh leaves them out.
_DOCS = ("CHANGELOG.md", "LICENSE", "README.md")

PathArg = Union[str, "os.PathLike[str]"]


class Found(NamedTuple):
    """A `simee` that runs."""

    path: str
    version: str
    # Which rule found it: `executable`, `install_dir`, `SIMEE_INSTALL_DIR`, `PATH` or `default` (`~/.simee/bin`).
    by: str


def absolute(path: PathArg) -> str:
    return os.path.abspath(os.fspath(path))


def _version_of(path: str) -> str:
    """The version `path` says it is; `NotInstalled` with the reason when it doesn't run."""
    try:
        done = subprocess.run(
            [path, "--version"], stdin=subprocess.DEVNULL, capture_output=True, timeout=_RUN_S, check=False
        )
    except (OSError, subprocess.TimeoutExpired) as e:
        raise NotInstalled(f"{path} doesn't run: {e}") from e
    said = re.match(r"simee (\S+)", done.stdout.decode(errors="replace"))
    if done.returncode != 0 or said is None:
        why = done.stderr.decode(errors="replace").strip() or "it doesn't say it is simee"
        raise NotInstalled(f"{path} doesn't run (exit {done.returncode}): {why}")
    return said.group(1)


def find_simee(*, executable: Optional[PathArg] = None, install_dir: Optional[PathArg] = None) -> Found:
    """The `simee` to use: `executable`, else the one in `install_dir`, in `$SIMEE_INSTALL_DIR`, on `PATH`,
    or in `~/.simee/bin`. It has to run and say its version.

    One the caller named (an `executable`, or an `install_dir` that holds a `simee`) that doesn't run is
    `NotInstalled`, and nothing further is looked at.
    """
    if executable:
        path = absolute(executable)
        return Found(path, _version_of(path), "executable")
    looked: list[str] = []
    if install_dir:
        path = os.path.join(absolute(install_dir), "simee")
        if os.path.lexists(path):
            return Found(path, _version_of(path), "install_dir")
        looked.append(f"{path}: not there")
    from_env = os.environ.get("SIMEE_INSTALL_DIR")
    rules: list[tuple[str, Optional[str]]] = [
        ("SIMEE_INSTALL_DIR", os.path.join(absolute(from_env), "simee") if from_env else None),
        ("PATH", shutil.which("simee")),
        ("default", os.path.join(_default_dir(), "simee")),
    ]
    for by, candidate in rules:
        if candidate is None or not os.path.lexists(candidate):
            looked.append(f"{by}: {'none' if candidate is None else candidate + ' is not there'}")
            continue
        try:
            path = absolute(candidate)
            return Found(path, _version_of(path), by)
        except NotInstalled as e:
            looked.append(f"{by}: {e}")
    raise NotInstalled(
        f"simee is not installed ({'; '.join(looked)}). `install=True` or `simee.install_simee()` installs it"
    )


def _default_dir() -> str:
    return os.path.join(os.path.expanduser("~"), ".simee", "bin")


def install_simee(
    *,
    install_dir: Optional[PathArg] = None,
    version: Optional[str] = None,
    replace: bool = False,
    download_dir: Optional[PathArg] = None,
    release_url: Optional[str] = None,
) -> Found:
    """Makes sure release `version` (`VERSION` when not given) is in `install_dir`, and returns it.

    `install_dir` is `$SIMEE_INSTALL_DIR`, else `~/.simee/bin`, when not given, and only it is looked at.
    When it has that version nothing is downloaded or written; another version there is
    `OtherVersionInstalled` unless `replace`. The archive and its `.sha256` are kept in `download_dir` (else
    `$SIMEE_DOWNLOAD_DIR`; with neither they aren't kept), and with both there already no network is
    needed. `release_url` is the directory that holds the two files, for a mirror: https, or http on loopback.
    """
    version = (version or VERSION).removeprefix("v")
    if not re.fullmatch(r"\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?", version):
        raise ValueError(f"not a version: {version!r}")
    from_env = os.environ.get("SIMEE_INSTALL_DIR")
    if install_dir:
        root, by = absolute(install_dir), "install_dir"
    elif from_env:
        root, by = absolute(from_env), "SIMEE_INSTALL_DIR"
    else:
        root, by = _default_dir(), "default"
    there = _installed(root, by, version, replace)
    if there:
        return there
    name = f"simee-v{version}-{_target()}"
    url = (release_url or f"{RELEASES}/v{version}").rstrip("/")
    if not _allowed(url):
        raise DownloadFailed(f"{url}: only https is used, or http on this machine", retryable=False)
    keep = download_dir or os.environ.get("SIMEE_DOWNLOAD_DIR")
    try:
        os.makedirs(root, exist_ok=True)
        with _locked(root):
            # Another process may have installed it while this one waited.
            there = _installed(root, by, version, replace)
            if there:
                return there
            for left in os.listdir(root):
                if left.startswith(".install-"):  # An interrupted install's: whoever holds the lock is alone.
                    shutil.rmtree(os.path.join(root, left), ignore_errors=True)
            # In the install directory, so that each move into place is a rename.
            temp = tempfile.mkdtemp(prefix=".install-", dir=root)
            try:
                with _archive(os.path.join(absolute(keep), "simee") if keep else temp, name, url) as archive:
                    _unpack(archive, name, os.path.join(temp, "new"))
                _put_in_place(os.path.join(temp, "new"), root, temp, version)
            finally:
                shutil.rmtree(temp, ignore_errors=True)
    except OSError as e:
        raise InstallError(f"couldn't install simee {version} into {root}: {e}") from e
    return Found(os.path.join(root, "simee"), version, by)


def _installed(root: str, by: str, version: str, replace: bool) -> Optional[Found]:
    """The wanted version in `root`; `None` when it is to be installed."""
    path = os.path.join(root, "simee")
    if not os.path.lexists(path):
        return None
    has, why = "", ""
    try:
        has = _version_of(path)
    except NotInstalled as e:
        why = str(e)
    if has == version:
        return Found(path, has, by)
    if replace:
        return None
    raise OtherVersionInstalled(
        f"{why or f'{path} is simee {has}'}, not {version}; `replace=True` overwrites it", path, has
    )


def _target() -> str:
    system, machine = platform.system(), platform.machine()
    arch = {"aarch64": "arm64", "amd64": "x86_64"}.get(machine.lower(), machine)
    if system == "Darwin" and arch == "x86_64" and _under_rosetta():
        arch = "arm64"
    target = TARGETS.get((system, arch))
    host = f"{system} {machine}"
    if target and system == "Linux" and not os.path.exists(_GLIBC[arch]):
        target, host = None, f"{host} without glibc"
    if target is None:
        raise UnsupportedHost(f"there is no simee build for {host}; there are builds for {', '.join(TARGETS.values())}")
    return target


def _under_rosetta() -> bool:
    try:
        return (
            subprocess.run(
                ["/usr/sbin/sysctl", "-n", "sysctl.proc_translated"],
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                check=False,
            ).stdout.strip()
            == b"1"
        )
    except OSError:
        return False


@contextlib.contextmanager
def _locked(root: str) -> Iterator[None]:
    """One installer at a time in `root`, scripts/release/install.sh included. The file stays: deleting it
    would let two in."""
    import fcntl  # Not on Windows, which `_target` has refused.

    lock = os.open(os.path.join(root, ".install.lock"), os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o644)
    try:
        fcntl.flock(lock, fcntl.LOCK_EX)
        yield
    finally:
        os.close(lock)


def _allowed(url: str) -> bool:
    parts = urllib.parse.urlsplit(url)
    return bool(parts.hostname) and (parts.scheme == "https" or (parts.scheme == "http" and _loopback(parts.hostname)))


def _loopback(host: Optional[str]) -> bool:
    try:
        return host == "localhost" or ipaddress.ip_address(host or "").is_loopback
    except ValueError:
        return False


class _Redirects(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req: Any, fp: Any, code: int, msg: str, headers: Any, newurl: str) -> Any:
        if not _allowed(newurl) or (req.type == "https" and not newurl.lower().startswith("https:")):
            raise DownloadFailed(f"{req.full_url} redirects to {newurl}, which is not https", retryable=False)
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def _fetch(url: str, path: str, limit: int) -> None:
    # No proxy between this machine and itself.
    direct = [urllib.request.ProxyHandler({})] if _loopback(urllib.parse.urlsplit(url).hostname) else []
    opener = urllib.request.build_opener(_Redirects, *direct)

    def net(step: Callable[[], Any]) -> Any:
        try:
            return step()
        except urllib.error.HTTPError as e:
            e.close()
            raise DownloadFailed(
                f"couldn't download {url}: HTTP {e.code}", retryable=e.code in (408, 429) or e.code >= 500
            ) from e
        except (OSError, http.client.HTTPException) as e:
            raise DownloadFailed(f"couldn't download {url}: {e}") from e

    with net(lambda: opener.open(url, timeout=_SILENCE_S)) as answer, open(path, "xb") as out:
        size = 0
        while True:
            chunk = net(lambda: answer.read(1 << 16))
            if not chunk:
                break
            size += len(chunk)
            if size > limit:
                raise DownloadFailed(f"{url} is larger than {limit} bytes", retryable=False)
            out.write(chunk)
        length = answer.headers.get("Content-Length", "")
        if length.isdigit() and size != int(length):
            raise DownloadFailed(f"{url} was cut off after {size} of {length} bytes")


def _archive(keep: str, name: str, url: str) -> IO[bytes]:
    """The checked archive, open: the one in `keep`, or downloaded into it."""
    file = f"{name}.tar.gz"
    path = os.path.join(keep, file)
    if os.path.isfile(path) and os.path.isfile(path + ".sha256"):
        return _checked(path)
    os.makedirs(keep, exist_ok=True)
    part = tempfile.mkdtemp(prefix=".part-", dir=keep)
    try:
        new = os.path.join(part, file)
        _fetch(f"{url}/{file}.sha256", new + ".sha256", 4096)
        _fetch(f"{url}/{file}", new, _MAX_ARCHIVE)
        archive = _checked(new)
        try:
            # The .sha256 last: with both there, both are whole.
            os.replace(new, path)
            os.replace(new + ".sha256", path + ".sha256")
        except OSError:
            archive.close()
            raise
        return archive
    finally:
        shutil.rmtree(part, ignore_errors=True)


def _checked(path: str) -> IO[bytes]:
    """`path`, open at its start, when its SHA-256 is what the `.sha256` beside it says."""
    with open(path + ".sha256", "rb") as f:
        want = f.read(4096).decode(errors="replace").split(maxsplit=1)[:1]
    if not want or not re.fullmatch(r"[0-9a-fA-F]{64}", want[0]):
        raise ChecksumMismatch(f"{path}.sha256 holds no SHA-256, so nothing was installed")
    archive = open(path, "rb")
    try:
        digest = hashlib.sha256()
        for chunk in iter(lambda: archive.read(1 << 20), b""):
            digest.update(chunk)
        if digest.hexdigest() != want[0].lower():
            raise ChecksumMismatch(
                f"{path} has the SHA-256 {digest.hexdigest()}, not {want[0].lower()}: it is damaged or was altered, and nothing was installed"
            )
        archive.seek(0)
        return archive
    except BaseException:
        archive.close()
        raise


class _Bounded:
    """A stream that ends with an error after `left` bytes: a small archive can unpack to anything."""

    def __init__(self, stream: GzipFile, left: int) -> None:
        self._stream = stream
        self._left = left

    def read(self, size: int) -> bytes:
        data = self._stream.read(size)
        self._left -= len(data)
        if self._left < 0:
            raise InstallError(f"the archive unpacks to more than {_MAX_UNPACKED} bytes")
        return data


def _unpack(archive: IO[bytes], top: str, into: str) -> None:
    """Unpacks `top`'s contents into the new directory `into`: files, directories and hard links between
    its own files, and nothing with a name that leads elsewhere."""

    def place(name: str) -> str:
        parts = name.split("/")
        if parts[0] != top or any(p in ("", ".", "..") or "\0" in p for p in parts):
            raise InstallError(f"the archive holds {name!r}, which is outside {top}/")
        return os.path.join(into, *parts[1:])

    os.mkdir(into)
    try:
        unzipped = GzipFile(fileobj=archive)
        # tarfile only calls its `read`, which its types don't say.
        bounded: Any = _Bounded(unzipped, _MAX_UNPACKED)
        with unzipped, tarfile.open(fileobj=bounded, mode="r|") as tar:
            size = 0
            for count, entry in enumerate(tar):
                size += entry.size
                if count >= _MAX_ENTRIES or size > _MAX_UNPACKED:
                    raise InstallError("the archive holds more than a simee release does")
                path = place(entry.name)
                if os.path.basename(path).startswith("._"):  # macOS tar's attribute files.
                    continue
                if entry.isdir():
                    os.makedirs(path, exist_ok=True)
                    continue
                os.makedirs(os.path.dirname(path), exist_ok=True)
                if entry.islnk():
                    os.link(place(entry.linkname), path)
                elif entry.isreg():
                    source = tar.extractfile(entry)
                    assert source is not None  # A regular file has contents.
                    with open(path, "xb") as out:
                        shutil.copyfileobj(source, out)
                    os.chmod(path, 0o755 if entry.mode & 0o111 else 0o644)
                else:
                    raise InstallError(f"the archive holds {entry.name!r}, which is neither a file nor a directory")
    except (tarfile.TarError, zlib.error, EOFError, OSError) as e:
        raise InstallError(f"couldn't unpack {top}.tar.gz: {e}") from e


def _put_in_place(new: str, root: str, temp: str, version: str) -> None:
    """Moves `new`'s entries into `root`, `simee` last: until it is there, the install isn't."""
    try:
        has = _version_of(os.path.join(new, "simee"))
    except NotInstalled as e:
        raise InstallError(f"the release's simee doesn't run on this host, so nothing was installed: {e}") from e
    if has != version:
        raise InstallError(f"the archive for simee {version} holds simee {has}, so nothing was installed")
    for name in sorted(os.listdir(new), key=lambda n: (n == "simee", n)):
        if name in _DOCS:
            continue
        source, target = os.path.join(new, name), os.path.join(root, name)
        # A rename replaces a file, or a link itself, but no directory.
        if os.path.lexists(target) and (
            os.path.isdir(source) or (os.path.isdir(target) and not os.path.islink(target))
        ):
            os.rename(target, os.path.join(temp, f"old-{name}"))
        os.replace(source, target)


# The directories simee takes: the client's option, simee's variable and flag, and its row in `identity.directories`.
DIRECTORIES = (
    ("state_dir", "SIMEE_STATE_DIR", "--state-dir", "state"),
    ("cache_dir", "SIMEE_CACHE_DIR", "--cache-dir", "cache"),
    ("download_dir", "SIMEE_DOWNLOAD_DIR", "--download-dir", "downloads"),
    ("run_dir", "SIMEE_RUN_DIR", "--run-dir", "run"),
    ("avd_dir", "SIMEE_AVD_DIR", "--avd-dir", "avd"),
    ("android_sdk_dir", "SIMEE_ANDROID_SDK_DIR", "--android-sdk-dir", "android_sdk"),
    ("ios_device_set", "SIMEE_IOS_DEVICE_SET", "--ios-device-set", "ios_device_set"),
    ("xcode_dir", "SIMEE_XCODE_DIR", "--xcode-dir", "xcode"),
)

# simee has these on macOS only, so elsewhere its answer doesn't list them.
UNLISTED = frozenset() if sys.platform == "darwin" else frozenset({"ios_device_set", "xcode_dir"})
