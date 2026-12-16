# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""A blind TCP relay: run.sh --live's loopback stand-in for jmap-mockd.

ci/gui-scenario/run.sh --live writes an account pointed at
127.0.0.1:<port>, the same shape jmap-mockd always answers on, so nothing
else in a scenario needs to know whether a mock or a real server is behind
it. This relay forwards raw bytes both ways to the real server named on the
command line. It does not parse HTTP, so a redirect, a chunked EventSource
stream and a session document that advertises an address the container
cannot reach (a server's own configured public hostname, unrelated to the
address this relay was told to dial) all pass through unexamined. The real
server's advertised apiUrl/downloadUrl/uploadUrl/eventSourceUrl therefore
never point back here on their own; run.sh sets JMAP_LIVE_SERVER_REBASE_URLS
for a --live run, so the client falls back to the dialled origin's own
scheme and authority, keeping only the path, the same mechanism the
`--features live-server` harness already uses for a server behind a tunnel.

With a count file, the relay also counts the JMAP requests per transport
(transport_count.py) and writes the counts to that file at each interval.
The relay still forwards each byte unchanged.

With a drop file, the relay can also simulate a dead network. While the
file exists, the relay silently discards the bytes of each open connection in
both directions and sends no close frame. When the file goes away, it resets
the connections that lost bytes, as a router that forgot them would. A
connection that a client opens during the drop waits, as a lost SYN would,
and goes on when the file goes away. A connection whose first request has the
User-Agent of Python urllib (the load generator and the checks of a scenario)
is not affected.

Run standalone:
`live_proxy.py <listen-port> <target-host> <target-port> [<count-file> [<drop-file>]]`.
"""

import os
import socket
import sys
import threading
import time

from fault_proxy import BUFSIZE, _shutdown
from transport_count import Totals


TEST_TOOL = b"Python-urllib"


class Drop:
    """The switch of a simulated network drop: a file that exists while it is on."""

    def __init__(self, path):
        self.path = path
        self.held = []
        self.lock = threading.Lock()
        self.was_on = False

    def on(self):
        return bool(self.path) and os.path.exists(self.path)

    def hold(self, sockets, state):
        """Mark a connection that loses bytes now, and remember it to reset it at the end.

        Return False when the drop is off. The check and the end of a drop use
        one lock, so no connection is held after its drop ended.
        """
        with self.lock:
            if state["lost"]:
                return True
            if not self.on():
                return False
            state["lost"] = True
            self.held.append(sockets)
            return True

    def watch(self, interval=0.2):
        while True:
            time.sleep(interval)
            held = []
            with self.lock:
                now = self.on()
                if self.was_on and not now:
                    held, self.held = self.held, []
            if self.was_on and not now:
                print(f"live_proxy: drop ends, {len(held)} connections reset", file=sys.stderr, flush=True)
                for sockets in held:
                    for sock in sockets:
                        _shutdown(sock)
            elif now and not self.was_on:
                print("live_proxy: drop begins", file=sys.stderr, flush=True)
            self.was_on = now


def _pump(src, dst, give, drop=None, exempt=None, sockets=None):
    """Forward the bytes from `src` to `dst`, and give each piece to `give`.

    During a drop, discard the bytes instead, unless `exempt` says that the
    connection belongs to a test tool. A connection that lost bytes discards
    all later bytes too, in both directions, until the drop end resets it.
    When `src` closes, close the write side of `dst`: a client must see that
    the server closed an idle connection.
    """
    try:
        while True:
            data = src.recv(BUFSIZE)
            if not data:
                # A close is lost in a drop, as bytes are. The drop end resets the connection.
                lost = exempt is not None and (exempt["lost"] or (
                    not exempt["state"] and drop is not None and drop.on() and drop.hold(sockets, exempt)))
                if not lost:
                    dst.shutdown(socket.SHUT_WR)
                return
            if exempt is not None and exempt["state"] is None and src is sockets[0]:
                exempt["state"] = TEST_TOOL in data
            if exempt is not None and exempt["lost"]:
                continue
            if drop is not None and not exempt["state"] and drop.on() and drop.hold(sockets, exempt):
                continue
            give(data)
            dst.sendall(data)
    except OSError:
        return


def _test_tool(conn):
    """Tell if the first bytes of a new connection are a request of a test tool."""
    conn.settimeout(2.0)
    try:
        return TEST_TOOL in conn.recv(BUFSIZE, socket.MSG_PEEK)
    except OSError:
        return False
    finally:
        conn.settimeout(None)


def _handle(conn, target_host, target_port, totals, drop=None):
    try:
        upstream = socket.create_connection((target_host, target_port))
    except OSError:
        _shutdown(conn)
        return
    if drop is not None and drop.on() and not _test_tool(conn):
        while drop.on():
            time.sleep(0.2)
    counted = totals.connection()
    lock = threading.Lock()
    exempt = {"state": None, "lost": False}
    sockets = (conn, upstream)

    def give(side):
        def locked(data):
            with lock:
                side(data)
        return locked

    to_upstream = threading.Thread(
        target=_pump, args=(conn, upstream, give(counted.client), drop, exempt, sockets), daemon=True)
    to_client = threading.Thread(
        target=_pump, args=(upstream, conn, give(counted.server), drop, exempt, sockets), daemon=True)
    to_upstream.start()
    to_client.start()
    to_upstream.join()
    to_client.join()
    with lock:
        counted.end()
    _shutdown(conn)
    _shutdown(upstream)


def _write_counts(totals, path, interval):
    while True:
        time.sleep(interval)
        try:
            totals.write(path)
        except OSError:
            pass


def serve(listen_port, target_host, target_port, count_path=None, interval=5.0, drop_path=None):
    totals = Totals()
    drop = Drop(drop_path) if drop_path else None
    if drop:
        threading.Thread(target=drop.watch, daemon=True).start()
    if count_path:
        threading.Thread(target=_write_counts, args=(totals, count_path, interval), daemon=True).start()
    server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    server.bind(("127.0.0.1", listen_port))
    server.listen(16)
    while True:
        conn, _ = server.accept()
        threading.Thread(target=_handle, args=(conn, target_host, target_port, totals, drop), daemon=True).start()


if __name__ == "__main__":
    serve(int(sys.argv[1]), sys.argv[2], int(sys.argv[3]),
          sys.argv[4] if len(sys.argv) > 4 else None, drop_path=sys.argv[5] if len(sys.argv) > 5 else None)
