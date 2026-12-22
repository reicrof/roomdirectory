"""Exercise the loopback admin API and verify admission with real Fieldwork bots."""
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
import time

from fieldwork import HOST, expect, stop


def check(directory, arena, root, stack, passwords=False, paths=False, controls=False):
    cert, key = root / "cert.pem", root / "key.pem"
    subprocess.run([
        "openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1",
        "-nodes", "-days", "1", "-subj", "/CN=localhost",
        "-addext", f"subjectAltName=DNS:localhost,IP:{HOST}", "-keyout", key, "-out", cert,
    ], check=True, timeout=10)

    def reserve(kind=socket.SOCK_DGRAM):
        sock = stack.enter_context(socket.socket(socket.AF_INET, kind))
        sock.bind((HOST, 0))
        return sock, sock.getsockname()[1]

    udp, port = reserve()
    tcp, admin_port = reserve(socket.SOCK_STREAM)
    fixed, pool = reserve(), reserve()
    keys = {name: secrets.token_hex(32) for name in ("admin", "fixed", "pool")}
    for name, secret in keys.items():
        (root / f"{name}.secret").write_text(secret + "\n")
    if passwords:
        from passwords import exercise, forward
        # Forward only the game connection. The directory never carries gameplay.
        proxy, public_port = reserve()
        blocked = forward(stack, proxy, fixed[1])
        (root / "room-passwords.json").write_text("{}")
    config = root / "directory.toml"
    config.write_text(f"""
listen = '{HOST}:{port}'
certificate = 'cert.pem'
private_key = 'key.pem'
{"password_dir = '.'" if passwords else ""}
[admin]
listen = '{HOST}:{admin_port}'
token_file = 'admin.secret'
[[rooms]]
name = 'imn0'
alias = 'PINE'
host = '{HOST}'
port = {public_port if passwords else fixed[1]}
key_file = 'fixed.secret'
[[rooms]]
on_demand = true
host = '{HOST}'
port = {pool[1]}
key_file = 'pool.secret'
""")

    def start(*args, secret=None, stderr=None):
        env = dict(os.environ, FW_ROOM_KEY=secret) if secret else None
        process = subprocess.Popen(args, cwd=root, env=env, stdout=subprocess.PIPE, stderr=stderr, bufsize=0)
        stack.callback(stop, process)
        return process

    discovery = ["--ca", cert, "--directory", HOST, "--directory-port", str(port)]

    def host(slot, name, seconds=60, binary=arena, stderr=None):
        sock, game_port = slot
        sock.close()
        server = start(binary, "--server", "--bind", HOST, "--port", str(game_port), "--cert", cert,
                       "--key", key, *discovery, "--seconds", str(seconds), secret=keys[name], stderr=stderr)
        expect(server, f"LISTEN {game_port}")
        return server

    def locked(*args):
        result = subprocess.run([arena, "--bot", *discovery, *args, "--seconds", "3"],
                                cwd=root, capture_output=True, text=True, timeout=8)
        if not result.returncode or "Room locked" not in result.stderr or "PLAYER " in result.stdout:
            raise AssertionError(result)

    def finish(bot):
        out, _ = bot.communicate(timeout=8)
        if bot.returncode or not re.search(rb"(?m)^STATS ticks=[1-9]\d* .* reconnects=0 ", out):
            raise AssertionError((bot.args, bot.returncode, out))

    def request(path="/api/status", *, token=keys["admin"], body=None, status=200,
                origin=f"http://{HOST}:{admin_port}"):
        headers = {"Authorization": f"Bearer {token}"} if token else {}
        if body is not None:
            headers.update({"Content-Type": "application/json", "Origin": origin})
            body = json.dumps(body)
        with closing(HTTPConnection(HOST, admin_port, timeout=5)) as conn:
            conn.request("POST" if body is not None else "GET", path, body, headers)
            response = conn.getresponse()
            data = response.read()
        assert response.status == status, (path, status, response.status)
        assert "no-store" in response.getheader("Cache-Control", "")
        assert response.getheader("X-Content-Type-Options") == "nosniff"
        for secret in keys.values():
            assert secret.encode() not in data and secret not in str(response.headers)
        if not path.startswith("/api/"):
            assert "frame-ancestors 'none'" in response.getheader("Content-Security-Policy", "")
            assert data.strip()
        elif status == 200:
            assert response.headers.get_content_type() == "application/json"
            return json.loads(data)
        elif status == 401:
            assert response.getheader("WWW-Authenticate") == "Bearer"
            assert b"IMN0" not in data and b"PINE" not in data

    def registered(*expected):
        deadline = time.monotonic() + 8
        while True:
            state = request()
            online = tuple(room["online"] for room in state["rooms"])
            if online == expected:
                return state
            if time.monotonic() >= deadline:
                raise TimeoutError(f"Expected online flags {expected}, got {online}")
            time.sleep(0.5)  # Leave room within the admin API request limit.

    def expect_paths(named, pool, joins, *, issued=None):
        """Wait for independent host reports. None means the count is unavailable."""
        counts = [n for n in (named, pool) if n is not None]
        direct = None if joins is None else dict(active=sum(counts) if counts else None, joins=joins)
        total = dict(reporting=len(counts), direct=direct, punch=None, relay=None)
        rooms = [None if n is None else dict(direct=n, punch=None, relay=None) for n in (named, pool)]
        # An abruptly stopped host may take a full eight-second heartbeat timeout to disappear.
        deadline = time.monotonic() + 12
        while True:
            state = request()
            actual = [room["paths"] for room in state["rooms"]]
            tickets = state["totals"]["issued"]
            if state["paths"] == total and actual == rooms and (issued is None or tickets == issued):
                return state
            if time.monotonic() >= deadline:
                raise TimeoutError(f"Expected {total}, {rooms}, issued={issued}, "
                                   f"got {state['paths']}, {actual}, issued={tickets}")
            time.sleep(0.2)

    def control(state, room, paused):
        return dict(instance=state["instance"], revision=state["revision"], room=room, paused=paused)

    admission = "/api/admission"
    udp.close()
    tcp.close()
    service = start(directory, config)
    expect(service, "DIRECTORY READY.*")
    for asset in ("/", "/app.js", "/style.css"):
        request(asset, token=None)
    request(token=None, status=401)
    request(token=keys["fixed"], status=401)
    initial = registered(False, False)
    assert initial["passwords_enabled"] is passwords
    if controls:
        assert initial["limits"] == dict(relay_kib_s=None, guest_idle_s=None)
        unavailable = dict(instance=initial["instance"], revision=initial["revision"], **initial["limits"])
        request("/api/limits", body=unavailable, status=400)
        request("/api/limits", body=dict(unavailable, relay_kib_s=512), status=400)
        server = host(fixed, "fixed", stderr=subprocess.PIPE)
        expect(server, "ROOM PINE")
        online = registered(True, False)
        end = dict(instance=online["instance"], revision=online["revision"], room=1)
        request("/api/terminate", body=end, token=None, status=401)
        request("/api/terminate", body=end, origin="https://other.invalid", status=403)
        request("/api/terminate", body=dict(end, room=None), status=400)
        ended = request("/api/terminate", body=end)
        assert ended["revision"] > online["revision"] and ended["rooms"][0]["paused"]
        out, err = server.communicate(timeout=5)
        assert server.returncode and b"Room ended by administrator" in err, (out, err)
        offline = registered(False, False)
        assert offline["rooms"][0]["paused"] and not offline["rooms"][1]["paused"] and not offline["paused"]

        # Verify an actual rejected registration even if the server retries.
        blocked = host(fixed, "fixed")
        deadline = time.monotonic() + 8
        while True:
            state = request()
            assert not state["rooms"][0]["online"] and state["totals"]["registrations"] == 1
            if state["totals"]["refused_hosts"] > offline["totals"]["refused_hosts"]:
                break
            if time.monotonic() >= deadline:
                raise TimeoutError("Expected a refused registration for the terminated server")
            time.sleep(.2)
        stop(blocked)
        resumed = request(admission, body=control(request(), 1, False))
        assert not resumed["rooms"][0]["paused"]
        restarted = host(fixed, "fixed")
        expect(restarted, "ROOM PINE")
        assert registered(True, False)["totals"]["registrations"] == 2
        print("PASS  Dedicated host terminated, registration refused until admissions resumed")
        return
    if paths:
        expect_paths(None, None, joins=None)
    if passwords:
        for old in keys.values():
            request("/api/password", body=dict(instance=initial["instance"], revision=initial["revision"],
                                                room=1, password=old), status=400)
        return exercise(root, stack, arena, discovery, service, lambda: start(directory, config),
                        lambda: (host(fixed, "fixed"), host(pool, "pool")),
                        request, registered, blocked, expect_paths if paths else None)
    first = initial["rooms"][0]
    assert (first["id"], first["name"], first["alias"]) == (1, "IMN0", "PINE")
    pause = control(initial, None, True)
    request(admission, body=pause, token=None, status=401)
    request(admission, body=pause, origin="https://other.invalid", status=403)
    request(admission, body=dict(pause, instance="previous-process"), status=409)
    del pause["room"]  # A missing scope must never default to pausing every room.
    request(admission, body=pause, status=400)
    unchanged = request()
    assert unchanged["revision"] == initial["revision"] and not unchanged["paused"]
    print("PASS  Admin authentication, response headers, origin and control validation")

    # Observe a clean QUIT, then start a fresh host without a test-duration race.
    legacy = paths and os.getenv("FW_LEGACY_ARENA")
    first_host = host(fixed, "fixed", seconds=1, binary=legacy or arena)
    expect(first_host, "ROOM PINE")
    online = registered(True, False)
    if legacy:
        assert online["paths"] == initial["paths"] and online["rooms"][0]["paths"] is None
    if first_host.wait(timeout=8):
        raise AssertionError("Named host failed")
    registered(False, False)
    if paths:
        expect_paths(None, None, joins=None if legacy else 0)
    server = host(fixed, "fixed")
    expect(server, "ROOM PINE")
    waiting = host(pool, "pool")
    registered(True, True)
    if paths:
        expect_paths(0, 0, joins=0)
    join = [arena, "--bot", *discovery, "--code", "PINE"]
    playing = start(*join, "--seconds", "4" if paths else "2")
    expect(playing, "PLAYER 1 joined")
    expect(server, "JOIN 1")
    before = expect_paths(1, 0, joins=1) if paths else request()
    assert before["rooms"][0]["issued"] == 1
    paused = request(admission, body=control(before, None, True))
    assert paused["paused"] and paused["revision"] > before["revision"]
    assert playing.poll() is None
    request(admission, body=control(before, None, False), status=409)
    locked("--code", "PINE")
    locked("--create")

    # Reopening the directory preserves an independent pause on the named room.
    scoped = request(admission, body=control(paused, 1, True))
    reopened = request(admission, body=control(scoped, None, False))
    assert not reopened["paused"] and reopened["rooms"][0]["paused"]
    locked("--code", "PINE")
    creator = start(arena, "--bot", *discovery, "--create", "--seconds", "3" if paths else "1")
    code = expect(creator, r"ROOM ([A-Z]{4})")[1]
    expect(waiting, f"ROOM {code}")
    expect(creator, "PLAYER 1 joined")
    if paths:
        expect_paths(1, 1, joins=2)
    finish(playing)
    finish(creator)
    resumed = request(admission, body=control(request(), 1, False))
    assert not resumed["rooms"][0]["paused"]
    guest = start(*join, "--seconds", "1")
    expect(guest, r"PLAYER [0-9]+ joined")
    finish(guest)
    print("PASS  Global and room pauses, revision conflicts, uninterrupted play and CREATE")

    final = registered(True, True)
    totals = final["totals"]
    assert (totals["requests"], totals["issued"], totals["denied"], totals["created"]) == (6, 3, 3, 1)
    assert totals["registrations"] == 3
    assert [room["issued"] for room in final["rooms"]] == [2, 1]
    assert final["rooms"][1]["name"] == code
    assert [sum(column) for column in zip(*final["series"])] == [3, 3]
    events = Counter(event["kind"] for event in final["events"])
    assert (events["online"], events["offline"], events["control"]) == (3, 1, 4)
    assert (events["issued"], events["denied"]) == (3, 3)
    print("PASS  Registration, offline status, recent activity and admission counts")
    if paths:
        expect_paths(0, 0, joins=3)
        stop(server)
        stop(waiting)
        expect_paths(None, None, joins=3)
        print("PASS  Direct players across rooms, unavailable paths and join totals after disconnect")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("arena", type=Path)
    parser.add_argument("--passwords", action="store_true", help="Exercise password management and live reconnection")
    parser.add_argument("--paths", action="store_true", help="Verify active players and joins with reporting hosts")
    parser.add_argument("--controls", action="store_true", help="End a dedicated game and reopen registration")
    args = parser.parse_args()
    if args.controls and (args.passwords or args.paths):
        parser.error("--controls is a separate scenario from --paths and --passwords")
    os.umask(0o077)
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        check(args.directory.resolve(), args.arena.resolve(), Path(tmp).resolve(), stack,
              args.passwords, args.paths, args.controls)
