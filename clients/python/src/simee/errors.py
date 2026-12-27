"""What can go wrong, as exceptions.

The server answers a failed call with a message and an `error_detail` (docs/api.md "Typed errors"):
a stable code, its class, and whether the same call can succeed later. `ApiError` carries them, and
its subclasses are the groups a caller acts on differently.
"""
import re
from typing import Any, Dict, Optional

from ._methods import ERROR_CODES

_CODE = re.compile(r"^([a-z][a-z0-9_]*):")

# Failures of the device lease table (docs/api.md "device_lease").
LEASE = frozenset({"device_owned_by_other", "device_observer_read_only"})


class SimeeError(Exception):
    """Base of everything this package raises."""


class ConnectError(SimeeError):
    """No server could be reached, or the connection broke."""


class ProtocolError(SimeeError):
    """The server sent something that is not a response line."""


class ApiError(SimeeError):
    """The server answered `ok: false`."""

    def __init__(
        self,
        message: str,
        code: Optional[str] = None,
        error_class: Optional[str] = None,
        retryable: bool = False,
        retry_after_ms: Optional[int] = None,
        same_device: bool = True,
    ) -> None:
        super().__init__(message)
        self.message = message
        # A stable code (`device_lost`); `simee.ERROR_CODES` lists them.
        self.code = code
        # What kind of failure it is (`request`, `ownership`, `capacity`, `device`, ...): the wire's `class`.
        self.error_class = error_class
        # Whether the same call can succeed later, after `retry_after_ms` when the server said how long.
        self.retryable = retryable
        self.retry_after_ms = retry_after_ms
        # Whether a retry belongs on the same device (False: another one, or a replacement).
        self.same_device = same_device


class RetryableError(ApiError):
    """The same call may succeed later: a busy device or host, a device that was lost, a timeout."""


class LeaseError(ApiError):
    """Another client holds the device's lease."""


def from_reply(reply: Dict[str, Any]) -> ApiError:
    """The exception for a failed response. A server from before `error_detail` names a code only at
    the start of its message."""
    message = str(reply.get("error", "error"))
    detail = reply.get("error_detail")
    if not isinstance(detail, dict):
        match = _CODE.match(message)
        code = match.group(1) if match else None
        error_class, retryable = ERROR_CODES.get(code or "", (None, False))
        detail = {"code": code, "class": error_class, "retryable": retryable}
    code = detail.get("code")
    retryable = detail.get("retryable") is True
    kind = LeaseError if code in LEASE else RetryableError if retryable else ApiError
    return kind(message, code, detail.get("class"), retryable, detail.get("retry_after_ms"), detail.get("same_device") is not False)
