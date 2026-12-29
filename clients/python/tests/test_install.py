"""Finding, installing and starting simee: against a local file server and a fake `simee`, a shell script in a
release archive. With SIMEE_E2E_BIN naming a real simee, its directories too."""

import contextlib
import hashlib
import http.server
import io
import os
import signal
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import unittest
import unittest.mock
import urllib.request
from typing import Any, Optional

HERE = os.path.dirname(os.path.abspath(__file__))
SRC = os.path.join(HERE, "..", "src")
sys.path.insert(0, SRC)
sys.path.insert(0, HERE)

from test_client import FakeServer, fail, ok

import simee
import simee.client

INSTALL = sys.modules["simee.install"]
TARGET = "x86_64-unknown-linux-gnu"
OPTIONS = {
    "state_dir": ("SIMEE_STATE_DIR", "state"),
    "cache_dir": ("SIMEE_CACHE_DIR", "cache"),
    "download_dir": ("SIMEE_DOWNLOAD_DIR", "downloads"),
    "run_dir": ("SIMEE_RUN_DIR", "run"),
    "avd_dir": ("SIMEE_AVD_DIR", "avd"),
    "android_sdk_dir": ("SIMEE_ANDROID_SDK_DIR", "android_sdk"),
    "ios_device_set": ("SIMEE_IOS_DEVICE_SET", "ios_device_set"),
    "xcode_dir": ("SIMEE_XCODE_DIR", "xcode"),
}


def fake_simee(version: str, flags: bool = True) -> bytes:
    """Says its version, and "starts a server" by moving the test's socket to where it is looked for. `flags`:
    it knows the directory options."""
    refuse = "" if flags else 'case "$1" in --*-dir) echo "unexpected argument $1" >&2; exit 2;; esac\n'
    return (
        f"#!/bin/sh\n{refuse}"
        f'for a; do last=$a; done\nif [ "$last" = --version ]; then echo "simee {version}"; exit 0; fi\n'
        '[ "$1" = --autostart ] || exit 1\nenv > "$SIMEE_SOCKET.env"\nmv "$SIMEE_SOCKET.later" "$SIMEE_SOCKET"\n'
    ).encode()


def member(name: str, data: bytes = b"", **fields: Any) -> tuple[tarfile.TarInfo, bytes]:
    info = tarfile.TarInfo(name)
    info.size = len(data)
    info.mode = 0o755
    for key, value in fields.items():
        setattr(info, key, value)
    return info, data


def release(
    version: str = "9.8.7", extra: tuple[tuple[tarfile.TarInfo, bytes], ...] = (), says: Optional[str] = None
) -> dict[str, bytes]:
    """The files of a release for `TARGET`, laid out as release.yml's archive is."""
    top = f"simee-v{version}-{TARGET}"
    packed = io.BytesIO()
    with tarfile.open(fileobj=packed, mode="w:gz") as tar:
        for info, data in (
            member(top, type=tarfile.DIRTYPE),
            member(f"{top}/simee", fake_simee(says or version)),
            member(f"{top}/emu", b"#!/bin/sh\n"),
            member(f"{top}/LICENSE", b"license", mode=0o644),
            member(f"{top}/._simee", b"attributes"),
            member(f"{top}/emulator", type=tarfile.DIRTYPE),
            member(f"{top}/emulator/emu", type=tarfile.LNKTYPE, linkname=f"{top}/emu"),
            *extra,
        ):
            tar.addfile(info, io.BytesIO(data))
    archive = packed.getvalue()
    name = f"{top}.tar.gz"
    return {f"/{name}": archive, f"/{name}.sha256": f"{hashlib.sha256(archive).hexdigest()}  {name}\n".encode()}


class Files:
    """A server of `files`; what a path answers instead is in `odd`: a status, a redirect's target, or
    `"cut"` for half the body."""

    def __init__(self, files: dict[str, bytes]) -> None:
        self.files = files
        self.odd: dict[str, Any] = {}
        self.asked: list[str] = []
        self.pause = 0.0
        outer = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self) -> None:
                outer.asked.append(self.path)
                time.sleep(outer.pause)
                odd, body = outer.odd.get(self.path), outer.files.get(self.path)
                if isinstance(odd, int) or (body is None and odd is None):
                    self.send_error(odd or 404)
                elif odd is not None and odd != "cut":
                    self.send_response(302)
                    self.send_header("Location", odd)
                    self.end_headers()
                else:
                    assert body is not None
                    self.send_response(200)
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body[: len(body) // 2] if odd == "cut" else body)

            def log_message(self, *args: Any) -> None:
                pass

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_port}"
        threading.Thread(target=self.server.serve_forever, kwargs={"poll_interval": 0.02}, daemon=True).start()

    def stop(self) -> None:
        self.server.shutdown()
        self.server.server_close()


@unittest.skipIf(sys.platform == "win32", "macOS and Linux only")
class Case(unittest.TestCase):
    def setUp(self) -> None:
        # Short, for the sockets in it.
        folder = tempfile.TemporaryDirectory(prefix="si-", dir="/tmp")
        self.addCleanup(folder.cleanup)
        self.root = folder.name
        self.dir = self.at("bin")
        env = {k: v for k, v in os.environ.items() if not k.startswith("SIMEE_")}
        env.update(HOME=self.at("home"), PATH="/usr/bin:/bin", TMPDIR=self.root)
        for patch in (
            unittest.mock.patch.dict(os.environ, env, clear=True),
            unittest.mock.patch.object(INSTALL, "_target", return_value=TARGET),
        ):
            patch.start()
            self.addCleanup(patch.stop)

    def at(self, name: str) -> str:
        return os.path.join(self.root, name)

    def put(self, folder: str, version: str = "1.0.0", script: Optional[bytes] = None) -> str:
        """A fake simee in directory `folder`."""
        os.makedirs(self.at(folder), exist_ok=True)
        path = os.path.join(self.at(folder), "simee")
        with open(path, "wb") as f:
            f.write(script or fake_simee(version))
        os.chmod(path, 0o755)
        return path

    def serve(self, files: dict[str, bytes]) -> Files:
        server = Files(files)
        self.addCleanup(server.stop)
        return server

    def install(self, server: Files, version: str = "9.8.7", **options: Any) -> simee.Found:
        options.setdefault("install_dir", self.dir)
        return simee.install_simee(version=version, release_url=server.url, **options)

    def assert_nothing_installed(self) -> None:
        left = set(os.listdir(self.dir)) if os.path.isdir(self.dir) else set()
        self.assertLessEqual(left, {".install.lock"})


class FindTests(Case):
    def test_the_order_and_which_rule_found_it(self) -> None:
        with self.assertRaisesRegex(simee.NotInstalled, "install=True"):
            simee.find_simee(install_dir=self.dir)
        # The last rule first: each one after it wins over those before.
        os.environ["PATH"] += ":" + self.at("path")
        os.environ["SIMEE_INSTALL_DIR"] = self.at("env")
        rules = (("home/.simee/bin", "default"), ("path", "PATH"), ("env", "SIMEE_INSTALL_DIR"), ("bin", "install_dir"))
        for number, (folder, by) in enumerate(rules):
            path = self.put(folder, f"1.0.{number}")
            self.assertEqual(simee.find_simee(install_dir=self.dir), (path, f"1.0.{number}", by))
        named = self.put("named", "2.0.0")
        self.assertEqual(simee.find_simee(executable=named, install_dir=self.dir), (named, "2.0.0", "executable"))

    def test_a_named_one_that_does_not_run_is_an_error_and_an_unnamed_one_is_passed_over(self) -> None:
        self.put("home/.simee/bin")
        broken = self.put("bin", script=b"#!/bin/sh\necho no library >&2\nexit 3\n")
        for options in ({"executable": broken}, {"install_dir": self.dir}, {"executable": self.at("none")}):
            with self.subTest(options), self.assertRaisesRegex(simee.NotInstalled, "doesn't run"):
                simee.find_simee(**options)
        os.environ["SIMEE_INSTALL_DIR"] = self.dir
        self.assertEqual(simee.find_simee().by, "default")


class InstallTests(Case):
    def test_a_release_is_installed_once_and_kept(self) -> None:
        server = self.serve(release())
        found = self.install(server, download_dir=self.at("downloads"))
        self.assertEqual(found, (os.path.join(self.dir, "simee"), "9.8.7", "install_dir"))
        self.assertEqual(sorted(os.listdir(self.dir)), [".install.lock", "emu", "emulator", "simee"])
        self.assertTrue(os.path.samefile(os.path.join(self.dir, "emu"), os.path.join(self.dir, "emulator", "emu")))
        name = f"simee-v9.8.7-{TARGET}.tar.gz"
        self.assertEqual(sorted(os.listdir(self.at("downloads/simee"))), [name, name + ".sha256"])
        self.assertEqual(len(server.asked), 2)
        self.assertEqual(self.install(server), found, "there already")
        self.assertEqual(len(server.asked), 2, "nothing was downloaded for it")

    def test_a_filled_download_directory_needs_no_network(self) -> None:
        files = release()
        os.makedirs(self.at("downloads/simee"))
        for name, data in files.items():
            with open(self.at("downloads/simee") + name, "wb") as f:
                f.write(data)
        os.environ["SIMEE_DOWNLOAD_DIR"] = self.at("downloads")
        nobody = "http://127.0.0.1:1"
        self.assertEqual(
            simee.install_simee(install_dir=self.dir, version="v9.8.7", release_url=nobody).version, "9.8.7"
        )
        # The checksum counts there too, and the caller's files stay.
        archive = self.at("downloads/simee") + min(files)
        with open(archive, "ab") as f:
            f.write(b"x")
        with self.assertRaisesRegex(simee.ChecksumMismatch, archive):
            simee.install_simee(install_dir=self.at("other"), version="9.8.7", release_url=nobody)
        self.assertTrue(os.path.exists(archive))

    def test_a_bad_checksum_installs_and_keeps_nothing(self) -> None:
        files = release()
        for text in (b"0" * 64 + b"  a\n", b"<html>\n", b""):
            with self.subTest(text):
                server = self.serve({**files, max(files): text})
                with self.assertRaises(simee.ChecksumMismatch):
                    self.install(server, download_dir=self.at("downloads"))
                self.assert_nothing_installed()
                self.assertEqual(os.listdir(self.at("downloads/simee")), [])

    def test_a_failed_download_says_whether_a_retry_can_help(self) -> None:
        server = self.serve(release())
        archive = min(server.files)
        for odd, retryable in (
            ("cut", True),
            (503, True),
            (429, True),
            (404, False),
            ("http://example.invalid/a", False),
            ("file:///etc/hosts", False),
        ):
            with self.subTest(odd):
                server.odd = {archive: odd}
                with self.assertRaises(simee.DownloadFailed) as raised:
                    self.install(server, download_dir=self.at("downloads"))
                self.assertIs(raised.exception.retryable, retryable, raised.exception)
                self.assert_nothing_installed()
                self.assertEqual(os.listdir(self.at("downloads/simee")), [])
        server.odd = {archive: server.url + "/moved"}
        server.files["/moved"] = server.files[archive]
        self.assertEqual(self.install(server).version, "9.8.7", "a redirect on this machine is fine")
        with self.assertRaises(simee.DownloadFailed) as raised:
            simee.install_simee(install_dir=self.at("other"), version="9.8.7", release_url="http://127.0.0.1:1")
        self.assertTrue(raised.exception.retryable, "nobody listens")

    def test_only_https_is_used_off_this_machine(self) -> None:
        for url in (
            "http://example.invalid",
            "http://127.0.0.1.example.invalid",
            "ftp://127.0.0.1",
            "file:///tmp",
            "/tmp",
        ):
            with self.subTest(url), self.assertRaisesRegex(simee.DownloadFailed, "only https"):
                simee.install_simee(install_dir=self.dir, version="9.8.7", release_url=url)
        self.assertFalse(os.path.exists(self.dir))
        # A server on this machine is no reason to leave https either.
        asked = urllib.request.Request("https://example.invalid/a")
        with self.assertRaises(simee.DownloadFailed):
            INSTALL._Redirects().redirect_request(asked, None, 302, "", {}, "http://127.0.0.1/a")

    def test_another_version_is_replaced_only_when_asked(self) -> None:
        old = self.put("bin", "1.0.0")
        os.makedirs(self.at("bin/emulator"))
        self.put("bin/emulator", "1.0.0")
        server = self.serve(release())
        with self.assertRaises(simee.OtherVersionInstalled) as raised:
            self.install(server)
        self.assertEqual((raised.exception.path, raised.exception.version, server.asked), (old, "1.0.0", []))
        self.assertEqual(self.install(server, replace=True).version, "9.8.7")
        self.assertEqual(os.listdir(self.at("bin/emulator")), ["emu"], "the old directory is gone")
        self.put("bin", script=b"#!/bin/sh\nexit 1\n")
        with self.assertRaises(simee.OtherVersionInstalled) as raised:
            self.install(server)
        self.assertEqual(raised.exception.version, "", "it doesn't run")
        self.assertEqual(self.install(server, replace=True).version, "9.8.7")

    def test_links_in_the_install_directory_are_replaced_not_followed(self) -> None:
        victim = self.at("victim")
        os.makedirs(victim)
        os.makedirs(self.dir)
        os.symlink(victim, os.path.join(self.dir, "emulator"))
        os.symlink(os.path.join(victim, "emu"), os.path.join(self.dir, "emu"))
        self.install(self.serve(release()))
        self.assertEqual(os.listdir(victim), [])
        self.assertFalse(os.path.islink(os.path.join(self.dir, "emulator")))

    def test_what_an_interrupted_install_left_is_cleared(self) -> None:
        os.makedirs(self.at("bin/.install-dead/new"))
        self.put("bin/emulator")  # Moved into place before `simee`, which never was.
        self.assertEqual(self.install(self.serve(release())).version, "9.8.7")
        self.assertEqual(sorted(os.listdir(self.dir)), [".install.lock", "emu", "emulator", "simee"])

    def test_two_processes_at_once_download_once(self) -> None:
        server = self.serve(release())
        server.pause = 0.3
        script = (
            "import sys; sys.path.insert(0, sys.argv[1]); import simee\n"
            f"sys.modules['simee.install']._target = lambda: {TARGET!r}\n"
            "print(simee.install_simee(install_dir=sys.argv[2], version='9.8.7', release_url=sys.argv[3]).version)"
        )
        argv = [sys.executable, "-I", "-c", script, SRC, self.dir, server.url]
        both = [subprocess.Popen(argv, stdout=subprocess.PIPE, stderr=subprocess.PIPE) for _ in range(2)]
        for process in both:
            out, err = process.communicate(timeout=60)
            self.assertEqual((out, process.returncode), (b"9.8.7\n", 0), err)
        self.assertEqual(len(server.asked), 2, "one archive and its checksum")

    def test_hostile_archives_write_nothing_outside(self) -> None:
        top = f"simee-v9.8.7-{TARGET}"
        outside = self.at("outside")
        cases = {
            "absolute": (member(outside, b"x"),),
            "parent": (member(f"{top}/../../../outside", b"x"),),
            "another folder": (member("other/file", b"x"),),
            "symlink out": (
                member(f"{top}/link", type=tarfile.SYMTYPE, linkname=self.root),
                member(f"{top}/link/outside", b"x"),
            ),
            "symlink inside": (member(f"{top}/link", type=tarfile.SYMTYPE, linkname="emu"),),
            "hard link out": (member(f"{top}/link", type=tarfile.LNKTYPE, linkname="/etc/hosts"),),
            "hard link up": (
                member(f"{top}/link", type=tarfile.LNKTYPE, linkname=f"{top}/../../../bin/.install.lock"),
            ),
            "device": (member(f"{top}/pipe", type=tarfile.FIFOTYPE),),
            "twice": (member(f"{top}/emu", b"x"),),
        }
        for name, extra in cases.items():
            with self.subTest(name), self.assertRaises(simee.InstallError):
                self.install(self.serve(release(extra=extra)))
            self.assert_nothing_installed()
            self.assertFalse(os.path.exists(outside))

    def test_an_archive_that_is_too_large_or_not_what_it_says_is_refused(self) -> None:
        big = release(extra=(member(f"simee-v9.8.7-{TARGET}/big", b"\0" * 200_000),))
        with (
            unittest.mock.patch.object(INSTALL, "_MAX_UNPACKED", 100_000),
            self.assertRaisesRegex(simee.InstallError, "more than"),
        ):
            self.install(self.serve(big))
        with (
            unittest.mock.patch.object(INSTALL, "_MAX_ARCHIVE", 100),
            self.assertRaisesRegex(simee.DownloadFailed, "larger"),
        ):
            self.install(self.serve(release()))
        with self.assertRaisesRegex(simee.InstallError, "holds simee 1.1.1"):
            self.install(self.serve(release(says="1.1.1")))
        garbage = b"not an archive"
        files = release()
        with self.assertRaisesRegex(simee.InstallError, "couldn't unpack"):
            self.install(self.serve({min(files): garbage, max(files): hashlib.sha256(garbage).hexdigest().encode()}))
        self.assert_nothing_installed()

    def test_a_version_is_a_version(self) -> None:
        for version in ("latest", "../1.0.0", "1.0.0/..", "1.0"):
            with self.subTest(version), self.assertRaises(ValueError):
                simee.install_simee(install_dir=self.dir, version=version)

    def test_a_directory_that_cannot_be_made_is_an_install_error(self) -> None:
        self.put("file")
        with self.assertRaises(simee.InstallError):
            self.install(self.serve(release()), install_dir=self.at("file/simee/bin"))


class HostTests(unittest.TestCase):
    def target(self, system: str, machine: str, glibc: bool = True, rosetta: bool = False) -> str:
        fake = unittest.mock.patch.object
        with (
            fake(INSTALL.platform, "system", return_value=system),
            fake(INSTALL.platform, "machine", return_value=machine),
        ):
            with (
                fake(INSTALL.os.path, "exists", return_value=glibc),
                fake(INSTALL, "_under_rosetta", return_value=rosetta),
            ):
                return INSTALL._target()

    def test_each_host_with_a_build(self) -> None:
        self.assertEqual(self.target("Darwin", "arm64"), "aarch64-apple-darwin")
        self.assertEqual(self.target("Darwin", "x86_64"), "x86_64-apple-darwin")
        self.assertEqual(self.target("Darwin", "x86_64", rosetta=True), "aarch64-apple-darwin")
        self.assertEqual(self.target("Linux", "x86_64"), "x86_64-unknown-linux-gnu")
        self.assertEqual(self.target("Linux", "aarch64"), "aarch64-unknown-linux-gnu")

    def test_a_host_with_none_is_named_with_the_builds_there_are(self) -> None:
        for host in (("Linux", "riscv64"), ("Windows", "AMD64"), ("FreeBSD", "amd64")):
            with (
                self.subTest(host),
                self.assertRaisesRegex(simee.UnsupportedHost, f"{host[0]} {host[1]}.*aarch64-apple-darwin"),
            ):
                self.target(*host)
        with self.assertRaisesRegex(simee.UnsupportedHost, "without glibc"):
            self.target("Linux", "x86_64", glibc=False)


class StartTests(Case):
    def server(
        self, directories: Optional[dict[str, Optional[str]]], running: bool = False, fails: str = ""
    ) -> FakeServer:
        """A server that says it uses `directories` (`None`: it doesn't say), at its socket now or once a fake simee ran."""

        def handler(request: dict[str, Any]) -> Any:
            if fails:
                return fail(request, fails)
            identity: dict[str, Any] = {"version": "1.0.0"}
            if directories is not None:
                identity["directories"] = [{"name": n, "path": p, "set_by": "x"} for n, p in directories.items()]
            return ok(request, identity)

        server = FakeServer(handler)
        self.addCleanup(server.stop)
        if not running:
            os.rename(server.path, server.path + ".later")

        def back() -> None:
            with contextlib.suppress(OSError):
                os.rename(server.path + ".later", server.path)
            with contextlib.suppress(OSError):
                os.unlink(server.path + ".env")

        self.addCleanup(back)
        return server

    def test_a_started_server_gets_every_directory_the_caller_named_and_no_other(self) -> None:
        self.put("bin")
        named = {option: self.at(f"d/{option}") for option in OPTIONS}
        server = self.server({row: named[option] for option, (_, row) in OPTIONS.items()})
        with simee.Client(server.path, timeout=5, start=True, install_dir=self.dir, **named) as client:  # type: ignore[arg-type]
            self.assertEqual(client.found, (os.path.join(self.dir, "simee"), "1.0.0", "install_dir"))
        with open(server.path + ".env") as f:
            env = dict(line.rstrip("\n").split("=", 1) for line in f if "=" in line)
        got = {k: v for k, v in env.items() if k.startswith("SIMEE_")}
        want = {variable: named[option] for option, (variable, _) in OPTIONS.items()}
        self.assertEqual(got, {**want, "SIMEE_SOCKET": server.path, "SIMEE_REQUIRE_SERVER": "1"})

    def test_nothing_is_downloaded_unless_asked(self) -> None:
        with unittest.mock.patch.object(INSTALL, "_fetch") as fetch:
            with self.assertRaisesRegex(simee.NotInstalled, "install=True"):
                simee.Client(self.at("s.sock"), start=True, install_dir=self.dir).connect()
            with self.assertRaises(simee.ConnectError):
                simee.Client(self.at("s.sock"), install_dir=self.dir).connect()
            # Nor when a server answers.
            running = self.server({}, running=True)
            with simee.Client(running.path, timeout=5, start=True, install=True, install_dir=self.dir) as client:
                self.assertIsNone(client.found)
        fetch.assert_not_called()
        self.assertFalse(os.path.exists(self.dir))

    def test_install_downloads_a_missing_one_and_starts_it(self) -> None:
        files = self.serve(release(simee.VERSION))
        with unittest.mock.patch.object(INSTALL, "RELEASES", files.url):
            files.files = {f"/v{simee.VERSION}{name}": data for name, data in files.files.items()}
            for by in ("install_dir", "default"):
                server = self.server({"downloads": self.at("downloads")})
                options: dict[str, Any] = {"install_dir": self.dir} if by == "install_dir" else {}
                with simee.Client(
                    server.path, timeout=5, start=True, install=True, download_dir=self.at("downloads"), **options
                ) as client:
                    assert client.found is not None
                    self.assertEqual((client.found.version, client.found.by), (simee.VERSION, by))
        self.assertEqual(len(files.asked), 2, "the second install used the kept archive")

    def test_with_install_the_named_directory_decides_and_a_found_one_is_used_otherwise(self) -> None:
        self.put("home/.simee/bin", "1.0.0")
        with unittest.mock.patch.object(simee.client, "install_simee") as install:
            client = simee.Client("/s", start=True, install=True)
            self.assertEqual(client._find().by, "default")
            install.assert_not_called()
            simee.Client(
                "/s",
                start=True,
                install=True,
                install_dir=self.dir,
                version="v2.0.0",
                replace=True,
                download_dir="/d",
                release_url="https://m",
            )._find()
            install.assert_called_once_with(
                install_dir=self.dir, version="2.0.0", replace=True, download_dir="/d", release_url="https://m"
            )
        with self.assertRaisesRegex(simee.OtherVersionInstalled, "1.0.0, not 2.0.0"):
            simee.Client("/s", start=True, version="2.0.0")._find()

    def test_options_that_would_do_nothing_are_refused(self) -> None:
        for options in (
            {"install": True},
            {"executable": "/x"},
            {"start": "/x", "executable": "/y"},
            {"start": True, "install": True, "executable": "/x"},
        ):
            with self.subTest(options), self.assertRaises(ValueError):
                simee.Client("/s", **options)  # type: ignore[arg-type]

    def test_a_simee_too_old_for_the_directories_is_not_started(self) -> None:
        old = self.put("bin", script=fake_simee("0.5.1", flags=False))
        server = self.server({})
        with self.assertRaisesRegex(simee.SimeeTooOld, "0.5.1.*cache_dir"):
            simee.Client(server.path, timeout=5, start=old, cache_dir=self.at("c")).connect()
        self.assertFalse(os.path.exists(server.path + ".env"), "nothing was started")
        with simee.Client(server.path, timeout=5, start=old):
            pass  # Without one it is fine.

    def test_a_running_server_with_other_directories_is_an_error_that_names_them(self) -> None:
        server = self.server({"state": self.at("state"), "cache": "/elsewhere", "downloads": None}, running=True)
        client = simee.Client(
            server.path, timeout=5, state_dir=self.at("state"), cache_dir=self.at("c"), download_dir=self.at("d")
        )
        for _ in range(2):  # The next call doesn't get past it either.
            with self.assertRaisesRegex(simee.DirectoriesDiffer, "cache_dir is /elsewhere") as raised:
                client.call("devices")
            self.assertEqual(
                raised.exception.differences,
                {"cache_dir": (self.at("c"), "/elsewhere"), "download_dir": (self.at("d"), None)},
            )
        self.assertNotIn("devices", [r["method"] for r in server.requests])
        # A link to the same directory is the same one, also below a part that isn't there yet.
        os.makedirs(self.at("real"))
        os.symlink(self.at("real"), self.at("link"))
        same = self.server({"cache": os.path.realpath(self.at("real")) + "/new"}, running=True)
        with simee.Client(same.path, timeout=5, cache_dir=self.at("link/new")):
            pass

    def test_a_running_server_that_does_not_say_is_too_old(self) -> None:
        server = self.server(None, running=True)
        with self.assertRaisesRegex(simee.SimeeTooOld, "simee 1.0.0"):
            simee.Client(server.path, timeout=5, cache_dir="/c").connect()
        unknown = self.server(None, running=True, fails="unknown_method: no method `identity`")
        with self.assertRaises(simee.SimeeTooOld):
            simee.Client(unknown.path, timeout=5, cache_dir="/c").connect()
        busy = self.server(None, running=True, fails="host_hold: the host is loaded")
        with self.assertRaises(simee.RetryableError):
            simee.Client(busy.path, timeout=5, cache_dir="/c").connect()
        partial = self.server({"state": "/s"}, running=True)
        with self.assertRaisesRegex(simee.SimeeTooOld, "avd_dir"):
            simee.Client(partial.path, timeout=5, avd_dir="/a").connect()

    def test_the_state_directory_names_the_socket(self) -> None:
        self.assertEqual(simee.Client(state_dir="/s/a").endpoint, "/s/a/simee.sock")
        os.environ["SIMEE_SOCKET"] = "/x.sock"
        self.assertEqual(simee.Client(state_dir="/s/a").endpoint, "/x.sock")


class PinTests(unittest.TestCase):
    def test_the_pinned_version_is_the_workspaces(self) -> None:
        with open(os.path.join(HERE, "..", "..", "..", "Cargo.toml")) as f:
            version = next(line.split('"')[1] for line in f if line.startswith("version = "))
        self.assertEqual(simee.VERSION, version, "scripts/release.sh bumps both")


@unittest.skipUnless(os.environ.get("SIMEE_E2E_BIN"), "SIMEE_E2E_BIN names no simee")
class RealSimeeTests(unittest.TestCase):
    def test_a_redirected_simee_writes_nowhere_else(self) -> None:
        """Starts a server, and no device, with every directory and the home and temporary ones in one folder."""
        binary = os.environ["SIMEE_E2E_BIN"]
        with tempfile.TemporaryDirectory(prefix="si-", dir="/tmp") as root:
            home, tmp = os.path.join(root, "home"), os.path.join(root, "tmp")
            os.makedirs(home)
            os.makedirs(tmp)
            env = {"HOME": home, "TMPDIR": tmp, "PATH": "/usr/bin:/bin:/usr/sbin:/sbin"}
            env.update({f"XDG_{name}": tmp for name in ("RUNTIME_DIR", "STATE_HOME", "CONFIG_HOME", "CACHE_HOME")})
            named = {option: os.path.join(root, "d", option) for option in OPTIONS}
            with unittest.mock.patch.dict(os.environ, env, clear=True):
                try:
                    with simee.Client(timeout=60, start=True, executable=binary, **named) as client:  # type: ignore[arg-type]
                        rows = {row["name"]: row["path"] for row in client.call("identity")["directories"]}
                        client.call("doctor")
                        client.call("devices", {"platform": "android"})
                    with self.assertRaises(simee.DirectoriesDiffer):
                        simee.Client(client.endpoint, timeout=60, cache_dir="/elsewhere").connect()
                finally:
                    self.stop(named["state_dir"])
            self.assertEqual(rows["cache"], named["cache_dir"])
            wrote = [
                os.path.join(folder, name)
                for place in (home, tmp)
                for folder, dirs, files in os.walk(place)
                for name in dirs + files
            ]
            self.assertEqual(wrote, [])
            print("written:", sorted(os.listdir(os.path.join(root, "d"))), file=sys.stderr)

    def stop(self, state_dir: str) -> None:
        """Stop the server this test started, by the PID its start recorded."""
        record = os.path.join(state_dir, "serve", "autostart.pid")
        if not os.path.exists(record):
            return  # None was started.
        with open(record) as f:
            pid = int(dict(line.strip().split("=", 1) for line in f if "=" in line)["pid"])
        os.kill(pid, signal.SIGINT)
        deadline = time.monotonic() + 20
        while subprocess.run(["ps", "-p", str(pid)], stdout=subprocess.DEVNULL, check=False).returncode == 0:
            self.assertLess(time.monotonic(), deadline, "the server didn't stop")
            time.sleep(0.05)


if __name__ == "__main__":
    unittest.main()
