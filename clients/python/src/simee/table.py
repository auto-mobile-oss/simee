"""Whether the server has the method table this client was generated from."""

import threading
import warnings
from typing import Any

from ._methods import METHOD_HASHES
from .install import VERSION

# The hash of the method table this client was generated from, as the server's `identity` says its own
# (`table_hash`): the methods' hashes added up.
TABLE_HASH = f"{sum(METHOD_HASHES.values()) & 0xFFFFFFFFFFFFFFFF:016x}"


class TableMismatchWarning(UserWarning):
    """The server's method table is not the one this client was generated from."""


_warned: set[str] = set()
_lock = threading.Lock()


def compare(identity: Any, endpoint: str) -> None:
    """Warn, once in a process for each other table, when `identity` (the server's) names one.

    A server from before `table_hash` has nothing to compare: it gets no warning. This never raises, also
    where the warnings filter turns this warning into an error.
    """
    theirs = identity.get("table_hash") if isinstance(identity, dict) else None
    if not isinstance(theirs, str) or theirs == TABLE_HASH:
        return
    with _lock:
        if theirs in _warned:
            return
        _warned.add(theirs)
    text = (
        f"the simee server at {endpoint} (simee {identity.get('version')}, method table {theirs}) has other methods, "
        f"parameters or results than this client (made for simee {VERSION}, method table {TABLE_HASH}): use the client of "
        "the server's release. `Client(table_check=False)` turns this check off"
    )
    try:
        warnings.warn(text, TableMismatchWarning, stacklevel=2)
    except TableMismatchWarning:
        pass
