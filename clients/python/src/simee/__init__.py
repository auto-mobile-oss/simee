"""Official Python client for simee's JSON-lines API.

    import simee
    with simee.Client() as client:
        client.tap(device="booted", x=600, y=1300)
"""
from .client import Client, Session, default_endpoint
from .errors import ApiError, ConnectError, LeaseError, ProtocolError, RetryableError, SimeeError

__all__ = [
    "ApiError",
    "Client",
    "ConnectError",
    "LeaseError",
    "ProtocolError",
    "RetryableError",
    "Session",
    "SimeeError",
    "default_endpoint",
]
