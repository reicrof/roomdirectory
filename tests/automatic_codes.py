"""Exercise live code policy, reconnect reservations and reuse with real hosts."""
import secrets
import subprocess

from fieldwork import HOST, expect, finish, parser, run, stop


def check(match):
    original = match.game("--host", "--bot", seconds=3)
    random_name = expect(original, r"ROOM ([A-Z]{4})")[1]
    initial = match.status()
    assert initial["random_codes"] is True and initial["next_code"] is None
    match.change(initial, "codes", random_codes=False, auth=None, status=401)
    match.change(initial, "codes", random_codes=False, auth=secrets.token_hex(32), status=401)
    match.change(initial, "codes", random_codes=False, origin="https://other.invalid", status=403)
    match.change(initial, "codes", status=400)
    match.change(initial, "codes", random_codes="false", status=400)
    numbered = match.change(initial, "codes", random_codes=False)
    assert numbered["revision"] > initial["revision"]
    assert numbered["random_codes"] is False and numbered["next_code"] == "IMN0"
    match.change(initial, "codes", random_codes=True, status=409)
    finish(match.join(original, random_name, 1, seconds=1))
    finish(original)
    match.verify({})
    print("PASS  Random default, authenticated toggle, stale revision and existing invitation", flush=True)

    blocked, port = match.forward()
    host = match.game("--host", "--bot", "--directory-port", str(port), stderr=subprocess.PIPE)
    expect(host, "ROOM IMN0")
    first = match.status()["rooms"][0]["id"]
    blocked.set()
    held = match.wait_for("offline host", lambda s: s["hosting"]["reserved"] == 1)
    assert held["next_code"] == "IMN1"
    assert held["rooms"][0]["reserved"] and not held["rooms"][0]["online"]
    match.refused("Room code not found", "--code", "IMN0")
    server = match.game("--host", "--server", "--bind", HOST)
    expect(server, "ROOM IMN1")
    full = match.status()
    assert full["hosting"] == dict(enabled=True, limit=2, active=1, reserved=1)
    match.change(full, "limits", **dict(full["limits"], room_limit=1), status=400)
    # A different IP rules out the per-IP host guard as the cause of refusal.
    _, via = match.forward("127.0.0.3")
    match.refused("Service busy", "--host", "--directory", "127.0.0.3", "--directory-port", str(via))
    random = match.change(full, "codes", random_codes=True)
    assert random["random_codes"] is True and random["next_code"] is None
    blocked.clear()
    expect(host, "ROOM IMN0")
    state = match.verify({"IMN0": {}, "IMN1": {}})
    assert state["rooms"][0]["id"] == first
    for bot in (match.join(host, "IMN0", 1, seconds=1), match.join(server, "IMN1", 1, seconds=1)):
        finish(bot)
    print("PASS  Held code counts toward the room limit and reconnects after a mode change", flush=True)

    state = match.change(match.status(), "codes", random_codes=False)
    ended = match.change(state, "terminate", room=first)
    assert ended["next_code"] == "IMN0"
    out, err = host.communicate(timeout=5)
    assert host.returncode and b"Room ended by administrator" in err, (out, err)
    replacement = match.game("--host", "--server", "--bind", HOST, seconds=2)
    expect(replacement, "ROOM IMN0")
    current = match.status()
    new_id = next(r["id"] for r in current["rooms"] if r["name"] == "IMN0")
    assert new_id > max(r["id"] for r in state["rooms"])
    # Even a fresh revision must not make a retired ID a valid target.
    match.change(current, "terminate", room=first, status=409)
    match.change(current, "admission", room=first, paused=True, status=409)
    finish(match.join(replacement, "IMN0", 1, seconds=1))
    finish(replacement)
    match.wait_for("IMN0 released on quit", lambda s: s["next_code"] == "IMN0")
    print("PASS  Immediate reuse after termination and clean quit, stale room IDs rejected", flush=True)

    stop(server)
    stop(match.service)
    match.launch()
    restored = match.verify({})
    match.change(dict(restored, instance=ended["instance"]), "codes", random_codes=True, status=409)
    assert restored["random_codes"] is False and restored["next_code"] == "IMN0"
    print("PASS  Only the configured code mode survives a directory restart", flush=True)

    # Give each pair of hosts its own loopback address to exercise the whole range.
    match.change(restored, "limits", **dict(restored["limits"], room_limit=11))
    for digit in range(10):
        addr = f"127.0.0.{4 + digit // 2}"
        _, local = match.forward(addr)
        child = match.game("--host", "--server", "--bind", HOST, "--directory", addr, "--directory-port", str(local))
        expect(child, f"ROOM IMN{digit}")
    assert match.status()["next_code"] is None
    fallback = match.game("--host", "--bot", seconds=1)
    expect(fallback, r"ROOM [A-Z]{4}")
    assert match.status()["hosting"]["active"] == 11
    finish(fallback)
    print("PASS  All ten IMN invitations assigned before random fallback")


if __name__ == "__main__":
    args = parser(__doc__).parse_args()
    with run(args, persist_codes=True) as match:
        check(match)
