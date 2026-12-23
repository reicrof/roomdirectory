"""Drive the status command through a terminal and a loopback admin fixture."""
import argparse
from contextlib import ExitStack
import fcntl
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import pty
import re
import secrets
import select
import struct
import subprocess
import tempfile
import termios
import threading
import time


def check(directory, root, stack):
    def room(index, name, path, ping):
        paths = dict(direct=0, punch=0, relay=0)
        paths[path] = 1
        return dict(id=index, name=name, online=True, reserved=False, paused=False, protected=False,
                    issued=1, failed_passwords=0, rtt_ms=2.5, heartbeat_ms=300,
                    online_s=80, paths=paths,
                    players=[dict(peer=index, path=path, ping_ms=ping)])

    now = int(time.time())
    state = dict(instance=secrets.token_hex(16), revision=7, paused=False, passwords_enabled=True,
                 random_codes=True, next_code=None, time=now, uptime_s=100, sample_s=2,
                 rooms=[room(1, "ALTO", "direct", 8.1), room(2, "BIRD", "relay", 24.7)],
                 events=[dict(time=now - 80, kind="online", message="Host registered", name="ALTO", room=1)],
                 series=[[0, 0]] * 300,
                 limits=dict(room_limit=2, relay_kib_s=512, idle_s=600),
                 hosting=dict(enabled=True, limit=2, active=2, reserved=0),
                 paths=dict(reporting=2, direct=dict(active=1, joins=1), punch=None, relay=dict(active=1, joins=1)),
                 totals=dict(requests=2, issued=2, denied=0, created=2, registrations=2,
                             refused_hosts=0, throttled=0, failed_passwords=0))
    token = secrets.token_hex(32)
    password = secrets.token_hex(8).encode()
    changes = []
    offline = threading.Event()

    class Admin(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def reply(self, status):
            data = json.dumps(state if status == 200 else {}).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def authorized(self):
            return self.headers.get("Authorization") == "Bearer " + token

        def do_GET(self):
            if self.path != "/api/status" or not self.authorized():
                return self.reply(401)
            self.reply(503 if offline.is_set() else 200)

        def do_POST(self):
            if not self.authorized():
                return self.reply(401)
            if self.headers.get_content_type() != "application/json":
                return self.reply(415)
            fields = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            changes.append((self.path, fields))
            if len(changes) == 2:
                # A different operator changed the server just before confirmation.
                state["revision"] += 1
            if fields.get("instance") != state["instance"] or fields.get("revision") != state["revision"]:
                return self.reply(409)
            if self.path == "/api/codes":
                random = fields["random_codes"]
                state.update(random_codes=random, next_code=None if random else "IMN0")
            elif self.path == "/api/limits":
                state["limits"] = {key: fields[key] for key in state["limits"]}
                state["hosting"]["limit"] = fields["room_limit"]
            elif self.path == "/api/hosting":
                state["hosting"]["enabled"] = fields["enabled"]
            elif self.path == "/api/password":
                entry = next(r for r in state["rooms"] if r["id"] == fields["room"])
                entry["protected"] = fields["password"] is not None
            else:
                return self.reply(400)
            state["revision"] += 1
            self.reply(200)

    server = stack.enter_context(HTTPServer(("127.0.0.1", 0), Admin))
    worker = threading.Thread(target=server.serve_forever)
    worker.start()
    stack.callback(worker.join)
    stack.callback(server.shutdown)
    config = root / "directory.toml"
    (root / "admin.secret").write_text(token + "\n")
    config.write_text(f"""
[admin]
listen = '127.0.0.1:{server.server_port}'
token_file = 'admin.secret'
""")

    master, slave = pty.openpty()
    stack.callback(os.close, master)
    stack.callback(os.close, slave)
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 120, 0, 0))
    original = termios.tcgetattr(slave)
    tty = dict(stdin=slave, stdout=slave, stderr=slave, start_new_session=True,
               env=dict(os.environ, TERM="xterm-256color"))
    output = bytearray()
    ansi = re.compile(rb"\x1b\[[0-?]*[ -/]*[@-~]")

    def read(timeout):
        if select.select([master], [], [], timeout)[0]:
            output.extend(os.read(master, 65536))
            assert token.encode() not in output and password not in output
            return True
        return False

    # --once must also exit on a real terminal. Piped output implies --once.
    subprocess.run([directory, "status", "--once", config], **tty, check=True, timeout=6)
    while read(0):
        pass
    redirected = subprocess.run([directory, "status", config], stdin=subprocess.DEVNULL,
                                capture_output=True, check=True, timeout=6)
    assert token.encode() not in redirected.stderr
    for snapshot in (output, redirected.stdout):
        assert token.encode() not in snapshot and b"\x1b" not in snapshot
        assert b"ALTO" in snapshot and b"BIRD" in snapshot, snapshot
        assert b"2 / 2 in use" in snapshot and b"Rooms created 2" in snapshot
        assert b"Player 02" in snapshot and b"24.7 ms" in snapshot
        assert b"randomly generated codes" in snapshot.lower()
    # A short pipeline (such as 'status --once | head') can close its read
    # side before the report finishes. Close it up front for a reliable test.
    read_fd, write_fd = os.pipe()
    os.close(read_fd)
    with os.fdopen(write_fd, "wb") as pipe:
        closed = subprocess.run([directory, "status", "--once", config], stdout=pipe,
                                stderr=subprocess.PIPE, timeout=6)
        assert not closed.returncode and not closed.stderr
    (root / "admin.secret").write_text("0" * 64)
    denied = subprocess.run([directory, "status", "--once", config], capture_output=True, timeout=6)
    assert denied.returncode and b"0" * 64 not in denied.stdout + denied.stderr
    (root / "admin.secret").write_text(token + "\n")
    assert not changes
    print("PASS  Explicit and redirected snapshots, authentication failure and credential privacy", flush=True)

    child = stack.enter_context(subprocess.Popen([directory, "status", config], **tty))
    stack.callback(child.kill)

    def expect(pattern, keys=b""):
        start = len(output)
        if keys:
            os.write(master, keys)
        deadline = time.monotonic() + 7
        while time.monotonic() < deadline:
            if read(.2):
                text = ansi.sub(b"", output[start:]).decode(errors="replace")
                if re.search(pattern, text, re.I | re.S):
                    return text
            if child.poll() is not None:
                break
        raise AssertionError((pattern, ansi.sub(b"", output[-2000:])))

    expect("ALTO.*BIRD")
    expect(r"Player 02.*Relay.*24\.7 ms", b"\x1b[B\r")
    state["rooms"][1]["players"][0]["ping_ms"] = 50.3
    expect(r"50\.3 ms")
    expect(r"ALTO.*BIRD", b"\r")
    closed = expect("Pause admissions for BIRD", b"p")
    assert "Player 02" not in closed
    expect("Cancelled", b"n")
    expect(r"Player 01.*Direct.*8\.1 ms", b"\x1b[A\r")
    expect("Host registered", b"\t")
    expect("UDP hole punch.*Admissions per minute", b"\t")
    expect("Show players and connection methods", b"?")
    expect("ALTO.*BIRD", b"?")
    expect("Player 02.*Relay", b"/bir\r")
    expect("Player 01.*Direct", b"/alto\r")
    print("PASS  Room navigation, refreshed player details, activity, traffic and help", flush=True)

    expect("New password", b"w")
    expect("Set password for ALTO", password + b"\r")
    expect("Cancelled", b"n")
    expect("Use lowest free IMN code", b"c")
    expect("Cancelled", b"n")
    assert not changes
    expect("Use lowest free IMN code", b"c")
    assert not changes
    expect("IMN0", b"y")
    assert changes == [("/api/codes", dict(instance=state["instance"], revision=7, random_codes=False))]
    expect("Use random letters", b"c")
    expect("Directory changed", b"y")
    assert changes[1] == ("/api/codes", dict(instance=state["instance"], revision=8, random_codes=True))
    offline.set()
    expect("Retrying", b"r")
    expect("Retrying", b"cy")  # A stale view must not submit another change.
    state["rooms"][1] = room(3, "COVE", "punch", 40.0)
    offline.clear()
    expect("COVE")
    assert len(changes) == 2 and state["random_codes"] is False

    # A new room using a previous code must never inherit the open player list.
    state["rooms"][0] = dict(room(41, "ALTO", "relay", 18.5), online=False, reserved=True,
                             players=None, paths=None, rtt_ms=None, heartbeat_ms=None, online_s=None)
    state["hosting"].update(active=1, reserved=1)
    state["revision"] += 1
    expect(r"1 online.*1 reconnecting.*\+ ALTO.*Reconnecting", b"r")
    expect("Waiting for the host to return", b"\r")
    expect("Pause admissions for ALTO", b"p")
    expect("Cancelled", b"n")
    expect("End ALTO and release", b"e")
    expect("Cancelled", b"n")

    def apply(path, **expected):
        revision = state["revision"]
        expect("Updated", b"y")
        assert changes[-1] == ("/api/" + path, dict(instance=state["instance"], revision=revision, **expected))

    expect("Set password for ALTO", b"w" + password + b"\r")
    apply("password", room=41, password=password.decode())
    expect("Remove password for ALTO", b"x")
    apply("password", room=41, password=None)
    expect("Limit must include online and reconnecting rooms", b"l1\r")
    expect("Enter a value from 1 to 16", b"l17\r")
    assert len(changes) == 4
    expect("Set room limit to 16", b"l16\r")
    apply("limits", room_limit=16, relay_kib_s=512, idle_s=600)
    expect("Set relay bandwidth.*to 768", b"b768\r")
    apply("limits", room_limit=16, relay_kib_s=768, idle_s=600)
    expect("Set empty timeout.*to 60", b"i60\r")
    apply("limits", room_limit=16, relay_kib_s=768, idle_s=60)
    print("PASS  Reused codes, reserved room controls and all three limits", flush=True)

    state["rooms"].clear()
    state["hosting"].update(active=0, reserved=0)
    state["revision"] += 1
    expect("0 / 16 in use.*No rooms yet", b"r")
    expect("Pause new rooms", b"g")
    apply("hosting", enabled=False)
    expect("Room creation is paused", b"r")
    os.write(master, b"q")
    assert child.wait(timeout=4) == 0
    while read(0):
        pass
    assert termios.tcgetattr(slave) == original
    print("PASS  Hidden password, code toggle, stale update refused, recovery and terminal restoration")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()
    os.umask(0o077)
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        check(args.directory.resolve(), Path(tmp).resolve(), stack)
