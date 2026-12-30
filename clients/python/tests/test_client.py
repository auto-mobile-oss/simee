"""The client against a fake server: a unix socket that speaks the JSON-lines protocol."""

import gc
import json
import os
import socket
import socketserver
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import unittest.mock
from typing import Any, Callable

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "src"))

import simee
from simee import _methods, results

REPO = os.path.join(os.path.dirname(__file__), "..", "..", "..")


class FakeServer:
    """Answers each request line with `handler(request) -> response` or `(response, raw bytes)`."""

    def __init__(self, handler: Callable[[dict[str, Any]], Any]) -> None:
        self.requests: list[dict[str, Any]] = []
        self.connections = 0
        self.dir = tempfile.mkdtemp(prefix="simee-py-")
        self.path = os.path.join(self.dir, "s.sock")
        outer = self

        class Handler(socketserver.StreamRequestHandler):
            def handle(self) -> None:
                outer.connections += 1
                for line in self.rfile:
                    request = json.loads(line)
                    outer.requests.append(request)
                    reply = handler(request)
                    raw = None
                    if isinstance(reply, tuple):
                        reply, raw = reply
                    self.wfile.write(json.dumps(reply).encode() + b"\n")
                    if raw is not None:
                        self.wfile.write(raw)
                    self.wfile.flush()

        self.server = socketserver.ThreadingUnixStreamServer(self.path, Handler)
        self.server.daemon_threads = True
        threading.Thread(target=self.server.serve_forever, kwargs={"poll_interval": 0.02}, daemon=True).start()

    def stop(self) -> None:
        self.server.shutdown()
        self.server.server_close()
        try:
            os.unlink(self.path)
            os.rmdir(self.dir)
        except OSError:
            pass


def ok(request: dict[str, Any], result: Any = None) -> dict[str, Any]:
    return {"id": request["id"], "ok": True, "result": result}


def fail(request: dict[str, Any], message: str, **detail: Any) -> dict[str, Any]:
    reply = {"id": request["id"], "ok": False, "error": message}
    return {**reply, "error_detail": detail} if detail else reply


@unittest.skipIf(sys.platform == "win32", "the fake server is a unix socket; the Windows pipe has no test yet")
class ClientTests(unittest.TestCase):
    def setUp(self) -> None:
        # The question a client asks first is TableTests' matter: here a request is what the test sent.
        patch = unittest.mock.patch.object(simee.Client, "_check_table", lambda self: None)
        patch.start()
        self.addCleanup(patch.stop)

    def serve(self, handler: Callable[[dict[str, Any]], Any]) -> FakeServer:
        server = FakeServer(handler)
        self.addCleanup(server.stop)
        return server

    def test_a_typed_call_sends_the_method_and_leaves_out_unset_parameters(self) -> None:
        server = self.serve(lambda r: ok(r, {"tapped": True}))
        with simee.Client(server.path, timeout=5) as client:
            self.assertEqual(client.tap(device="booted", x=600, y=1300), {"tapped": True})
        request = server.requests[0]
        self.assertEqual(request["method"], "tap")
        self.assertEqual(request["params"], {"device": "booted", "x": 600, "y": 1300})

    def test_one_connection_carries_many_calls_with_increasing_ids(self) -> None:
        server = self.serve(lambda r: ok(r, r["id"]))
        with simee.Client(server.path, timeout=5) as client:
            self.assertEqual([client.call("identity") for _ in range(3)], [1, 2, 3])

    def test_extra_parameters_pass_through_and_untyped_calls_work(self) -> None:
        server = self.serve(lambda r: ok(r))
        with simee.Client(server.path, timeout=5) as client:
            client.tap(device="d", x=1, y=2, owner="alice")
            client.call("brand_new_method", {"a": 1})
        self.assertEqual(server.requests[0]["params"]["owner"], "alice")
        self.assertEqual(server.requests[1]["method"], "brand_new_method")

    def test_an_error_response_raises_with_its_code(self) -> None:
        server = self.serve(lambda r: fail(r, "no device matches `nope`"))
        with simee.Client(server.path, timeout=5) as client:
            with self.assertRaises(simee.ApiError) as raised:
                client.tap(device="nope", x=1, y=2)
        self.assertIsNone(raised.exception.code)
        self.assertEqual(str(raised.exception), "no device matches `nope`")

    def test_coded_errors_map_to_their_groups(self) -> None:
        cases = {
            "device_owned_by_other: `alice` holds it": simee.LeaseError,
            "host_hold: the host is loaded": simee.RetryableError,
            "device_cap: every match is held": simee.RetryableError,
            "device_undoing: x is being shut down after a canceled call": simee.RetryableError,
            "something else: entirely": simee.ApiError,
        }
        for message, kind in cases.items():
            with self.subTest(message):
                server = self.serve(lambda r, m=message: fail(r, m))
                with simee.Client(server.path, timeout=5) as client:
                    with self.assertRaises(kind) as raised:
                        client.call("identity")
                self.assertIs(type(raised.exception), kind)

    def raised_by(self, message: str, **detail: Any) -> simee.ApiError:
        server = self.serve(lambda r: fail(r, message, **detail))
        with simee.Client(server.path, timeout=5) as client:
            with self.assertRaises(simee.ApiError) as raised:
                client.call("identity")
        return raised.exception

    def test_an_error_carries_what_the_server_said_about_a_retry(self) -> None:
        detail = {
            "code": "device_cap",
            "class": "capacity",
            "retryable": True,
            "retry_after_ms": 30000,
            "same_device": False,
        }
        e = self.raised_by("every matching device is held", **detail)
        self.assertIs(type(e), simee.RetryableError)
        seen = {
            "code": e.code,
            "class": e.error_class,
            "retryable": e.retryable,
            "retry_after_ms": e.retry_after_ms,
            "same_device": e.same_device,
        }
        self.assertEqual(seen, detail)
        lease = self.raised_by("x is leased by `alice`", code="device_owned_by_other", retryable=True)
        self.assertIs(type(lease), simee.LeaseError)
        self.assertTrue(lease.retryable)

    def test_a_device_being_undone_is_retried_and_is_no_lease(self) -> None:
        detail = {
            "code": "device_undoing",
            "class": "device",
            "retryable": True,
            "retry_after_ms": 2000,
            "same_device": True,
        }
        e = self.raised_by("device_undoing: x is being shut down after a canceled call", **detail)
        self.assertIs(type(e), simee.RetryableError)
        self.assertNotIsInstance(e, simee.LeaseError)
        self.assertEqual((e.error_class, e.retryable, e.retry_after_ms, e.same_device), ("device", True, 2000, True))

    def test_an_older_servers_code_is_looked_up_in_the_table(self) -> None:
        e = self.raised_by("device_lost: emulator-5554 exited during tap")
        self.assertEqual((e.code, e.error_class, e.retryable, e.retry_after_ms), ("device_lost", "device", True, None))
        self.assertIsNone(self.raised_by("no such thing").error_class)

    def test_a_feed_is_followed_on_its_own_connection_until_it_ends(self) -> None:
        answers = {
            None: {"cursor": "a", "lines": []},
            "a": {"cursor": "b", "lines": ["one", "two"]},
            "b": {"cursor": "b", "lines": []},  # Nothing came in wait_ms.
        }
        polls: list[Any] = []

        def handler(request: dict[str, Any]) -> Any:
            if request["method"] != "logs_watch":
                return ok(request)
            polls.append(request["params"])
            if len(polls) == 4:
                return ok(request, {"cursor": "b", "lines": [], "ended": True})
            return ok(request, answers[request["params"].get("cursor")])

        server = self.serve(handler)
        with simee.Client(server.path, timeout=5) as client:
            seen = []
            for answer in client.follow(client.logs_watch, device="d", tag=None):
                client.tap(device="d", x=1, y=2)  # The client is free while the feed waits.
                seen.append(answer["lines"])
        self.assertEqual(seen, [[], ["one", "two"], []])
        self.assertEqual([p.get("cursor") for p in polls], [None, "a", "b", "b"])
        self.assertEqual(polls[0], {"device": "d", "wait_ms": 30000})
        self.assertEqual(server.connections, 2)

    def test_a_script_opens_a_session_taps_observes_and_follows_a_feed(self) -> None:
        def handler(request: dict[str, Any]) -> Any:
            method, params = request["method"], request["params"]
            if method == "session_open":
                return ok(request, {"session": "s1", "device": "emulator-5554", "owner": "session:s1"})
            if params.get("owner", "session:s1") != "session:s1":
                return fail(request, "device_owned_by_other: x")
            if method == "observe":
                return ok(request, {"elements": [{"text": "OK"}]})
            if method == "watch":
                cursor = int(params.get("cursor") or 0) + 1
                return ok(request, {"cursor": str(cursor), "frames": [{"seq": cursor}]})
            return ok(request)

        server = self.serve(handler)
        with simee.Client(server.path, timeout=5) as client:
            with client.session({"platform": "android"}) as session:
                on = {"device": session.device, "owner": session.owner}
                client.tap(x=10, y=20, **on)
                self.assertEqual(client.observe(**on)["elements"][0]["text"], "OK")
                frames = []
                feed = session.follow(client.watch)
                for answer in feed:
                    frames += answer["frames"]
                    if len(frames) == 3:
                        break
                feed.close()
        self.assertEqual([f["seq"] for f in frames], [1, 2, 3])
        watch = next(r["params"] for r in server.requests if r["method"] == "watch")
        self.assertEqual(watch, {"device": "emulator-5554", "owner": "session:s1", "wait_ms": 30000})
        self.assertEqual(server.requests[-1]["method"], "session_close")

    def test_start_has_the_cli_start_a_server_only_when_none_answers(self) -> None:
        server = self.serve(lambda r: ok(r, "up"))
        waiting = server.path + ".later"
        self.addCleanup(lambda: os.path.exists(waiting) and os.rename(waiting, server.path))
        os.rename(server.path, waiting)  # Nothing at the path until `simee` ran.

        def run(argv: list[str], **options: Any) -> Any:
            if argv == ["/opt/simee", "--version"]:
                return subprocess.CompletedProcess(argv, 0, stdout=b"simee 1.2.3\n", stderr=b"")
            self.assertEqual(argv, ["/opt/simee", "--autostart", "form-factors"])
            self.assertEqual(
                (options["env"]["SIMEE_SOCKET"], options["env"]["SIMEE_REQUIRE_SERVER"]), (server.path, "1")
            )
            os.rename(waiting, server.path)
            return subprocess.CompletedProcess(argv, 0, stderr=b"")

        with unittest.mock.patch("simee.client.subprocess.run", side_effect=run) as ran:
            for _ in range(2):
                with simee.Client(server.path, timeout=5, start="/opt/simee") as client:
                    self.assertEqual(client.call("identity"), "up")
        self.assertEqual(ran.call_count, 2, "a version and a start: the second client found it")

    def test_a_server_that_does_not_start_says_why(self) -> None:
        def run(argv: list[str], **options: Any) -> Any:
            return subprocess.CompletedProcess(
                argv, 0 if argv[1:] == ["--version"] else 1, stdout=b"simee 1.2.3\n", stderr=b"see serve.log\n"
            )

        with unittest.mock.patch("simee.client.subprocess.run", side_effect=run):
            with self.assertRaisesRegex(
                simee.ConnectError, "/nonexistent/s.sock, and starting one failed: see serve.log"
            ):
                simee.Client("/nonexistent/s.sock", start="/opt/simee").connect()
        with self.assertRaisesRegex(simee.NotInstalled, "/nonexistent/simee doesn't run"):
            simee.Client("/nonexistent/s.sock", start="/nonexistent/simee").connect()

    def test_a_missing_server_raises_connect_error_naming_the_endpoint(self) -> None:
        with self.assertRaises(simee.ConnectError) as raised:
            simee.Client("/nonexistent/simee.sock").call("identity")
        self.assertIn("/nonexistent/simee.sock", str(raised.exception))

    def test_a_reply_that_answers_another_request_is_a_protocol_error(self) -> None:
        server = self.serve(lambda r: {"id": r["id"] + 1, "ok": True, "result": None})
        with simee.Client(server.path, timeout=5) as client:
            with self.assertRaises(simee.ProtocolError):
                client.call("identity")

    def test_a_binary_reply_is_read_to_its_length(self) -> None:
        png = b"\x89PNG\n" + bytes(range(256)) * 300  # holds newlines and is longer than one read

        def handler(request: dict[str, Any]) -> Any:
            if "binary" not in request:
                return ok(request, {"width": 2})
            reply = ok(request, {"png": {"binary": len(png)}, "width": 2})
            reply["binary"] = len(png)
            return reply, png

        server = self.serve(handler)
        with simee.Client(server.path, timeout=5) as client:
            result, data = client.call_binary("screenshot", {"device": "booted"})
            self.assertEqual(data, png)
            self.assertEqual(result["width"], 2)
            self.assertEqual(client.call("identity")["width"], 2, "the next reply starts after the bytes")
        self.assertIs(server.requests[0]["binary"], True)
        self.assertNotIn("binary", server.requests[1])

    def test_the_connection_closing_mid_call_raises_and_the_next_call_reconnects(self) -> None:
        calls: list[Any] = []

        def handler(request: dict[str, Any]) -> Any:
            calls.append(request)
            return ok(request, len(calls))

        server = self.serve(handler)
        client = simee.Client(server.path, timeout=5)
        self.assertEqual(client.call("identity"), 1)
        client._conn.shutdown(socket.SHUT_RDWR)
        with self.assertRaises(simee.ConnectError):
            client.call("identity")
        self.assertEqual(client.call("identity"), 2)
        client.close()

    def test_a_session_opens_taps_observes_and_closes(self) -> None:
        def handler(request: dict[str, Any]) -> Any:
            method = request["method"]
            if method == "session_open":
                return ok(
                    request, {"session": "s1", "device": "UDID-1", "owner": "ci", "lease": {"owner": "session:s1"}}
                )
            if method == "observe":
                return ok(request, {"elements": [{"text": "OK"}]})
            return ok(request)

        server = self.serve(handler)
        with simee.Client(server.path, timeout=5) as client:
            with client.session({"platform": "android"}) as session:
                session.call("tap", {"x": 10, "y": 20})
                seen = client.observe(device=session.device, owner=session.owner)
        self.assertEqual(seen["elements"][0]["text"], "OK")
        methods = [(r["method"], r["params"]) for r in server.requests]
        self.assertEqual(methods[0], ("session_open", {"requirements": {"platform": "android"}}))
        self.assertEqual(methods[1], ("tap", {"device": "UDID-1", "owner": "session:s1", "x": 10, "y": 20}))
        self.assertEqual(methods[-1], ("session_close", {"session": "s1"}))

    def session_server(self, beat: Callable[[dict[str, Any]], Any] = ok) -> FakeServer:
        def handler(request: dict[str, Any]) -> Any:
            if request["method"] == "session_open":
                return ok(request, {"session": "s1", "device": "UDID-1", "owner": "session:s1"})
            return beat(request) if request["method"] == "session_heartbeat" else ok(request)

        return self.serve(handler)

    def beats(self, server: FakeServer) -> int:
        return sum(r["method"] == "session_heartbeat" for r in list(server.requests))

    def wait_for_beats(self, server: FakeServer, count: int) -> None:
        deadline = time.monotonic() + 10
        while self.beats(server) < count:
            self.assertLess(time.monotonic(), deadline, "no heartbeat came")
            time.sleep(0.002)

    def assert_quiet(self, server: FakeServer) -> None:
        time.sleep(0.05)  # One on its way arrives.
        sent = self.beats(server)
        time.sleep(0.1)
        self.assertEqual(self.beats(server), sent, "a heartbeat after the end")

    def test_a_session_is_heartbeated_until_it_is_closed_even_during_a_call(self) -> None:
        release = threading.Event()

        def handler(request: dict[str, Any]) -> Any:
            if request["method"] == "session_open":
                return ok(request, {"session": "s1", "device": "UDID-1", "owner": "session:s1"})
            if request["method"] == "plan_run":
                release.wait(10)
            return ok(request)

        server = self.serve(handler)
        with simee.Client(server.path, timeout=20, heartbeat=0.005) as client:
            with client.session({"platform": "android"}) as session:
                plan = threading.Thread(target=session.call, args=("plan_run",))
                plan.start()
                self.wait_for_beats(server, 3)
                self.assertTrue(plan.is_alive(), "the call is still running")
                release.set()
                plan.join()
            self.assert_quiet(server)
        beat = next(r for r in server.requests if r["method"] == "session_heartbeat")
        self.assertEqual(beat["params"], {"session": "s1"})

    def test_a_bare_session_open_is_heartbeated_until_the_client_closes(self) -> None:
        server = self.session_server()
        client = simee.Client(server.path, timeout=5, heartbeat=0.005)
        client.session_open(requirements={"platform": "android"})
        self.wait_for_beats(server, 2)
        client.close()
        self.assert_quiet(server)

    def test_a_forgotten_client_stops_its_heartbeats(self) -> None:
        server = self.session_server()
        client = simee.Client(server.path, timeout=5, heartbeat=0.005)
        client.session_open(requirements={"platform": "android"})
        self.wait_for_beats(server, 1)
        client._disconnect()
        del client
        gc.collect()
        self.assert_quiet(server)

    def test_heartbeats_go_on_after_a_failure_and_stop_when_the_session_ended(self) -> None:
        answers = iter(["no server yet", "session_ended: session `s1` was released (idle_timeout)"])
        server = self.session_server(lambda r: fail(r, next(answers)))
        with simee.Client(server.path, timeout=5, heartbeat=0.005) as client:
            client.session_open(requirements={"platform": "android"})
            self.wait_for_beats(server, 2)
            self.assert_quiet(server)
            self.assertEqual(self.beats(server), 2)

    def test_one_shot_is_refused(self) -> None:
        server = self.session_server()
        with simee.Client(server.path, timeout=5) as client:
            for params in ({"one_shot": True}, {"one_shot": True, "idle_s": 600}):
                with self.assertRaisesRegex(ValueError, "one-shot CLI"):
                    client.call("session_open", {"requirements": {"platform": "android"}, **params})
        self.assertEqual(server.requests, [])

    def test_the_default_endpoint_follows_the_server(self) -> None:
        if sys.platform == "win32":
            self.skipTest("the Windows default is named for the account's SID")
        old = {k: os.environ.get(k) for k in ("SIMEE_SOCKET", "SIMEE_STATE_DIR", "TMPDIR")}

        def restore() -> None:
            for key, value in old.items():
                if value is None:
                    os.environ.pop(key, None)
                else:
                    os.environ[key] = value

        self.addCleanup(restore)
        os.environ["SIMEE_SOCKET"] = "/x/y.sock"
        self.assertEqual(simee.default_endpoint(), "/x/y.sock")
        del os.environ["SIMEE_SOCKET"]
        os.environ["TMPDIR"] = "/t"
        os.environ.pop("SIMEE_STATE_DIR", None)
        self.assertEqual(simee.default_endpoint(), "/t/simee.sock")
        # #4204: a state directory has a socket of its own.
        os.environ["SIMEE_STATE_DIR"] = "/state/a"
        self.assertEqual(simee.default_endpoint(), "/state/a/simee.sock")
        os.environ["SIMEE_STATE_DIR"] = "relative"
        self.assertEqual(simee.default_endpoint(), "/t/simee.sock")
        os.environ["SIMEE_STATE_DIR"] = "/" + "d" * 120
        self.assertRegex(simee.default_endpoint(), r"^/tmp/simee-[0-9a-f]{8,16}\.sock$")


class GeneratedTests(unittest.TestCase):
    def test_every_method_in_the_checked_in_table_has_a_wrapper_or_is_unwrapped(self) -> None:
        with open(os.path.join(REPO, "clients", "methods.json")) as f:
            table = json.load(f)["methods"]
        names = [m["name"] for m in table]
        self.assertEqual(list(_methods.METHOD_NAMES), names)
        for name in names:
            self.assertTrue(hasattr(_methods.Methods, name) or name in _methods.UNWRAPPED, name)
        for name in ("session", "follow"):
            self.assertNotIn(name, names, f"`Client.{name}` would hide a method of that name")

    def test_the_result_types_name_every_key_and_which_are_always_there(self) -> None:
        opened = results.SessionOpenResult
        self.assertIn("device", opened.__required_keys__)
        self.assertIn("created", opened.__optional_keys__)
        self.assertEqual(set(results.Rate.__annotations__), {"1s", "1m"})

    def test_the_error_codes_are_the_checked_in_ones(self) -> None:
        with open(os.path.join(REPO, "clients", "methods.json")) as f:
            table = json.load(f)
        self.assertEqual(simee.ERROR_CODES, {e["code"]: (e["class"], e["retryable"]) for e in table["errors"]})

    def test_a_required_parameter_is_required_in_the_signature(self) -> None:
        with self.assertRaises(TypeError):
            simee.Client("/unused").tap(x=1)  # type: ignore[call-arg]


if __name__ == "__main__":
    unittest.main()
