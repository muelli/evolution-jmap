# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Tests of transport_count.py and of the count file of live_proxy.py.

Run: python3 -m unittest discover -s ci/gui-scenario -p 'test_*.py'
"""

import json
import os
import random
import socket
import struct
import tempfile
import threading
import time
import unittest

import live_proxy
from transport_count import Totals


def frame(payload, opcode=1, fin=True, mask=b"\x11\x22\x33\x44"):
    """Return one masked client frame (RFC 6455 section 5.2)."""
    head = bytes([(0x80 if fin else 0) | opcode])
    size = len(payload)
    if size < 126:
        head += bytes([0x80 | size])
    elif size < 1 << 16:
        head += bytes([0x80 | 126]) + struct.pack(">H", size)
    else:
        head += bytes([0x80 | 127]) + struct.pack(">Q", size)
    masked = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
    return head + mask + masked


def request(body):
    return json.dumps({"@type": "Request", "using": [], "methodCalls": [], "pad": body}).encode()


UPGRADE = (b"GET /jmap/ws HTTP/1.1\r\nHost: x\r\nConnection: Upgrade\r\n"
           b"Upgrade: websocket\r\nSec-WebSocket-Protocol: jmap\r\n\r\n")
ACCEPTED = b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\r\n"


def post(path, body=b"{}"):
    return (f"POST {path} HTTP/1.1\r\nHost: x\r\nContent-Length: {len(body)}\r\n\r\n").encode() + body


def feed(connection, client=b"", server=b"", rng=None):
    """Give the bytes to the connection in random small pieces."""
    rng = rng or random.Random(7)
    for data, side in ((client, connection.client), (server, connection.server)):
        at = 0
        while at < len(data):
            step = rng.randint(1, 9)
            side(data[at:at + step])
            at += step


class CountTest(unittest.TestCase):
    def setUp(self):
        self.totals = Totals()

    def test_http_requests_on_one_connection_are_counted_by_path(self):
        connection = self.totals.connection()
        feed(connection, client=post("/jmap/", b'{"using":[]}') + post("/jmap/")
             + b"GET /jmap/session HTTP/1.1\r\nHost: x\r\n\r\n"
             + post("/jmap/upload/a1/", b"x" * 300))
        connection.end()
        counts = self.totals.snapshot()
        self.assertEqual(counts["http"], {"POST /jmap": 2, "GET /jmap/session": 1, "POST /jmap/upload": 1})
        self.assertEqual(counts["http_api_requests"], 2)
        self.assertEqual(counts["websocket_requests"], 0)

    def test_requests_of_the_python_test_tools_are_not_counted_as_evolution_requests(self):
        connection = self.totals.connection()
        tool = (b"POST /jmap/ HTTP/1.1\r\nHost: x\r\nUser-Agent: Python-urllib/3.13\r\n"
                b"Content-Length: 2\r\n\r\n{}")
        session = b"GET /jmap/session HTTP/1.1\r\nUser-Agent: Python-urllib/3.13\r\n\r\n"
        evolution = (b"POST /jmap/ HTTP/1.1\r\nHost: x\r\nUser-Agent: ureq/3.1.2\r\n"
                     b"Content-Length: 2\r\n\r\n{}")
        feed(connection, client=tool + session + evolution + tool)
        connection.end()
        counts = self.totals.snapshot()
        self.assertEqual(counts["http"], {"POST /jmap": 1})
        self.assertEqual(counts["http_api_requests"], 1)
        self.assertEqual(counts["test_tools"], {"POST /jmap": 2, "GET /jmap/session": 1})

    def test_a_chunked_body_does_not_hide_the_next_request(self):
        connection = self.totals.connection()
        chunked = (b"POST /jmap/ HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n"
                   b"5\r\nhello\r\n3;ext=1\r\nabc\r\n0\r\nTrailer: x\r\n\r\n")
        feed(connection, client=chunked + post("/jmap/"))
        self.assertEqual(self.totals.snapshot()["http_api_requests"], 2)

    def test_websocket_frames_after_the_upgrade_are_counted_by_type(self):
        connection = self.totals.connection()
        connection.client(UPGRADE)
        connection.server(ACCEPTED)
        frames = (frame(request("")) + frame(request("y" * 200)) + frame(request("z" * 70000))
                  + frame(b'{"@type":"WebSocketPushEnable","dataTypes":null}')
                  + frame(b"", opcode=9) + frame(b"\x03\xe8", opcode=8))
        feed(connection, client=frames)
        connection.end()
        counts = self.totals.snapshot()
        self.assertEqual(counts["websocket_upgrades"], {"accepted": 1, "refused": {}})
        self.assertEqual(counts["websocket_messages"], {"Request": 3, "WebSocketPushEnable": 1})
        self.assertEqual(counts["websocket_requests"], 3)
        self.assertEqual(counts["http"], {"GET /jmap/ws": 1})
        self.assertEqual(counts["http_api_requests"], 0)
        self.assertEqual(counts["websocket_connections_ended"], 1)

    def test_a_fragmented_message_counts_once(self):
        connection = self.totals.connection()
        connection.client(UPGRADE)
        connection.server(ACCEPTED)
        body = request("q" * 50)
        feed(connection, client=frame(body[:10], fin=False) + frame(b"", opcode=10)
             + frame(body[10:30], opcode=0, fin=False) + frame(body[30:], opcode=0))
        self.assertEqual(self.totals.snapshot()["websocket_requests"], 1)

    def test_a_refused_upgrade_is_counted_with_its_status(self):
        connection = self.totals.connection()
        connection.client(UPGRADE)
        feed(connection, server=b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
        connection.client(post("/jmap/"))
        counts = self.totals.snapshot()
        self.assertEqual(counts["websocket_upgrades"], {"accepted": 0, "refused": {"404": 1}})
        self.assertEqual(counts["http_api_requests"], 1)

    def test_a_new_websocket_after_one_ended_is_a_reconnect(self):
        for _ in range(2):
            first = self.totals.connection()
            first.client(UPGRADE)
            first.server(ACCEPTED)
        self.assertEqual(self.totals.snapshot()["websocket_reconnects"], 0)
        first.end()
        again = self.totals.connection()
        again.client(UPGRADE)
        again.server(ACCEPTED)
        counts = self.totals.snapshot()
        self.assertEqual(counts["websocket_upgrades"]["accepted"], 3)
        self.assertEqual(counts["websocket_reconnects"], 1)

    def test_an_end_before_the_upgrade_answer_is_not_a_websocket_end(self):
        connection = self.totals.connection()
        connection.client(UPGRADE)
        connection.end()
        self.assertEqual(self.totals.snapshot()["websocket_connections_ended"], 0)

    def test_bytes_that_are_not_http_are_counted_as_unparsed(self):
        connection = self.totals.connection()
        feed(connection, client=b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n" + post("/jmap/"))
        counts = self.totals.snapshot()
        self.assertEqual(counts["unparsed_connections"], 1)
        self.assertEqual(counts["http"], {})

    def test_a_long_path_keeps_two_segments_and_no_query(self):
        connection = self.totals.connection()
        connection.client(b"GET /jmap/download/a1/blob-77/x.eml?accept=y HTTP/1.1\r\n\r\n")
        self.assertEqual(self.totals.snapshot()["http"], {"GET /jmap/download": 1})


class _Upstream:
    """A server that answers each HTTP request with an empty JSON object."""

    def __init__(self):
        self.sock = socket.socket()
        self.sock.bind(("127.0.0.1", 0))
        self.sock.listen(4)
        self.port = self.sock.getsockname()[1]
        threading.Thread(target=self._accept, daemon=True).start()

    def _accept(self):
        while True:
            try:
                conn, _ = self.sock.accept()
            except OSError:
                return
            threading.Thread(target=self._serve, args=(conn,), daemon=True).start()

    @staticmethod
    def _serve(conn):
        data = b""
        while True:
            chunk = conn.recv(4096)
            if not chunk:
                conn.close()
                return
            data += chunk
            while b"\r\n\r\n" in data:
                head, data = data.split(b"\r\n\r\n", 1)
                size = 0
                for line in head.split(b"\r\n"):
                    if line.lower().startswith(b"content-length:"):
                        size = int(line.split(b":")[1])
                while len(data) < size:
                    data += conn.recv(4096)
                data = data[size:]
                conn.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")


class RelayTest(unittest.TestCase):
    def test_the_relay_writes_the_counts_to_its_count_file(self):
        upstream = _Upstream()
        # The relay thread goes on, and can write a file during the cleanup.
        with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as directory:
            path = os.path.join(directory, "transport.json")
            listen = socket.socket()
            listen.bind(("127.0.0.1", 0))
            port = listen.getsockname()[1]
            listen.close()
            threading.Thread(target=live_proxy.serve,
                             args=(port, "127.0.0.1", upstream.port, path, 0.05), daemon=True).start()
            deadline = time.monotonic() + 10
            while True:
                try:
                    client = socket.create_connection(("127.0.0.1", port))
                    client.settimeout(10)
                    break
                except OSError:
                    if time.monotonic() > deadline:
                        raise
                    time.sleep(0.05)
            for _ in range(2):
                client.sendall(post("/jmap/"))
                self.assertTrue(client.recv(4096).startswith(b"HTTP/1.1 200"))
            client.close()
            counts = {}
            while time.monotonic() < deadline and counts.get("http_api_requests") != 2:
                time.sleep(0.05)
                try:
                    with open(path, encoding="utf-8") as count_file:
                        counts = json.load(count_file)
                except (OSError, ValueError):
                    pass
            self.assertEqual(counts.get("http_api_requests"), 2)
            self.assertEqual(counts.get("http"), {"POST /jmap": 2})


if __name__ == "__main__":
    unittest.main()
