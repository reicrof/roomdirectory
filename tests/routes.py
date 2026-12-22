"""Real game QUIC through the Rust rendezvous, including forced loss and resume."""
import argparse
from collections import Counter
from contextlib import ExitStack, closing
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import re
import secrets
import socket
import subprocess
import tempfile
import threading
import time

from fieldwork import HOST, expect, stop
from passwords import forward


def probe_only(stack, sock, host_port):
    """A broken advertised path passes tiny probes but drops initial QUIC."""
    target = (HOST, host_port)
    done = threading.Event()
    dropped = threading.Event()
    sock.settimeout(.1)

    def run():
        client = None
        while not done.is_set():
            try:
                packet, peer = sock.recvfrom(65535)
            except socket.timeout:
                continue
            if peer == target:
                if client and packet.startswith(b"FWP1"):
                    sock.sendto(packet, client)
            elif packet.startswith(b"FWP0"):
                client = peer
                sock.sendto(packet, target)
            elif peer == client and len(packet) >= 1200:
                dropped.set()

    worker = threading.Thread(target=run)
    worker.start()
    stack.callback(worker.join)
    stack.callback(done.set)
    return dropped


def check(directory, arena, root, stack, scenario, shared):
    # The host is both a TLS server for players and a client of a separately
    # authenticated directory. A shared transport must preserve both identities.
    cert, key = root / "game.pem", root / "game.key"
    ca = root / "roots.pem"
    for name, san in [("directory", "DNS:directory.test"), ("game", f"IP:{HOST}")]:
        subprocess.run([
            "openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1",
            "-nodes", "-days", "1", "-subj", f"/CN={name}.test",
            "-addext", f"subjectAltName={san}", "-keyout", root / f"{name}.key",
            "-out", root / f"{name}.pem",
        ], check=True, timeout=10)
    ca.write_bytes((root / "directory.pem").read_bytes() + cert.read_bytes())

    def reserve(kind=socket.SOCK_DGRAM, addr=HOST, port=0):
        sock = stack.enter_context(socket.socket(socket.AF_INET, kind))
        sock.bind((addr, port))
        return sock, sock.getsockname()[1]

    udp, port = reserve()
    broker, relay_port = (udp, port) if shared else reserve()
    tcp, admin_port = reserve(socket.SOCK_STREAM)
    keys = {name: secrets.token_hex(32) for name in ("admin", "pine", "lake", "pool")}
    for name, secret in keys.items():
        (root / f"{name}.secret").write_text(secret + "\n")
    pine, lake, pool = reserve(), reserve(), reserve()
    # LAKE advertises a silent port, so auto must leave the direct path.
    blocked_port, silent = reserve()
    config = root / "directory.toml"
    config.write_text(f"""
listen = '{HOST}:{port}'
relay_port = {relay_port}
certificate = 'directory.pem'
private_key = 'directory.key'
[admin]
listen = '{HOST}:{admin_port}'
token_file = 'admin.secret'
[[rooms]]
name = 'IMN0'
alias = 'PINE'
host = '{HOST}'
port = {pine[1]}
key_file = 'pine.secret'
[[rooms]]
name = 'IMN1'
alias = 'LAKE'
host = '{HOST}'
port = {silent}
key_file = 'lake.secret'
[[rooms]]
on_demand = true
host = '{HOST}'
port = {pool[1]}
key_file = 'pool.secret'
""")

    def start(*args, secret=None):
        env = os.environ.copy()
        env.pop("FW_ROOM_PASSWORD", None)
        if secret:
            env["FW_ROOM_KEY"] = secret
        process = subprocess.Popen(args, cwd=root, env=env, stdout=subprocess.PIPE, bufsize=0)
        stack.callback(stop, process)
        return process

    def discovery(addr=HOST, ctrl=port):
        return ["--ca", ca, "--directory", addr, "--directory-name", "directory.test",
                "--directory-port", str(ctrl)]

    def host(slot, name):
        sock, listen = slot
        sock.close()
        server = start(arena, "--server", "--bind", HOST, "--port", str(listen),
                       "--cert", cert, "--key", key, *discovery(), "--route", "auto",
                       "--seconds", "60", secret=keys[name])
        expect(server, f"LISTEN {listen}")
        if name != "pool":
            expect(server, f"ROOM {name.upper()}")
        return server

    def join(server, name, mode, seconds=7, via=None):
        target = ["--code", name] if name else ["--create"]
        client = start(arena, "--bot", *(via or discovery()), *target, "--route", mode,
                       "--seconds", str(seconds))
        if not name:
            code = expect(client, r"ROOM ([A-Z]{4})")[1]
            expect(server, f"ROOM {code}")
        peer = int(expect(client, r"PLAYER (\d+) joined")[1])
        expect(server, f"JOIN {peer}")
        return client, peer

    def status():
        with closing(HTTPConnection(HOST, admin_port, timeout=4)) as conn:
            conn.request("GET", "/api/status", headers={"Authorization": "Bearer " + keys["admin"]})
            response = conn.getresponse()
            assert response.status == 200, response.status
            return json.loads(response.read())

    def verify(expected, *, joins=None):
        totals = Counter(path for room in expected for path in room.values())
        if joins is None:
            joins = totals
        deadline = time.monotonic() + 6
        while True:
            state = status()
            rooms = [room["players"] for room in state["rooms"]]
            if all(group is not None for group in rooms):
                actual = [{p["peer"]: p["path"] for p in group} for group in rooms]
                if actual == expected and all(isinstance(p["ping_ms"], (float, int))
                                              and p["ping_ms"] >= 0 for g in rooms for p in g):
                    for path in ("direct", "punch", "relay"):
                        count = totals[path]
                        assert state["paths"][path] == dict(active=count, joins=joins.get(path, 0)), state["paths"]
                    print("PASS  Confirmed peer routes, game RTTs and join totals", rooms, flush=True)
                    return
            if time.monotonic() > deadline:
                raise TimeoutError((expected, rooms, state["paths"]))
            time.sleep(.25)

    def finish(client, reconnects=0):
        out, _ = client.communicate(timeout=12)
        if (client.returncode or not re.search(rb"STATS ticks=[1-9]\d* ", out)
                or f"reconnects={reconnects} ".encode() not in out):
            raise AssertionError((client.args, client.returncode, out))

    udp.close()
    if not shared:
        broker.close()
    tcp.close()
    expect(start(directory, config), "DIRECTORY READY.*")
    a, b, c = host(pine, "pine"), host(lake, "lake"), host(pool, "pool")
    # Waiting servers don't print ROOM until CREATE. Wait for their first
    # heartbeat, even when the other servers have already announced aliases.
    verify([{}, {}, {}])
    if scenario == "full":
        clients = [join(a, "PINE", "relay", 11) for _ in range(16)]
        verify([{peer: "relay" for _, peer in clients}, {}, {}])
        for player, _ in clients:
            finish(player)
        verify([{}, {}, {}], joins={"relay": 16})
        print("PASS  All 16 seats relayed through one game socket")
    elif scenario == "outage":
        # Put the player behind a second loopback IP. The directory observes
        # different, non-public IPs, so no punch candidate may be disclosed.
        addr = "127.0.0.2"
        control, ctrl = reserve(addr=addr, port=port if shared else 0)
        blocked = forward(stack, control, port)
        if not shared:
            relay, _ = reserve(addr=addr, port=relay_port)
            blocked = forward(stack, relay, relay_port)
        dropped = probe_only(stack, blocked_port, lake[1])
        player, peer = join(b, "LAKE", "auto", 15, discovery(addr, ctrl))
        assert dropped.is_set(), "Direct QUIC never reached the simulated black hole"
        verify([{}, {peer: "relay"}, {}])
        blocked.set()
        time.sleep(4.2)
        verify([{}, {}, {}], joins={"relay": 1})
        blocked.clear()
        expect(player, f"PLAYER {peer} resumed")
        verify([{}, {peer: "relay"}, {}])
        finish(player, 1)
        print("PASS  Automatic relay fallback and same-seat resume after a UDP outage")
    else:
        clients, expected = [], [{}, {}, {}]
        for index, server, code, mode, path in [
            (0, a, "PINE", "auto", "direct"), (0, a, "PINE", "punch", "punch"),
            (0, a, "PINE", "relay", "relay"), (0, a, "PINE", "relay", "relay"),
            (1, b, "LAKE", "auto", "punch"), (2, c, None, "relay", "relay"),
        ]:
            player, peer = join(server, code, mode)
            expected[index][peer] = path
            clients.append(player)
        verify(expected)
        for player in clients:
            finish(player)
        verify([{}, {}, {}], joins={"direct": 1, "punch": 2, "relay": 3})
        print("PASS  Mixed direct, punched and relayed clients across three games")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("arena", type=Path)
    parser.add_argument("--outage", action="store_true", help="Also test fallback/resume using 127.0.0.2")
    parser.add_argument("--full", action="store_true", help="Also relay 16 simultaneous players")
    parser.add_argument("--shared-port", action="store_true", help="Share one UDP port for QUIC and relay")
    args = parser.parse_args()
    os.umask(0o077)
    scenarios = ["mixed"]
    if args.outage:
        scenarios.append("outage")
    if args.full:
        scenarios.append("full")
    for scenario in scenarios:
        with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
            check(args.directory.resolve(), args.arena.resolve(), Path(tmp).resolve(), stack, scenario, args.shared_port)
