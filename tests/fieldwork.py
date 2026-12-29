"""Run a real headless match without the admin panel, plus shared loopback helpers."""
import argparse
from collections import Counter
from contextlib import ExitStack, closing, contextmanager
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import re
import secrets
import select
import socket
import subprocess
import tempfile
import threading
import time


HOST = "127.0.0.1"


def stop(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=3)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
    process.stdout.close()
    if process.stderr:
        process.stderr.close()


def expect(process, pattern):
    if not select.select([process.stdout], [], [], 8)[0]:
        raise TimeoutError(f"Waiting for {pattern!r} from {process.args}")
    line = process.stdout.readline().decode().strip()
    match = re.fullmatch(pattern, line)
    if not match:
        raise AssertionError(f"Expected {pattern!r}, got {line!r} from {process.args}")
    return match


def finish(child, resumes=0, *, timeout=14):
    out, err = child.communicate(timeout=timeout)
    stats = {k: int(v) for k, v in re.findall(r"(\w+)=(\d+)", out.decode())}
    assert not child.returncode and stats.get("ticks") and stats["reconnects"] == resumes, (child.args, out, err)
    return stats


def parser(description):
    cli = argparse.ArgumentParser(description=description)
    cli.add_argument("directory", type=Path)
    cli.add_argument("concourse", type=Path)
    return cli


@contextmanager
def run(args, **options):
    os.umask(0o077)
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        yield Match(args, Path(tmp).resolve(), stack, **options)


class Match:
    def __init__(self, args, root, stack, *, admin=True, split=False, limit=2, idle=None, persist_codes=False):
        self.directory = args.directory.resolve()
        self.root, self.stack = root, stack
        # Each game starts without inherited Fieldwork credentials or launch flags.
        self.env = {key: value for key, value in os.environ.items() if not key.startswith("FW_")}
        cert = root / "directory.pem"
        subprocess.run([
            "openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1",
            "-nodes", "-days", "1", "-subj", "/CN=directory.test",
            "-addext", "subjectAltName=DNS:directory.test", "-keyout", root / "directory.key", "-out", cert,
        ], check=True, timeout=10)

        udp, self.port = self.reserve()
        self.game_command = [args.concourse.resolve(), "--multiplayer"]
        self.discovery = [*self.game_command, "--directory", HOST,
                          "--directory-port", str(self.port),
                          "--directory-name", "directory.test", "--ca", cert]
        listeners = [udp]
        config = f"""listen = '{HOST}:{self.port}'
room_limit = {limit}
certificate = 'directory.pem'
private_key = 'directory.key'
"""
        self.relay_port = self.port
        if split:
            relay, self.relay_port = self.reserve()
            listeners.append(relay)
            config += f"relay_port = {self.relay_port}\n"
        if idle is not None:
            config += f"idle_s = {idle}\n"
        if admin:
            tcp, self.admin_port = self.reserve(kind=socket.SOCK_STREAM)
            listeners.append(tcp)
            self.token = secrets.token_hex(32)
            (root / "admin.secret").write_text(self.token + "\n")
            config += f"""[admin]
listen = '{HOST}:{self.admin_port}'
token_file = 'admin.secret'
"""
            if persist_codes:
                config += "code_mode_file = 'codes'\n"
        self.config = root / "directory.toml"
        self.config.write_text(config)
        for sock in listeners:
            sock.close()
        self.launch()
        if admin:
            initial = self.status()
            assert not initial["rooms"] and initial["passwords_enabled"]
            assert initial["hosting"] == dict(enabled=True, limit=limit, active=0, reserved=0)

    def reserve(self, addr=HOST, port=0, kind=socket.SOCK_DGRAM):
        sock = self.stack.enter_context(socket.socket(socket.AF_INET, kind))
        sock.bind((addr, port))
        return sock, sock.getsockname()[1]

    def forward(self, addr=HOST, port=0, target=None):
        """Forward one client's UDP traffic until the test blocks it."""
        sock, local_port = self.reserve(addr, port)
        blocked, done = threading.Event(), threading.Event()
        server = (HOST, target or self.port)
        sock.settimeout(.1)

        def pump():
            client = None
            while not done.is_set():
                try:
                    packet, peer = sock.recvfrom(65535)
                except socket.timeout:
                    continue
                if blocked.is_set():
                    continue
                if peer == server:
                    if client:
                        sock.sendto(packet, client)
                else:
                    client = peer
                    sock.sendto(packet, server)

        worker = threading.Thread(target=pump)
        worker.start()
        self.stack.callback(worker.join)
        self.stack.callback(done.set)
        return blocked, local_port

    def remote(self):
        """Use a second non-public address, so the directory cannot offer a punch candidate."""
        addr = "127.0.0.2"
        blocked, _ = self.forward(addr, self.port)
        if self.relay_port != self.port:
            blocked, _ = self.forward(addr, self.relay_port, self.relay_port)
        return blocked, ("--directory", addr)

    def launch(self):
        self.service = self.start([self.directory, self.config])
        expect(self.service, "DIRECTORY READY.*")

    def start(self, args, *, password=None, stderr=None):
        env = self.env.copy()
        if password is not None:
            env["FW_ROOM_PASSWORD"] = password
        if args[0] == self.game_command[0]:
            # Concurrent hosts must never contend for the same replay store.
            env["FW_REPLAY_PREFIX"] = str(self.root / ("match-" + secrets.token_hex(8)))
        child = subprocess.Popen(args, cwd=self.root, env=env, stdout=subprocess.PIPE, stderr=stderr, bufsize=0)
        self.stack.callback(stop, child)
        return child

    def game(self, *args, seconds=60, **options):
        return self.start([*self.discovery, *args, "--seconds", str(seconds)], **options)

    def refused(self, reason, *args, password=None):
        child = self.game("--bot", *args, password=password, stderr=subprocess.PIPE, seconds=3)
        out, err = child.communicate(timeout=8)
        assert password is None or password.encode() not in out + err
        assert child.returncode and reason.lower().encode() in err.lower(), (reason, out, err)
        assert b"ROOM " not in out and b"PLAYER " not in out, out

    def capacity(self):
        return int(subprocess.check_output([*self.game_command, "--max-players"],
                                           cwd=self.root, env=self.env, timeout=10))

    def fill(self, host, code, guests, *args):
        # The listing, joins and overflow check all use one IP. Split the
        # attempts across the directory's 10-second rate-limit windows.
        clients = []
        deadline = time.monotonic() + self.fill_seconds(guests)
        for i in range(guests):
            if i and i % 30 == 0:
                time.sleep(10.5)
            seconds = max(8, int(deadline - time.monotonic()))
            clients.append(self.join(host, code, i + 1, *args, "--route", "relay", seconds=seconds))
        self.verify({code: {c: "relay" for c in range(1, guests + 1)}}, joins={"relay": guests})
        self.refused("Room full", "--code", code)
        return clients

    @staticmethod
    def fill_seconds(guests):
        return 12 + guests // 2 + 11 * ((guests - 1) // 30)

    def join(self, host, code, seat, *args, seconds=6, password=None):
        child = self.game("--bot", "--code", code.lower(), *args, seconds=seconds, password=password)
        joined = int(expect(child, r"PLAYER (\d+) joined")[1])
        assert seat is None or joined == seat, (seat, joined)
        if host is not None:
            expect(host, f"JOIN {joined}")
        return child

    def status(self, path="/api/status", *, body=None, status=200, auth=True, origin=None):
        headers = {"Authorization": "Bearer " + (self.token if auth is True else auth)} if auth else {}
        if body is not None:
            headers.update({"Origin": origin or f"http://{HOST}:{self.admin_port}", "Content-Type": "application/json"})
            body = json.dumps(body)
        with closing(HTTPConnection(HOST, self.admin_port, timeout=5)) as conn:
            conn.request("GET" if body is None else "POST", path, body, headers)
            response = conn.getresponse()
            data = response.read()
        assert response.status == status, (path, status, response.status)
        assert "no-store" in response.getheader("Cache-Control", "")
        assert response.getheader("X-Content-Type-Options") == "nosniff"
        assert self.token.encode() not in data and self.token not in str(response.headers)
        assert b"argon2" not in data
        if not path.startswith("/api/"):
            assert "frame-ancestors 'none'" in response.getheader("Content-Security-Policy", "")
            assert data.strip()
        elif status == 200:
            assert response.headers.get_content_type() == "application/json"
            return json.loads(data)
        elif status == 401:
            assert response.getheader("WWW-Authenticate") == "Bearer"
            assert b'"rooms"' not in data

    def change(self, state, action, *, status=200, auth=True, origin=None, **fields):
        body = dict(instance=state["instance"], revision=state["revision"], **fields)
        return self.status("/api/" + action, body=body, status=status, auth=auth, origin=origin)

    def wait_for(self, description, ready, timeout=8):
        deadline = time.monotonic() + timeout
        while True:
            state = self.status()
            if ready(state):
                return state
            if time.monotonic() >= deadline:
                raise TimeoutError((description, state["hosting"], state["rooms"], state["paths"]))
            time.sleep(.15)

    def verify(self, expected, timeout=6, *, joins=None):
        """Match all rooms and reported peer routes, optionally including RTTs and cumulative joins."""
        if joins is not None:
            totals = Counter(path for group in expected.values() for path in group.values())
            counts = {path: dict(active=totals[path], joins=joins.get(path, 0)) for path in ("direct", "punch", "relay")}

        def ready(state):
            rooms = state["rooms"]
            if any(not r["online"] or r["players"] is None for r in rooms):
                return False
            actual = {r["name"]: {p["peer"]: p["path"] for p in r["players"]} for r in rooms}
            if expected != actual or len(rooms) != len(expected):
                return False
            if joins is None:
                return True
            if state["paths"] != dict(counts, reporting=len(expected)):
                return False
            return all(isinstance(p["ping_ms"], (float, int)) and p["ping_ms"] >= 0
                       for r in rooms for p in r["players"])

        state = self.wait_for(expected, ready, timeout)
        hosting = state["hosting"]
        assert hosting["active"] == len(expected) and hosting["reserved"] == 0
        ids = {r["id"] for r in state["rooms"]}
        assert len(ids) == len(expected) and all(i > 0 for i in ids)
        return state


def check(match):
    match.refused("Room code not found", "--code", "IMN0")
    server = match.game("--server", "--bind", HOST, stderr=subprocess.PIPE)
    code = expect(server, r"ROOM ([A-Z]{4})")[1]
    match.refused("Service busy", "--host")
    # A reporting host must keep a busy game alive without an admin dashboard.
    player = match.join(server, code, 1, "--route", "relay", seconds=7)
    assert finish(player)["rx"]
    out, err = server.communicate(timeout=11)
    assert server.returncode and b"Room expired after inactivity" in err, (out, err)
    match.refused("Room code not found", "--code", code)
    print("PASS  Without admin, a relay player kept the room open until the game went idle")


if __name__ == "__main__":
    args = parser(__doc__).parse_args()
    with run(args, admin=False, limit=1, idle=5) as match:
        check(match)
