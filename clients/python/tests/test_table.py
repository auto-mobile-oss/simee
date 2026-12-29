"""What the client carries of the method table: its hash, the output schemas and the example replies."""

import contextlib
import io
import os
import sys
import threading
import unittest
import unittest.mock
import warnings
from typing import Any

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "src"))
sys.path.insert(0, os.path.dirname(__file__))

from test_client import FakeServer, fail, ok

import simee
from simee import _methods, schema, table


@unittest.skipIf(sys.platform == "win32", "the fake server is a unix socket; the Windows pipe has no test yet")
class TableTests(unittest.TestCase):
    def setUp(self) -> None:
        patch = unittest.mock.patch.object(table, "_warned", set())
        patch.start()
        self.addCleanup(patch.stop)

    def server(self, identity: Any) -> FakeServer:
        def answer(request: dict[str, Any]) -> Any:
            if request["method"] != "identity":
                return ok(request, "up")
            return identity(request) if callable(identity) else ok(request, identity)

        server = FakeServer(answer)
        self.addCleanup(server.stop)
        return server

    def warned(self, server: FakeServer, **options: Any) -> list[str]:
        with warnings.catch_warnings(record=True) as caught:
            warnings.simplefilter("always")
            with simee.Client(server.path, timeout=5, **options) as client:
                self.assertEqual(client.call("tap"), "up")
        self.assertTrue(all(w.category is simee.TableMismatchWarning for w in caught))
        return [str(w.message) for w in caught]

    def test_another_table_is_said_once(self) -> None:
        self.assertRegex(simee.TABLE_HASH, r"^[0-9a-f]{16}$")
        server = self.server({"version": "9.9.9", "table_hash": "00000000000000a1"})
        said = self.warned(server)
        self.assertEqual(len(said), 1)
        self.assertIn("simee 9.9.9, method table 00000000000000a1", said[0])
        self.assertIn(simee.TABLE_HASH, said[0])
        self.assertEqual(self.warned(server), [], "a second client")
        rows = [{"name": "state", "path": "/s", "set_by": "default"}]
        other = self.server({"version": "9.9.9", "table_hash": "00000000000000a2", "directories": rows})
        self.assertEqual(len(self.warned(other, state_dir="/s")), 1, "another table, with a directory named")
        self.assertEqual(len(other.requests), 2, "one question for both")

    def test_switched_off_it_asks_nothing(self) -> None:
        server = self.server({"version": "9.9.9", "table_hash": "00000000000000a1"})
        self.assertEqual(self.warned(server, table_check=False), [])
        self.assertEqual([r["method"] for r in server.requests], ["tap"])

    def test_the_same_table_and_a_server_that_says_none_get_no_warning(self) -> None:
        for identity in ({"table_hash": simee.TABLE_HASH}, {"version": "0.6.0"}, {"table_hash": 7}, None, [1]):
            with self.subTest(identity):
                self.assertEqual(self.warned(self.server(identity)), [])

    def test_whatever_goes_wrong_is_no_failure_of_the_call(self) -> None:
        for answer in (
            lambda r: fail(r, "unknown method `identity`; call `help`", code="unknown_method"),
            lambda r: {"id": 99, "ok": True, "result": None},
            lambda r: ["not a response"],
        ):
            self.assertEqual(self.warned(self.server(answer)), [])
        with warnings.catch_warnings():
            warnings.simplefilter("error")
            server = self.server({"version": "9.9.9", "table_hash": "00000000000000a1"})
            with simee.Client(server.path, timeout=5) as client:
                self.assertEqual(client.call("tap"), "up")

    def test_a_server_that_never_answers_the_question_holds_no_call_up(self) -> None:
        done = threading.Event()
        self.addCleanup(done.set)

        def silent(request: dict[str, Any]) -> Any:
            done.wait()
            return ok(request)

        with unittest.mock.patch.object(simee.client, "TABLE_CHECK_S", 0.05):
            server = self.server(silent)
            for timeout in (None, 5):
                with simee.Client(server.path, timeout=timeout) as client:
                    self.assertEqual(client.call("tap"), "up")
                    self.assertEqual(client._conn.gettimeout(), timeout, "a call waits as long as it was told to")

    def test_nothing_goes_to_stdout(self) -> None:
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err), warnings.catch_warnings():
            warnings.simplefilter("default")
            # unittest's runner may record warnings: show this one as Python does.
            with unittest.mock.patch.object(warnings, "showwarning", warnings._showwarning_orig):  # type: ignore[attr-defined]
                table.compare({"version": "9.9.9", "table_hash": "00000000000000a1"}, "/s")
        self.assertEqual(out.getvalue(), "")
        self.assertIn("TableMismatchWarning", err.getvalue())


class SchemaTests(unittest.TestCase):
    def test_every_method_has_an_example_that_fits_its_schema(self) -> None:
        self.assertEqual(schema.methods(), sorted(schema.methods(), key=list(_methods.METHOD_NAMES).index))
        self.assertEqual(set(schema.methods()), set(_methods.METHOD_NAMES))
        self.assertEqual(set(_methods.METHOD_HASHES), set(_methods.METHOD_NAMES))
        for name in _methods.METHOD_NAMES:
            with self.subTest(name, made_by="crates/sim-mcp/src/client_examples.rs"):
                schema.check(name, schema.example(name))

    def test_a_reply_that_doesnt_fit_says_where(self) -> None:
        def farm(**change: Any) -> Any:
            reply = schema.example("farm_status")
            reply["queue"][0].update(change)
            return reply

        schema.check("farm_status", farm(brand_new=1))
        self.assertNotIn("brand_new", schema.example("farm_status")["queue"][0], "an example is a copy")
        for method in ("touch", "kill", "write", "button", "clipboard_set"):
            for unparked in (None, {"unparked": True}, {"unparked": True, "warning": "the clock wasn't stepped"}):
                schema.check(method, unparked)
        for method, reply, says in (
            ("farm_status", farm(pid=2.0), "$.queue[0].pid is 2.0, not integer"),
            ("farm_status", farm(pid=True), "$.queue[0].pid is True, not integer"),
            ("farm_status", farm(state="asleep"), "$.queue[0].state is 'asleep', not one of ['waiting', 'booting']"),
            ("farm_status", {}, "$ has no `ceiling`"),
            ("devices", [{"udid": None}], "$[0] has no `name`"),
            ("touch", True, "$ is True, not null"),
            ("touch", {"warning": "w"}, "$ has no `unparked`"),
            ("farm_status", farm(pid=2**63), "$.queue[0].pid is 9223372036854775808, not integer"),
            ("logs", {"lines": 1}, "$ is none of 3 shapes ("),
        ):
            with self.subTest(says), self.assertRaises(schema.SchemaMismatch) as raised:
                schema.check(method, reply)
            self.assertIn(says, str(raised.exception))
            self.assertEqual(raised.exception.method, method)
        with self.assertRaises(KeyError):
            schema.check("nope", None)

    def test_the_shared_types_a_schema_names_are_there(self) -> None:
        self.assertEqual(
            schema.output_schema("farm_status")["properties"]["devices"]["items"], {"$ref": "#/defs/farm_device"}
        )
        self.assertEqual(schema.definition("bounds")["properties"]["x"], {"type": "integer"})


if __name__ == "__main__":
    unittest.main()
