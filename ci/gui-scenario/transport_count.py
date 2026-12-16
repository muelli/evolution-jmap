# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Count the JMAP requests per transport in the bytes that a relay forwards.

live_proxy.py gives each connection the bytes of both directions. This
module reads only the client side, after the answer to a WebSocket upgrade.
It counts the HTTP requests by method and path, the RFC 8887 WebSocket
messages by "@type", the upgrades, and the WebSocket connections that end.
The HTTP requests of the Python test tools (the soak load generator and the
checks of the scenario) are in "test_tools", not in "http": Evolution does
not send them.
A WebSocket that opens after an earlier one ended is a reconnect. A
connection that does not start with an HTTP/1.1 request is "unparsed".
"""

import json
import os
import re
import threading
from collections import Counter

REQUEST_LINE = re.compile(rb"^([A-Z]+) (\S+) HTTP/1\.[01]$")
TYPE = re.compile(rb'"@type"\s*:\s*"([A-Za-z]+)"')
# Longer headers or chunk lines are not HTTP from a JMAP client.
MAX_HEAD = 64 * 1024
# The User-Agent of urllib, which the Python test tools use. Header values are lower case here.
TEST_TOOL_AGENT = b"python-urllib/"
# The size of the start of a message that gives its "@type".
TYPE_PREFIX = 4096


def _path_key(target):
    """Return the first two segments of the path, without the query."""
    path = target.split(b"?", 1)[0].decode("latin-1")
    segments = [segment for segment in path.split("/") if segment][:2]
    return "/" + "/".join(segments)


class Totals:
    """The counts of all connections of one relay. Thread-safe."""

    def __init__(self):
        self._lock = threading.Lock()
        self._http = Counter()
        self._test_tools = Counter()
        self._messages = Counter()
        self._refused = Counter()
        self._accepted = 0
        self._ended = 0
        self._ended_not_reopened = 0
        self._reconnects = 0
        self._unparsed = 0

    def connection(self):
        return Connection(self)

    def _add_http(self, method, target, test_tool=False):
        with self._lock:
            counter = self._test_tools if test_tool else self._http
            counter[f"{method.decode('latin-1')} {_path_key(target)}"] += 1

    def _add_message(self, kind):
        with self._lock:
            self._messages[kind] += 1

    def _add_upgrade(self, status):
        with self._lock:
            if status == 101:
                self._accepted += 1
                if self._ended_not_reopened:
                    self._ended_not_reopened -= 1
                    self._reconnects += 1
            else:
                self._refused[str(status)] += 1

    def _add_websocket_end(self):
        with self._lock:
            self._ended += 1
            self._ended_not_reopened += 1

    def _add_unparsed(self):
        with self._lock:
            self._unparsed += 1

    def snapshot(self):
        with self._lock:
            api = sum(count for key, count in self._http.items()
                      if key.startswith("POST ") and "upload" not in key.lower())
            return {
                "http": dict(self._http),
                "http_api_requests": api,
                "test_tools": dict(self._test_tools),
                "websocket_upgrades": {"accepted": self._accepted, "refused": dict(self._refused)},
                "websocket_messages": dict(self._messages),
                "websocket_requests": self._messages.get("Request", 0),
                "websocket_connections_ended": self._ended,
                "websocket_reconnects": self._reconnects,
                "unparsed_connections": self._unparsed,
            }

    def write(self, path):
        """Replace the file at `path` with the counts, in one rename."""
        temporary = f"{path}.tmp"
        with open(temporary, "w", encoding="utf-8") as out:
            json.dump(self.snapshot(), out, indent=2, sort_keys=True)
        os.replace(temporary, path)


class Connection:
    """The parse state of one relayed TCP connection.

    Call `client` and `server` with the bytes of each direction, in order,
    and `end` once when the connection closes.
    """

    def __init__(self, totals):
        self._totals = totals
        self._buffer = b""
        # "head", "body", "chunk-size", "chunk-data", "trailer", "upgrade", "websocket", "off"
        self._state = "head"
        self._remaining = 0
        self._answer = b""
        self._message = None
        self._seen_request = False

    def client(self, data):
        if self._state == "off":
            return
        self._buffer += data
        while self._step():
            pass

    def server(self, data):
        if self._state != "upgrade":
            return
        self._answer += data
        if b"\r\n" not in self._answer:
            if len(self._answer) > MAX_HEAD:
                self._stop()
            return
        status_line = self._answer.split(b"\r\n", 1)[0].split()
        status = int(status_line[1]) if len(status_line) > 1 and status_line[1].isdigit() else 0
        self._answer = b""
        self._totals._add_upgrade(status)
        self._state = "websocket" if status == 101 else "head"
        while self._step():
            pass

    def end(self):
        if self._state == "websocket":
            self._totals._add_websocket_end()
        self._state = "off"
        self._buffer = b""

    def _stop(self):
        if not self._seen_request:
            self._totals._add_unparsed()
        self._state = "off"
        self._buffer = b""

    def _line(self):
        """Take one CRLF line from the buffer, or return None."""
        if b"\r\n" not in self._buffer:
            if len(self._buffer) > MAX_HEAD:
                self._stop()
            return None
        line, self._buffer = self._buffer.split(b"\r\n", 1)
        return line

    def _step(self):
        """Parse one unit of the buffer. Return False when more bytes are needed."""
        state = self._state
        if state == "head":
            return self._head()
        if state == "body":
            taken = min(self._remaining, len(self._buffer))
            self._buffer = self._buffer[taken:]
            self._remaining -= taken
            if self._remaining:
                return False
            self._state = "head"
            return True
        if state == "chunk-size":
            line = self._line()
            if line is None:
                return False
            try:
                size = int(line.split(b";", 1)[0].strip(), 16)
            except ValueError:
                self._stop()
                return False
            self._state, self._remaining = ("trailer", 0) if size == 0 else ("chunk-data", size + 2)
            return True
        if state == "chunk-data":
            taken = min(self._remaining, len(self._buffer))
            self._buffer = self._buffer[taken:]
            self._remaining -= taken
            if self._remaining:
                return False
            self._state = "chunk-size"
            return True
        if state == "trailer":
            line = self._line()
            if line is None:
                return False
            if line == b"":
                self._state = "head"
            return True
        if state == "websocket":
            return self._frame()
        return False

    def _head(self):
        if b"\r\n\r\n" not in self._buffer:
            if len(self._buffer) > MAX_HEAD or (self._buffer and not self._buffer[:1].isalpha()):
                self._stop()
            return False
        head, self._buffer = self._buffer.split(b"\r\n\r\n", 1)
        lines = head.split(b"\r\n")
        match = REQUEST_LINE.match(lines[0])
        if not match:
            self._stop()
            return False
        self._seen_request = True
        method, target = match.groups()
        headers = {}
        for line in lines[1:]:
            name, _, value = line.partition(b":")
            headers[name.strip().lower()] = value.strip().lower()
        test_tool = headers.get(b"user-agent", b"").startswith(TEST_TOOL_AGENT)
        self._totals._add_http(method, target, test_tool)
        if b"websocket" in headers.get(b"upgrade", b""):
            self._state = "upgrade"
            return False
        if b"chunked" in headers.get(b"transfer-encoding", b""):
            self._state = "chunk-size"
            return True
        length = headers.get(b"content-length", b"0")
        if not length.isdigit():
            self._stop()
            return False
        self._remaining = int(length)
        self._state = "body" if self._remaining else "head"
        return True

    def _frame(self):
        """Parse one client frame (RFC 6455 section 5.2)."""
        data = self._buffer
        if len(data) < 2:
            return False
        opcode = data[0] & 0x0F
        fin = bool(data[0] & 0x80)
        masked = bool(data[1] & 0x80)
        size = data[1] & 0x7F
        at = 2
        if size == 126:
            if len(data) < 4:
                return False
            size = int.from_bytes(data[2:4], "big")
            at = 4
        elif size == 127:
            if len(data) < 10:
                return False
            size = int.from_bytes(data[2:10], "big")
            at = 10
        mask = b""
        if masked:
            if len(data) < at + 4:
                return False
            mask = data[at:at + 4]
            at += 4
        if len(data) < at + size:
            return False
        payload = data[at:at + size]
        self._buffer = data[at + size:]
        if opcode in (1, 2):
            self._message = b""
        if opcode in (0, 1, 2) and self._message is not None:
            if len(self._message) < TYPE_PREFIX:
                start = payload[:TYPE_PREFIX - len(self._message)]
                self._message += _unmask(start, mask) if mask else start
            if fin:
                found = TYPE.search(self._message)
                self._totals._add_message(found.group(1).decode() if found else "other")
                self._message = None
        return True


def _unmask(data, mask):
    """XOR the start of a frame payload with the mask key of the frame."""
    key = (mask * (len(data) // 4 + 1))[:len(data)]
    return (int.from_bytes(data, "big") ^ int.from_bytes(key, "big")).to_bytes(len(data), "big")
