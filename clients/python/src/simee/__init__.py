"""Official Python client for simee's JSON-lines API.

import simee
with simee.Client() as client:
    client.tap(device="booted", x=600, y=1300)
"""

from ._methods import ERROR_CODES
from .client import Client, Session, default_endpoint
from .errors import (
    ApiError,
    ChecksumMismatch,
    ConnectError,
    DirectoriesDiffer,
    DownloadFailed,
    InstallError,
    LeaseError,
    NotInstalled,
    OtherVersionInstalled,
    ProtocolError,
    RetryableError,
    SimeeError,
    SimeeTooOld,
    UnsupportedHost,
)
from .install import VERSION, Found, find_simee, install_simee
from .table import TABLE_HASH, TableMismatchWarning

__all__ = [
    "ApiError",
    "ChecksumMismatch",
    "Client",
    "ConnectError",
    "DirectoriesDiffer",
    "DownloadFailed",
    "ERROR_CODES",
    "Found",
    "InstallError",
    "LeaseError",
    "NotInstalled",
    "OtherVersionInstalled",
    "ProtocolError",
    "RetryableError",
    "Session",
    "SimeeError",
    "SimeeTooOld",
    "TABLE_HASH",
    "TableMismatchWarning",
    "UnsupportedHost",
    "VERSION",
    "default_endpoint",
    "find_simee",
    "install_simee",
]
