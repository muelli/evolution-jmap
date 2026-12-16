# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Tests of the drop switch of live_proxy.py.

Run: python3 -m unittest discover -s ci/gui-scenario -p 'test_*.py'
"""

import os
import socket
import tempfile
import threading
import time
import unittest

import live_proxy


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def echo_server(port):
    server = socket.socket()
    server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    server.bind(("127.0.0.1", port))
    server.listen(8)

    def serve(conn):
        while True:
            data = conn.recv(4096)
            if not data:
                return
            conn.sendall(data)

    def accept():
        while True:
            conn, _ = server.accept()
            threading.Thread(target=serve, args=(conn,), daemon=True).start()

    threading.Thread(target=accept, daemon=True).start()


class DropTest(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.drop = os.path.join(self.directory.name, "relay-drop")
        target, self.port = free_port(), free_port()
        echo_server(target)
        threading.Thread(
            target=live_proxy.serve,
            args=(self.port, "127.0.0.1", target, os.path.join(self.directory.name, "t.json")),
            kwargs={"drop_path": self.drop},
            daemon=True,
        ).start()
        for _ in range(50):
            try:
                socket.create_connection(("127.0.0.1", self.port)).close()
                break
            except OSError:
                time.sleep(0.1)

    def connect(self):
        conn = socket.create_connection(("127.0.0.1", self.port))
        conn.settimeout(1.0)
        self.addCleanup(conn.close)
        return conn

    def ask(self, conn, data):
        conn.sendall(data)
        return conn.recv(4096)

    def test_traffic_is_discarded_during_a_drop_and_the_connection_is_reset_after(self):
        conn = self.connect()
        self.assertEqual(self.ask(conn, b"GET one"), b"GET one")
        open(self.drop, "w").close()
        time.sleep(0.5)
        conn.sendall(b"GET two")
        with self.assertRaises(socket.timeout):
            conn.recv(4096)
        os.remove(self.drop)
        time.sleep(1)
        try:
            self.assertEqual(conn.recv(4096), b"")
        except ConnectionResetError:
            pass

    def test_a_connection_that_lost_bytes_forwards_nothing_after_the_drop(self):
        conn = self.connect()
        self.assertEqual(self.ask(conn, b"GET one"), b"GET one")
        open(self.drop, "w").close()
        time.sleep(0.5)
        conn.sendall(b"GET two")
        time.sleep(0.5)
        os.remove(self.drop)
        # A TCP stream has no holes: the bytes after the lost ones must not arrive.
        conn.sendall(b"GET three")
        try:
            self.assertEqual(conn.recv(4096), b"")
        except ConnectionResetError:
            pass

    def test_a_connection_that_lost_nothing_survives_the_drop(self):
        conn = self.connect()
        self.assertEqual(self.ask(conn, b"GET one"), b"GET one")
        open(self.drop, "w").close()
        time.sleep(0.5)
        os.remove(self.drop)
        time.sleep(1)
        self.assertEqual(self.ask(conn, b"GET two"), b"GET two")

    def test_a_connection_of_a_test_tool_is_not_dropped(self):
        open(self.drop, "w").close()
        time.sleep(0.5)
        conn = self.connect()
        request = b"GET / HTTP/1.1\r\nUser-Agent: Python-urllib/3.12\r\n\r\n"
        self.assertEqual(self.ask(conn, request), request)

    def test_a_new_connection_waits_during_a_drop_and_goes_on_after(self):
        open(self.drop, "w").close()
        time.sleep(0.5)
        conn = self.connect()
        request = b"GET / HTTP/1.1\r\nUser-Agent: Evolution\r\n\r\n"
        conn.sendall(request)
        with self.assertRaises(socket.timeout):
            conn.recv(4096)
        os.remove(self.drop)
        conn.settimeout(3.0)
        self.assertEqual(conn.recv(4096), request)


if __name__ == "__main__":
    unittest.main()
