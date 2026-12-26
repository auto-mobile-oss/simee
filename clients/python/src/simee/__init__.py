"""Official Python client for simee's JSON-lines API.

    import simee
    with simee.Client() as client:
        client.tap(device="booted", x=600, y=1300)
"""
from ._methods import ERROR_CODES, TABLE_HASH
from .client import Client, Session, default_endpoint
from .errors import ApiError, ConnectError, LeaseError, ProtocolError, RetryableError, SimeeError

__all__ = [
    "ApiError",
    "Client",
    "ConnectError",
    "ERROR_CODES",
    "LeaseError",
    "ProtocolError",
    "RetryableError",
    "Session",
    "SimeeError",
    "TABLE_HASH",
    "default_endpoint",
]
