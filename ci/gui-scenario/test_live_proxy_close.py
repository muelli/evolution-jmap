# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Tests of how live_proxy.py passes on the close of one side.

Run: python3 -m unittest discover -s ci/gui-scenario -p 'test_*.py'
"""

import os
import socket
import tempfile
import threading
import time
import unittest

import live_proxy
from test_live_proxy_drop import free_port


class CloseTest(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.drop = os.path.join(self.directory.name, "relay-drop")
        self.server = socket.socket()
        self.server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.server.bind(("127.0.0.1", 0))
        self.server.listen(8)
        self.addCleanup(self.server.close)
        self.port = free_port()
        threading.Thread(
            target=live_proxy.serve,
            args=(self.port, "127.0.0.1", self.server.getsockname()[1], os.path.join(self.directory.name, "t.json")),
            kwargs={"drop_path": self.drop},
            daemon=True,
        ).start()
        for _ in range(50):
            try:
                socket.create_connection(("127.0.0.1", self.port)).close()
                self.server.accept()[0].close()
                break
            except OSError:
                time.sleep(0.1)

    def pair(self):
        """Return the client side and the server side of one relayed connection."""
        client = socket.create_connection(("127.0.0.1", self.port))
        client.settimeout(1.0)
        self.addCleanup(client.close)
        served, _ = self.server.accept()
        served.settimeout(1.0)
        self.addCleanup(served.close)
        client.sendall(b"GET / HTTP/1.1\r\n\r\n")
        self.assertEqual(served.recv(4096), b"GET / HTTP/1.1\r\n\r\n")
        served.sendall(b"answer")
        self.assertEqual(client.recv(4096), b"answer")
        return client, served

    def test_the_client_sees_that_the_server_closed_an_idle_connection(self):
        client, served = self.pair()
        served.close()
        self.assertEqual(client.recv(4096), b"", "the relay must pass on the close of the server")

    def test_the_server_sees_that_the_client_closed_the_connection(self):
        client, served = self.pair()
        client.close()
        self.assertEqual(served.recv(4096), b"", "the relay must pass on the close of the client")

    def test_a_close_during_a_drop_does_not_reach_the_client_before_the_drop_ends(self):
        client, served = self.pair()
        open(self.drop, "w").close()
        time.sleep(0.5)
        served.close()
        with self.assertRaises(socket.timeout):
            client.recv(4096)
        os.remove(self.drop)
        client.settimeout(3.0)
        try:
            self.assertEqual(client.recv(4096), b"")
        except ConnectionResetError:
            pass


if __name__ == "__main__":
    unittest.main()
