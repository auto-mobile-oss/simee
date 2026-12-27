"""The connection: one JSON request per line, one JSON response per line (docs/api.md)."""
import itertools
import json
import os
import socket
import subprocess
import sys
import threading
import weakref
from contextlib import contextmanager
from types import TracebackType
from typing import Any, Callable, Dict, Iterator, Mapping, Optional, Tuple, Type, TypeVar, Union

from ._methods import Methods
from .errors import ApiError, ConnectError, ProtocolError, SimeeError, from_reply

_WINDOWS = sys.platform == "win32"

# How often an open session's heartbeat is sent: the server gives a silent client 8 s.
HEARTBEAT_S = 2.0

# How long `simee` may take to start a server: it gives up by itself after 10 s.
START_S = 20.0

T = TypeVar("T")


def default_endpoint() -> str:
    """`$SIMEE_SOCKET`, else `simee.sock` in an absolute `$SIMEE_STATE_DIR`, else
    `$TMPDIR/simee.sock`, as the server picks it.

    On Windows the default pipe is named for the account's SID, which this package does not
    look up: set `SIMEE_SOCKET` there.
    """
    given = os.environ.get("SIMEE_SOCKET")
    if given:
        return given
    if _WINDOWS:
        raise ConnectError("set SIMEE_SOCKET to the server's pipe name: the default one is named for your SID")
    state = os.environ.get("SIMEE_STATE_DIR")
    if state and os.path.isabs(state):
        path = os.path.join(state, "simee.sock")
        if len(path.encode()) <= (107 if sys.platform.startswith("linux") else 103):
            return path
        # Too long for a Unix socket: the server's `/tmp/simee-<FNV-1a of the directory>.sock`.
        h = 0xCBF29CE484222325
        for byte in state.encode():
            h = ((h ^ byte) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
        return "/tmp/simee-%08x.sock" % h
    return os.path.join(os.environ.get("TMPDIR") or "/tmp", "simee.sock")


def _start_server(endpoint: str, simee: str) -> None:
    """Have the CLI start `simee serve` on `endpoint`, as its own `--autostart` does: detached, one
    server for commands started together, its log and PID in `<state dir>/serve/`.
    """
    env = {**os.environ, "SIMEE_SOCKET": endpoint, "SIMEE_REQUIRE_SERVER": "1"}
    env.pop("SIMEE_IN_PROCESS", None)
    try:
        # Any command a server answers will do; `form-factors` needs no device.
        done = subprocess.run(
            [simee, "--autostart", "form-factors"], env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, timeout=START_S
        )
    except (OSError, subprocess.TimeoutExpired) as e:
        raise ConnectError(f"no simee server at {endpoint}, and starting one failed: {e}") from e
    if done.returncode != 0:
        why = done.stderr.decode(errors="replace").strip()
        raise ConnectError(f"no simee server at {endpoint}, and starting one failed: {why}")


class _Pipe:
    """A Windows named pipe opened as a file, with the socket methods the client uses."""

    def __init__(self, name: str) -> None:
        path = name if name.startswith("\\\\.\\pipe\\") else "\\\\.\\pipe\\" + name
        self._file = open(path, "r+b", buffering=0)

    def sendall(self, data: bytes) -> None:
        self._file.write(data)

    def recv(self, size: int) -> bytes:
        return self._file.read(size) or b""

    def close(self) -> None:
        self._file.close()


def _heartbeat(endpoint: str, session: str, every: float, stop: threading.Event) -> None:
    """Send `session`'s heartbeat every `every` seconds until `stop` is set or the session ends.

    It has a connection of its own: the client's is busy for as long as a call runs.
    """
    client = Client(endpoint, timeout=max(every, 5.0))
    try:
        while not stop.wait(every):
            try:
                client.call("session_heartbeat", {"session": session})
            except ApiError as e:
                if e.code == "session_ended":
                    return
            except SimeeError:
                pass  # A server starting again: the next one reconnects.
    finally:
        client.close()


def _stop_all(beats: Dict[str, threading.Event]) -> None:
    for session in list(beats):
        beats.pop(session).set()


class Client(Methods):
    """A connection to a simee server.

    Every API method is a keyword-only method of this class (`client.tap(device="booted", x=1,
    y=2)`); `call` takes the method name for one the generated wrappers don't know yet. A client
    keeps one connection and serializes calls over it; make one per thread for parallel calls.

    A broker session opened through a client is heartbeated from a thread of its own until
    `session_close` or the client's `close()`: the server releases a session about 10 seconds after
    its last heartbeat, and 2 minutes after the last call that carries its `owner`.

    With `start`, connecting starts a server when none answers: `True` runs the `simee` on `PATH`, a
    string is the executable's path. The server keeps running when the client is gone.
    """

    def __init__(
        self,
        endpoint: Optional[str] = None,
        timeout: Optional[float] = None,
        heartbeat: float = HEARTBEAT_S,
        start: Union[bool, str] = False,
    ) -> None:
        self.endpoint = endpoint or default_endpoint()
        self.timeout = timeout
        self._start = "simee" if start is True else start
        self._conn: Any = None
        self._buf = b""
        self._ids = itertools.count(1)
        self._lock = threading.Lock()
        self._heartbeat = heartbeat
        # The open sessions' heartbeats, by session id. A client nobody closed stops them when it goes.
        self._beats: Dict[str, threading.Event] = {}
        weakref.finalize(self, _stop_all, self._beats)

    def __enter__(self) -> "Client":
        self.connect()
        return self

    def __exit__(self, exc_type: Optional[Type[BaseException]], exc: Optional[BaseException], tb: Optional[TracebackType]) -> None:
        self.close()

    def connect(self) -> None:
        """Open the connection (the first call does it when this wasn't called)."""
        if self._conn is not None:
            return
        try:
            try:
                self._conn = self._open()
            except (FileNotFoundError, ConnectionRefusedError):
                if not self._start:
                    raise
                _start_server(self.endpoint, self._start)
                self._conn = self._open()
        except OSError as e:
            raise ConnectError(f"no simee server at {self.endpoint}: {e} (start one with `simee serve`)") from e
        self._buf = b""

    def _open(self) -> Any:
        if _WINDOWS:
            return _Pipe(self.endpoint)
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.settimeout(self.timeout)
        try:
            sock.connect(self.endpoint)
        except OSError:
            sock.close()
            raise
        return sock

    def close(self) -> None:
        """Close the connection and stop the heartbeats of the sessions still open; a later call opens a new one."""
        _stop_all(self._beats)
        self._disconnect()

    def _disconnect(self) -> None:
        conn, self._conn = self._conn, None
        if conn is not None:
            conn.close()

    def _read_line(self) -> bytes:
        while b"\n" not in self._buf:
            chunk = self._conn.recv(1 << 16)
            if not chunk:
                raise ConnectError("the server closed the connection")
            self._buf += chunk
        line, _, self._buf = self._buf.partition(b"\n")
        return line

    def _read_exact(self, size: int) -> bytes:
        while len(self._buf) < size:
            chunk = self._conn.recv(max(1 << 16, size - len(self._buf)))
            if not chunk:
                raise ConnectError(f"the reply ended after {len(self._buf)} of {size} bytes")
            self._buf += chunk
        data, self._buf = self._buf[:size], self._buf[size:]
        return data

    def call_binary(self, method: str, params: Optional[Dict[str, Any]] = None, binary: bool = True) -> Tuple[Any, Optional[bytes]]:
        """Call `method`; with `binary`, ask for a result's bytes raw (`screenshot`'s PNG).

        Returns `(result, data)`. `data` is the raw bytes when the server attached them (the
        result's field then holds `{"binary": <len>}`), else `None` and the result is as `call`
        returns it. A server from before binary replies answers in base64, which is fine here.
        """
        if method == "session_open" and any((params or {}).get(key) is not None for key in ("one_shot", "idle_s")):
            raise ValueError(
                "one_shot and idle_s are only for the one-shot CLI (`simee session-open`): this client heartbeats its "
                "sessions, which are released 120 s after their last call ends"
            )
        with self._lock:
            self.connect()
            request_id = next(self._ids)
            request: Dict[str, Any] = {"id": request_id, "method": method, "params": params or {}}
            if binary:
                request["binary"] = True
            try:
                self._conn.sendall(json.dumps(request).encode() + b"\n")
                line = self._read_line()
                reply = self._parse(line, request_id)
                data = self._read_exact(reply["binary"]) if isinstance(reply.get("binary"), int) else None
            except (OSError, ConnectError) as e:
                self._disconnect()
                if isinstance(e, ConnectError):
                    raise
                raise ConnectError(f"the connection to {self.endpoint} failed: {e}") from e
        if reply.get("ok") is not True:
            raise from_reply(reply)
        result = reply.get("result")
        if method == "session_open" and isinstance(result, dict) and isinstance(result.get("session"), str):
            self._start_heartbeat(result["session"])
        elif method == "session_close":
            self._stop_heartbeat(str((params or {}).get("session")))
        return result, data

    def _start_heartbeat(self, session: str) -> None:
        stop = self._beats[session] = threading.Event()
        args = (self.endpoint, session, self._heartbeat, stop)
        threading.Thread(target=_heartbeat, args=args, name=f"simee-{session}", daemon=True).start()

    def _stop_heartbeat(self, session: str) -> None:
        stop = self._beats.pop(session, None)
        if stop is not None:
            stop.set()

    @staticmethod
    def _parse(line: bytes, request_id: int) -> Dict[str, Any]:
        try:
            reply = json.loads(line)
        except ValueError as e:
            raise ProtocolError(f"the server's reply is not JSON: {line[:80]!r}") from e
        if not isinstance(reply, dict) or "ok" not in reply:
            raise ProtocolError(f"the server's reply is not a response: {line[:80]!r}")
        if reply.get("id") != request_id:
            raise ProtocolError(f"the reply answers request {reply.get('id')!r}, not {request_id}")
        return reply

    def call(self, method: str, params: Optional[Dict[str, Any]] = None) -> Any:
        """Call `method` with `params` and return its result; a failure raises `ApiError`."""
        return self.call_binary(method, params, binary=False)[0]

    def follow(self, feed: Callable[..., T], **params: Any) -> Iterator[T]:
        """Follow a live feed: `for answer in client.follow(client.logs_watch, device="booted")`.

        `feed` is a method that takes a `cursor` and answers with the next one: `watch` (the UI),
        `logs_watch`, `failures_watch`, `prefs_watch` or `sdk_events`. The first answer says where the
        feed stands; each later one holds what came since. It ends when the server says the feed
        `ended`, and otherwise goes on until the loop is left. It has a connection of its own, so the
        client's other calls go on meanwhile. `wait_ms` is how long one call waits for news.
        """
        params.setdefault("wait_ms", 30_000)
        timeout = None if self.timeout is None else self.timeout + params["wait_ms"] / 1000
        name = feed.__name__
        with Client(self.endpoint, timeout=timeout) as own:
            first = True
            while True:
                answer = own.call(name, {k: v for k, v in params.items() if v is not None})
                ended = answer.get("ended") is True
                if first or ended or answer.get("cursor") != params.get("cursor"):
                    yield answer
                if ended:
                    return
                first = False
                params["cursor"] = answer.get("cursor")

    @contextmanager
    def session(self, requirements: Dict[str, Any]) -> Iterator["Session"]:
        """Open a broker session (`session_open`) and close it (`session_close`) on exit.

        `requirements` is `session_open`'s (`{"platform": "android"}`). The session holds the
        device's lease for its owner name, so calls that name `session.device` and
        `owner=session.owner` are the holder's. They also keep the session: it is released 2 minutes
        after the last of them ends, however long one runs.
        """
        opened = self.session_open(requirements=requirements)
        session = Session(self, opened)
        try:
            yield session
        finally:
            try:
                self.session_close(session=session.id)
            except ApiError:
                pass
            finally:
                self._stop_heartbeat(session.id)


class Session:
    """What `session_open` returned: the id, the device and the lease owner."""

    def __init__(self, client: Client, opened: Mapping[str, Any]) -> None:
        self.client = client
        self.info = opened
        self.id: str = opened["session"]
        self.device: str = opened["device"]
        # `owner` may be a name the client gave the session; the lease's is what its calls carry.
        self.owner: str = (opened.get("lease") or {}).get("owner") or opened.get("owner") or f"session:{self.id}"

    def call(self, method: str, params: Optional[Dict[str, Any]] = None) -> Any:
        """`client.call`, with this session's device and owner filled in where the call has none."""
        full = {"device": self.device, "owner": self.owner}
        full.update(params or {})
        return self.client.call(method, full)

    def follow(self, feed: Callable[..., T], **params: Any) -> Iterator[T]:
        """`client.follow`, with this session's device and owner filled in where the call has none."""
        return self.client.follow(feed, **{"device": self.device, "owner": self.owner, **params})
