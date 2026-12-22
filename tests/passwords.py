"""Password integration scenarios shared with the loopback admin fixture."""
import os
import re
import secrets
import socket
import subprocess
import threading
import time

from fieldwork import HOST, expect, stop


def forward(stack, sock, host_port):
    """One active game client at a time. Drop an entire interval of UDP traffic."""
    blocked, done = threading.Event(), threading.Event()
    server = (HOST, host_port)
    sock.settimeout(.1)

    def run():
        client = None
        while not done.is_set():
            try:
                data, peer = sock.recvfrom(65535)
            except socket.timeout:
                continue
            if blocked.is_set():
                continue
            if peer == server:
                if client:
                    sock.sendto(data, client)
            else:
                client = peer
                sock.sendto(data, server)

    worker = threading.Thread(target=run)
    worker.start()
    stack.callback(worker.join)
    stack.callback(done.set)
    return blocked


def exercise(root, stack, arena, discovery, service, restart, hosts, request, registered, blocked,
             expect_paths=None):
    original = "プレイ " + secrets.token_hex(12)
    rotated = secrets.token_hex(64)
    store = root / "room-passwords.json"
    api = "/api/password"

    def mutation(state, password, room=1):
        return dict(instance=state["instance"], revision=state["revision"], room=room, password=password)

    def change(password, room=1):
        result = request(api, body=mutation(request(), password, room))
        assert result["rooms"][room - 1]["protected"] is (password is not None)
        assert not any(p in str(result) or p in store.read_text() for p in (original, rotated))
        assert "argon2" not in str(result)
        assert store.stat().st_mode & 0o777 == 0o600
        return result

    def client(name, password=None, seconds=1, binary=arena):
        env = os.environ.copy()
        env.pop("FW_ROOM_PASSWORD", None)
        if password is not None:
            env["FW_ROOM_PASSWORD"] = password
        args = ["--create"] if name is None else ["--code", name]
        bot = subprocess.Popen([binary, "--bot", *discovery, *args, "--seconds", str(seconds)],
                               cwd=root, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, bufsize=0)
        stack.callback(stop, bot)
        return bot

    def finish(bot, reason=None, resumed=False):
        out, err = bot.communicate(timeout=10)
        assert all(p.encode() not in out + err for p in (original, rotated))
        if reason is not None:
            assert bot.returncode and b"PLAYER " not in out and reason in err, (out, err)
        else:
            assert not bot.returncode and re.search(rb"STATS ticks=[1-9]\d* ", out), (out, err)
            assert (b"reconnects=1 " if resumed else b"reconnects=0 ") in out

    initial = request()
    valid = mutation(initial, original)
    request(api, token=None, status=401, body=valid)
    request(api, origin="https://example.invalid", status=403, body=valid)
    for bad in (dict(valid, room=None), dict(valid, room=0), dict(valid, room=3),
                {k: v for k, v in valid.items() if k != "password"}, dict(valid, password=""),
                dict(valid, password="short"), dict(valid, password="newline\n"),
                dict(valid, password="control\u0081"), dict(valid, password="é"*65), dict(valid, unrelated=True)):
        request(api, body=bad, status=400)
    change(original)  # Offline control
    request(api, body=valid, status=409)
    assert "$argon2id$" in store.read_text()
    server, waiting = hosts()
    expect(server, "ROOM PINE")
    registered(True, True)
    finish(client("imn0"), b"Room password required")
    finish(client("PINE", rotated), b"Incorrect room password")
    legacy = os.getenv("FW_LEGACY_ARENA")
    if legacy:
        finish(client("PINE", binary=legacy), b"")
    state = request()
    assert state["totals"]["failed_passwords"] == state["rooms"][0]["failed_passwords"] == 1
    assert not state["totals"]["issued"]
    print("PASS  Authenticated controls, private storage, named room and alias reject missing/wrong credentials")

    if expect_paths:
        # Let the directory issue the ticket while the game handshake cannot reach the host.
        blocked.set()
    player = client("imn0", original, 12 if expect_paths else 10)
    if expect_paths:
        expect_paths(0, 0, joins=0, issued=1)
        blocked.clear()
    expect(player, "PLAYER 1 joined")
    expect(server, "JOIN 1")
    if expect_paths:
        expect_paths(1, 0, joins=1)
    time.sleep(.35)   # Let both ends acknowledge the resume credential.
    change(rotated)
    blocked.set()
    time.sleep(4.2)   # Longer than Fieldwork's 3.5-second connection timeout.
    if expect_paths:
        # The seat is reserved for resumption, but has no live game connection.
        expect_paths(0, 0, joins=1)
    blocked.clear()
    expect(player, "PLAYER 1 resumed")
    assert request()["totals"]["issued"] == 1
    if expect_paths:
        expect_paths(1, 0, joins=1)
    finish(player, resumed=True)
    if expect_paths:
        expect_paths(0, 0, joins=1)
        print("PASS  Unspent tickets, packet loss and successful resume preserve confirmed join counts")
    finish(client("PINE", original), b"Incorrect room password")
    print("PASS  Player 1 reconnects after rotation and packet loss without another prompt or ticket")

    stop(service)
    expect(restart(), "DIRECTORY READY.*")
    state = registered(True, True)
    assert state["rooms"][0]["protected"]
    if expect_paths:
        expect_paths(0, 0, joins=0)
    finish(client("PINE", original), b"Incorrect room password")
    finish(client("PINE", rotated))
    change(None)
    finish(client("imn0"))
    if expect_paths:
        expect_paths(0, 0, joins=2)
        print("PASS  A new directory starts fresh join counts for returning hosts")
    print("PASS  Password rotation survives a restart, removal restores password-free admission")

    change(original, 2)
    finish(client(None, rotated), b"Incorrect room password")
    pool = request()["rooms"][1]
    assert not pool["name"] and not pool["creating"]
    creator = client(None, original)
    code = expect(creator, r"ROOM ([A-Z]{4})")[1]
    expect(waiting, f"ROOM {code}")
    finish(creator)
    finish(client(code, rotated), b"Incorrect room password")
    finish(client(code, original))
    print("PASS  A protected pool slot challenges both CREATE and later joins")
