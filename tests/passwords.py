"""Session-only admission passwords, exercised from admin.py."""
import secrets
import subprocess
import time

from fieldwork import HOST, expect, finish


def exercise(match, paths):
    original = "プレイ " + secrets.token_hex(12)
    rotated = secrets.token_hex(64)
    match.change(match.status(), "codes", random_codes=False)
    server = match.game("--host", "--server", "--bind", HOST, stderr=subprocess.PIPE)
    expect(server, "ROOM IMN0")
    initial = match.status()
    room = initial["rooms"][0]["id"]

    def change(password):
        result = match.change(match.status(), "password", room=room, password=password)
        assert result["rooms"][0]["protected"] is (password is not None)
        assert all(p not in str(result) for p in (original, rotated))
        return result

    match.change(initial, "password", room=room, password=original, auth=None, status=401)
    match.change(initial, "password", room=room, password=original, origin="https://other.invalid", status=403)
    match.change(initial, "password", room=room, status=400)
    match.change(initial, "password", room=room, password=original, unrelated=True, status=400)
    for bad in ("", "short", "newline\n", "control\u0081", "é"*65, match.token):
        match.change(initial, "password", room=room, password=bad, status=400)
    change(original)
    match.change(initial, "password", room=room, password=None, status=409)
    match.refused("Room password required", "--code", "imn0")
    match.refused("Incorrect room password", "--code", "IMN0", password=rotated)
    state = match.status()
    assert state["totals"]["failed_passwords"] == state["rooms"][0]["failed_passwords"] == 1
    assert not state["totals"]["issued"]
    print("PASS  Authenticated controls and rejection of missing or incorrect credentials", flush=True)

    # Let the admission ticket through while blocking the separate game relay.
    blocked, via = match.remote()
    if paths:
        blocked.set()
    player = match.game("--bot", "--code", "imn0", *via, "--route", "relay",
                        seconds=15, password=original, stderr=subprocess.PIPE)
    if paths:
        match.wait_for("ticket issued", lambda s: s["totals"]["issued"] == 1)
        match.verify({"IMN0": {}}, joins={})
        blocked.clear()
    expect(player, "PLAYER 1 joined")
    expect(server, "JOIN 1")
    if paths:
        match.verify({"IMN0": {1: "relay"}}, joins={"relay": 1})
    change(rotated)
    blocked.set()
    if paths:
        match.verify({"IMN0": {}}, timeout=8, joins={"relay": 1})
    else:
        time.sleep(4.2)  # Longer than the game's connection timeout.
    blocked.clear()
    expect(player, "PLAYER 1 resumed")
    expect(server, "RESUMED 1")
    assert match.status()["totals"]["issued"] == 1
    if paths:
        match.verify({"IMN0": {1: "relay"}}, joins={"relay": 1})
    finish(player, resumes=1)
    match.refused("Incorrect room password", "--code", "IMN0", password=original)
    finish(match.join(server, "IMN0", None, seconds=2, password=rotated))
    change(None)
    finish(match.join(server, "IMN0", None, seconds=1))
    print("PASS  Password rotation, same-seat resume without another ticket and removal", flush=True)

    protected = change(original)
    match.change(protected, "terminate", room=room)
    out, err = server.communicate(timeout=5)
    assert server.returncode and b"Room ended by administrator" in err, (out, err)
    match.verify({})
    replacement = match.game("--host", "--bot")
    expect(replacement, "ROOM IMN0")
    current = match.status()
    fresh = current["rooms"][0]
    assert fresh["id"] > room and not fresh["protected"] and not fresh["failed_passwords"]
    match.change(protected, "password", room=room, password=rotated, status=409)
    match.change(current, "password", room=room, password=rotated, status=409)
    finish(match.join(replacement, "IMN0", 1, seconds=1))
    assert all(p not in str(match.status()) for p in (original, rotated))
    print("PASS  Reusing IMN0 starts unlocked and stale password changes cannot affect the new game")
