"""Exercise online directory administration and verify admissions with real bots."""
from collections import Counter
import secrets
import subprocess

from fieldwork import HOST, expect, finish, parser, run


def controls(match):
    server = match.game("--host", "--server", "--bind", HOST, stderr=subprocess.PIPE)
    code = expect(server, r"ROOM ([A-Z]{4})")[1]
    online = match.status()
    room = online["rooms"][0]["id"]
    match.change(online, "terminate", room=room, auth=None, status=401)
    match.change(online, "terminate", room=room, origin="https://other.invalid", status=403)
    match.change(online, "terminate", room=None, status=400)
    match.refused("Service busy", "--host")
    raised = match.change(online, "limits", **dict(online["limits"], room_limit=3))
    assert raised["hosting"]["limit"] == 3
    other = match.game("--host", "--bot")
    second = expect(other, r"ROOM ([A-Z]{4})")[1]
    # The shared limit can be raised live. The two-host per-IP guard still applies.
    match.refused("Service busy", "--host")
    current = match.verify({code: {}, second: {}})
    match.change(online, "terminate", room=room, status=409)
    ended = match.change(current, "terminate", room=room)
    assert ended["revision"] > current["revision"]
    out, err = server.communicate(timeout=5)
    assert server.returncode and b"Room ended by administrator" in err, (out, err)
    remaining = match.verify({second: {}})
    assert not remaining["paused"] and not remaining["rooms"][0]["paused"]
    match.refused("Room code not found", "--code", code)
    finish(match.join(other, second, 1, seconds=1))
    print("PASS  Live capacity increase, per-IP limit and termination without interrupting another game")


def admission(match, paths):
    initial = match.status()
    match.change(initial, "admission", room=None, paused=True, auth=None, status=401)
    match.change(initial, "admission", room=None, paused=True, origin="https://other.invalid", status=403)
    match.change(dict(initial, instance="previous-process"), "admission", room=None, paused=True, status=409)
    # Missing scope must never default to pausing every room.
    match.change(initial, "admission", paused=True, status=400)
    unchanged = match.status()
    assert unchanged["revision"] == initial["revision"] and not unchanged["paused"]
    print("PASS  Admin authentication, response headers, origin and control validation", flush=True)

    server = match.game("--host", "--server", "--bind", HOST)
    first = expect(server, r"ROOM ([A-Z]{4})")[1]
    other = match.game("--host", "--bot")
    second = expect(other, r"ROOM ([A-Z]{4})")[1]
    playing = match.join(server, first, 1, "--route", "relay", seconds=8 if paths else 3)
    before = match.verify({first: {1: "relay"}, second: {}}, joins={"relay": 1}) if paths else match.status()
    room = next(r for r in before["rooms"] if r["name"] == first)
    assert room["issued"] == 1
    paused = match.change(before, "admission", room=None, paused=True)
    assert paused["paused"] and paused["revision"] > before["revision"]
    match.change(before, "admission", room=None, paused=False, status=409)
    match.refused("Room locked", "--code", first)
    match.refused("Room locked", "--code", second)
    assert playing.poll() is None

    # Reopening directory admissions preserves an independent pause on one game.
    scoped = match.change(paused, "admission", room=room["id"], paused=True)
    reopened = match.change(scoped, "admission", room=None, paused=False)
    assert not reopened["paused"] and any(r["paused"] and r["id"] == room["id"] for r in reopened["rooms"])
    match.refused("Room locked", "--code", first)
    friend = match.join(other, second, 1, "--route", "punch", seconds=4 if paths else 1)
    if paths:
        match.verify({first: {1: "relay"}, second: {1: "punch"}}, joins={"relay": 1, "punch": 1})
    finish(playing)
    finish(friend)
    resumed = match.change(match.status(), "admission", room=room["id"], paused=False)
    assert not any(r["paused"] for r in resumed["rooms"])
    finish(match.join(server, first, None, "--route", "relay", seconds=1))
    print("PASS  Global and room pauses, stale revisions and uninterrupted play", flush=True)

    final = match.verify({first: {}, second: {}}, joins={"relay": 2, "punch": 1} if paths else None)
    totals = final["totals"]
    assert (totals["requests"], totals["issued"], totals["denied"]) == (6, 3, 3)
    assert totals["registrations"] == 2
    assert {r["name"]: r["issued"] for r in final["rooms"]} == {first: 2, second: 1}
    assert [sum(column) for column in zip(*final["series"])] == [3, 3]
    events = Counter(event["kind"] for event in final["events"])
    assert (events["online"], events["control"]) == (2, 4)
    assert (events["issued"], events["denied"]) == (3, 3)
    print("PASS  Registration, recent activity and admission counts")


if __name__ == "__main__":
    cli = parser(__doc__)
    cli.add_argument("--passwords", action="store_true", help="Exercise password management and live reconnection")
    cli.add_argument("--paths", action="store_true", help="Verify player routes and confirmed joins")
    cli.add_argument("--controls", action="store_true", help="Raise capacity and end a running server")
    args = cli.parse_args()
    if args.controls and (args.passwords or args.paths):
        cli.error("--controls is a separate scenario from --paths and --passwords")
    with run(args, split=args.passwords, limit=1 if args.controls else 2) as match:
        for asset in ("/", "/app.js", "/style.css"):
            match.status(asset, auth=None)
        match.status(auth=None, status=401)
        match.status(auth=secrets.token_hex(32), status=401)
        if args.controls:
            controls(match)
        elif args.passwords:
            from passwords import exercise
            exercise(match, args.paths)
        else:
            admission(match, args.paths)
