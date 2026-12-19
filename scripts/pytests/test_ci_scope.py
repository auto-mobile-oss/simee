"""`scripts/ci-scope.py check` as a test, so a runner that runs Python tests (mek's `pythonTest`) runs it too.

The check's own messages go to stderr; the assertion repeats them.
"""

import contextlib
import importlib.util
import io
import os
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))


def load():
    spec = importlib.util.spec_from_file_location("ci_scope", os.path.join(HERE, "..", "ci-scope.py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class CiScopeCheck(unittest.TestCase):
    def test_the_scopes_match_the_tree(self):
        err = io.StringIO()
        with contextlib.redirect_stderr(err), contextlib.redirect_stdout(io.StringIO()):
            status = load().cmd_check()
        self.assertEqual(status, 0, err.getvalue())


if __name__ == "__main__":
    unittest.main()
