"""Issue temporary rooms to Crosswind hosts and join them over real QUIC."""
from contextlib import contextmanager, suppress
import os
import signal
import subprocess
import time

from fieldwork import HOST, expect, finish, parser, run, stop


def dedicated(match):
    @contextmanager
    def launch(seconds):
        args = [*match.discovery, "--host-dedicated", "--bot", "--duel", "--bind", HOST,
                "--capacity", "3", "--seconds", str(seconds)]
        # A private process group lets us detect and clean up a surviving server.
        with subprocess.Popen(args, cwd=match.root, env=match.env, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                              bufsize=0, start_new_session=True) as parent:
            try:
                yield parent
            finally:
                stop(parent)
                try:
                    os.killpg(parent.pid, 0)
                except ProcessLookupError:
                    pass
                else:
                    with suppress(ProcessLookupError):
                        os.killpg(parent.pid, signal.SIGKILL)
                    raise AssertionError("Dedicated server survived its parent")

    with launch(11) as owner:
        code = expect(owner, r"ROOM ([A-Z]{4})")[1]
        expect(owner, "PLAYER 1 joined")
        state = match.verify({code: {1: "direct"}})
        assert state["totals"]["issued"] == 0
        # Only the child logs JOIN. Check all seats via the directory.
        punched = match.join(None, code, 2, "--duel", "--route", "punch")
        relayed = match.join(None, code, 3, "--duel", "--route", "relay")
        match.refused("Room full", "--code", code)
        state = match.verify({code: {1: "direct", 2: "punch", 3: "relay"}})
        assert state["rooms"][0]["issued"] == state["totals"]["issued"] == 2
        for player in (punched, relayed, owner):
            stats = finish(player)
            assert stats["rx"] and stats["tx"], stats
    match.verify({})
    match.refused("Room code not found", "--code", code)
    print("PASS  Dedicated host joined directly, friends used two tickets and the code retired", flush=True)

    with launch(60) as owner:
        code = expect(owner, r"ROOM ([A-Z]{4})")[1]
        expect(owner, "PLAYER 1 joined")
        state = match.verify({code: {1: "direct"}})
        match.change(state, "terminate", room=state["rooms"][0]["id"])
        out, err = owner.communicate(timeout=7)
        assert owner.returncode and b"Room ended by administrator" in err, (out, err)
    match.verify({})
    match.refused("Room code not found", "--code", code)

    match.change(match.status(), "hosting", enabled=False)
    with launch(60) as owner:
        out, err = owner.communicate(timeout=7)
        assert owner.returncode and b"disabled" in err.lower(), (out, err)
        assert b"ROOM " not in out and b"PLAYER " not in out, out
    match.change(match.status(), "hosting", enabled=True)
    match.verify({})
    print("PASS  Administrator shutdown and disabled hosting left no server running")


def controls(match):
    def host():
        child = match.game("--host", "--bot", "--duel", stderr=subprocess.PIPE)
        return child, expect(child, r"ROOM ([A-Z]{4})")[1]

    playing, first = host()
    player = match.join(playing, first, 1, "--duel", "--route", "relay", seconds=60)
    occupied = {first: {1: "relay"}}
    match.verify(occupied)
    started = time.monotonic()
    idle, second = host()
    before = match.verify({**occupied, second: {}})
    assert before["limits"] == dict(room_limit=2, relay_kib_s=32768, idle_s=600)
    room = next(r["id"] for r in before["rooms"] if r["name"] == first)

    limits = dict(room_limit=2, relay_kib_s=256, idle_s=5)
    for key, values in (("room_limit", (0, 1, 17)), ("relay_kib_s", (15, 32769)), ("idle_s", (4, 86401))):
        for value in values:
            match.change(before, "limits", **{**limits, key: value}, status=400)
        match.change(before, "limits", **{k: v for k, v in limits.items() if k != key}, status=400)
    assert match.status()["limits"] == before["limits"]
    changed = match.change(before, "limits", **limits)
    assert changed["limits"] == limits and changed["revision"] > before["revision"]
    match.change(before, "limits", **before["limits"], status=409)
    match.change(before, "terminate", room=room, status=409)

    # Both games have a local pilot. Only the remote player prevents expiry.
    out, err = idle.communicate(timeout=10)
    assert idle.returncode and b"Room expired after inactivity" in err, (out, err)
    assert time.monotonic() - started >= 5
    current = match.verify(occupied)
    assert current["limits"] == limits
    assert player.poll() is None and playing.poll() is None
    match.refused("Room code not found", "--code", second)
    reduced = match.change(current, "limits", **dict(limits, room_limit=1))
    assert reduced["hosting"]["limit"] == reduced["limits"]["room_limit"] == 1
    match.refused("Service busy", "--host")
    print("PASS  Live limits, stale revisions and idle expiry with another room relaying", flush=True)

    ended = match.change(reduced, "terminate", room=room)
    assert ended["revision"] > reduced["revision"]
    out, err = playing.communicate(timeout=5)
    assert playing.returncode and b"Room ended by administrator" in err, (out, err)
    match.verify({})
    match.refused("Room code not found", "--code", first)
    # Closing the relay may prevent delivery of the game's final QUIC packet.
    stop(player)
    print("PASS  Administrator ended the occupied room and retired its invitation")


def full(match):
    host = match.game("--host", "--bot", "--duel", seconds=12)
    code = expect(host, r"ROOM ([A-Z]{4})")[1]
    clients = [match.join(host, code, seat, "--duel", "--route", "relay") for seat in range(1, 16)]
    match.refused("Room full", "--code", code)
    match.verify({code: {seat: "relay" for seat in range(1, 16)}})
    for client in clients:
        assert finish(client)["rx"]
    stats = finish(host)
    assert stats["peak"] == stats["joins"] == 15
    print("PASS  Local player plus fifteen guests, sixteenth guest refused")


def outage(match):
    # Lose the host's control path and the client's relay path at the
    # same time. Neither side may need a new code, ticket or game seat.
    blocked_host, local_port = match.forward()
    blocked_game, via = match.remote()
    host = match.game("--host", "--bot", "--directory-port", str(local_port), seconds=17)
    code = expect(host, r"ROOM ([A-Z]{4})")[1]
    guest = match.join(host, code, 1, *via, "--route", "relay", seconds=14)
    before = match.verify({code: {1: "relay"}})
    match.change(before, "hosting", enabled=False)
    blocked_host.set()
    blocked_game.set()
    held = match.wait_for("host reservation", lambda s: s["hosting"]["reserved"] == 1)
    assert held["rooms"][0]["reserved"] and held["rooms"][0]["id"] == before["rooms"][0]["id"]
    blocked_host.clear()
    expect(host, f"ROOM {code}")
    blocked_game.clear()
    expect(guest, "PLAYER 1 resumed")
    expect(host, "RESUMED 1")
    resumed = match.verify({code: {1: "relay"}})
    assert not resumed["hosting"]["enabled"] and resumed["totals"]["issued"] == 1
    assert resumed["rooms"][0]["id"] == before["rooms"][0]["id"]
    match.change(resumed, "hosting", enabled=True)
    # A second player sees an explicit end instead of retrying the dead match.
    late = match.join(host, code, 2, seconds=30)
    finish(guest, resumes=1)
    assert finish(host, resumes=1)["joins"] == 2
    assert late.wait(timeout=3) != 0
    match.verify({})
    print("PASS  Code reclaim while paused, same-seat resume, and intentional host shutdown")


def mixed(match):
    playing = match.game("--host", "--bot", "--duel", "--threaded", "--capacity", "2", seconds=10)
    first = expect(playing, r"ROOM ([A-Z]{4})")[1]
    online = match.status()
    assert online["hosting"]["active"] == 1
    paused = match.change(online, "hosting", enabled=False)
    assert paused["hosting"] == dict(enabled=False, limit=2, active=1, reserved=0)
    match.change(online, "hosting", enabled=True, status=409)
    match.refused("disabled", "--host")
    # A pause only gates new hosts. Existing invitations must still work.
    guest = match.join(playing, first, 1, "--duel")
    relayed = match.join(playing, first, 2, "--duel", "--route", "relay")
    match.refused("Room full", "--code", first)
    assert match.change(paused, "hosting", enabled=True)["hosting"]["enabled"]

    server = match.game("--host", "--server", "--bind", HOST, seconds=8)
    second = expect(server, r"ROOM ([A-Z]{4})")[1]
    assert first != second
    match.refused("Service busy", "--host")
    alone = match.join(server, second, 1, "--duel", "--route", "punch")
    match.verify({first: {1: "punch", 2: "relay"}, second: {1: "punch"}})
    print("PASS  Host issuance, admin pause and resume, room limits, default punch and forced relay", flush=True)

    for client in (guest, relayed, alone):
        stats = finish(client)
        assert stats["rx"] and stats["tx"], stats
    remote_only = finish(server)
    host = finish(playing)
    assert remote_only["peak"] == remote_only["joins"] == 1 and not remote_only["hits"], remote_only
    assert host["peak"] == host["joins"] == 2 and host["kills"] > 0, host
    # A clean quit should free both slots without waiting for the outage grace period.
    match.verify({}, timeout=3)
    match.refused("Room code not found", "--code", first)
    match.refused("Room code not found", "--code", second)
    print("PASS  Local host duel, guest-only dedicated simulation and prompt code retirement")


if __name__ == "__main__":
    cli = parser(__doc__)
    cli.add_argument("--split-port", action="store_true", help="Use a distinct UDP port for relay")
    cases = cli.add_mutually_exclusive_group()
    cli.set_defaults(scenario=mixed)
    cases.add_argument("--full", action="store_const", dest="scenario", const=full,
                       help="Play with fifteen relayed guests")
    cases.add_argument("--outage", action="store_const", dest="scenario", const=outage,
                       help="Test disconnect and resume")
    cases.add_argument("--controls", action="store_const", dest="scenario", const=controls,
                       help="Change live limits, expire idle rooms and end a game")
    cases.add_argument("--dedicated", action="store_const", dest="scenario", const=dedicated,
                       help="Start a local dedicated server and play in its first seat")
    args = cli.parse_args()
    with run(args, split=args.split_port) as match:
        args.scenario(match)
