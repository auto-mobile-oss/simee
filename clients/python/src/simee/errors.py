"""What can go wrong, as exceptions.

The server answers a failed call with a plain message, and a few failures start with a stable
code (`device_owned_by_other: alice ...`). `ApiError.code` is that code, and the subclasses are
the groups a caller acts on differently.
"""
import re
from typing import Optional

_CODE = re.compile(r"^([a-z][a-z0-9_]*):")

# Failures a caller may retry after a wait: a device or the host is busy, not wrong.
RETRYABLE = frozenset({"device_busy", "device_cap", "host_hold", "host_backoff"})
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

    def __init__(self, message: str, code: Optional[str] = None) -> None:
        super().__init__(message)
        self.message = message
        self.code = code


class RetryableError(ApiError):
    """A busy device or host; the same call may succeed later."""


class LeaseError(ApiError):
    """Another client holds the device's lease."""


def from_message(message: str) -> ApiError:
    """The exception for an error message the server sent."""
    match = _CODE.match(message)
    code = match.group(1) if match else None
    if code in RETRYABLE:
        return RetryableError(message, code)
    if code in LEASE:
        return LeaseError(message, code)
    return ApiError(message, code)
