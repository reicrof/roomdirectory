"""Issue temporary rooms to ordinary Crosswind hosts and join them over real QUIC."""
import argparse
from contextlib import ExitStack, closing, contextmanager, suppress
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import re
import secrets
import signal
import socket
import subprocess
import tempfile
import time

from fieldwork import HOST, expect, stop
from passwords import forward


def check(directory, arena, root, stack, split, outage, full, controls=False, host_dedicated=False):
    cert = root / "directory.pem"
    subprocess.run([
        "openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1",
        "-nodes", "-days", "1", "-subj", "/CN=directory.test",
        "-addext", "subjectAltName=DNS:directory.test", "-keyout", root / "directory.key", "-out", cert,
    ], check=True, timeout=10)
    token = secrets.token_hex(32)
    (root / "admin.secret").write_text(token + "\n")

    def reserve(kind=socket.SOCK_DGRAM):
        sock = stack.enter_context(socket.socket(socket.AF_INET, kind))
        sock.bind((HOST, 0))
        return sock, sock.getsockname()[1]

    udp, port = reserve()
    relay, relay_port = reserve() if split else (udp, port)
    tcp, admin_port = reserve(socket.SOCK_STREAM)
    config = root / "directory.toml"
    config.write_text(f"""
listen = '{HOST}:{port}'
relay_port = {relay_port}
guest_rooms = 2
certificate = 'directory.pem'
private_key = 'directory.key'
[admin]
listen = '{HOST}:{admin_port}'
token_file = 'admin.secret'
""")

    def admin(state=None, action="hosting", status=200, **fields):
        headers = {"Authorization": "Bearer " + token}
        with closing(HTTPConnection(HOST, admin_port, timeout=4)) as conn:
            if state is None:
                conn.request("GET", "/api/status", headers=headers)
            else:
                headers.update({"Origin": f"http://{HOST}:{admin_port}", "Content-Type": "application/json"})
                body = dict(instance=state["instance"], revision=state["revision"], **fields)
                conn.request("POST", "/api/" + action, json.dumps(body), headers)
            response = conn.getresponse()
            data = response.read()
        assert response.status == status and token.encode() not in data, (action, response.status, status)
        if status == 200:
            return json.loads(data)

    # The only credential supplied to any game process is the public directory CA.
    env = os.environ.copy()
    for name in ("FW_ROOM_KEY", "FW_HOST_PASSWORD", "FW_ROOM_PASSWORD"):
        env.pop(name, None)
    discovery = [arena, "--directory", HOST, "--directory-port", str(port),
                 "--directory-name", "directory.test", "--ca", cert]

    def start(*args, stderr=None):
        child = subprocess.Popen(args, cwd=root, env=env, stdout=subprocess.PIPE, stderr=stderr, bufsize=0)
        stack.callback(stop, child)
        return child

    def refused(reason, *args):
        result = subprocess.run([*discovery, "--bot", *args, "--seconds", "3"], cwd=root,
                                env=env, text=True, capture_output=True, timeout=7)
        assert result.returncode and reason.lower() in result.stderr.lower(), (reason, result)
        assert "ROOM " not in result.stdout and "PLAYER " not in result.stdout, result

    def join(host, code, seat, *route, seconds=6):
        child = start(*discovery, "--bot", "--duel", "--code", code.lower(), *route, "--seconds", str(seconds))
        expect(child, f"PLAYER {seat} joined")
        if host is not None:
            expect(host, f"JOIN {seat}")
        return child

    def finish(child, resumes=0):
        out, _ = child.communicate(timeout=12)
        stats = dict(re.findall(r"(\w+)=(\d+)", out.decode()))
        assert not child.returncode and int(stats["ticks"]) > 0 and int(stats["reconnects"]) == resumes, (child.args, out)
        return {key: int(value) for key, value in stats.items()}

    def verify(expected, timeout):
        deadline = time.monotonic() + timeout
        while True:
            state = admin()
            rooms = state["rooms"]
            actual = {room["name"]: {p["peer"]: p["path"] for p in room["players"] or []} for room in rooms}
            if actual == expected and not state["guest_hosting"]["reserved"]:
                assert state["guest_hosting"] == dict(enabled=True, limit=2, active=len(expected), reserved=0)
                assert all(room["mode"] == "guest" and room["online"] and room["port"] is None for room in rooms)
                return state
            if time.monotonic() > deadline:
                raise TimeoutError((expected, actual, state["guest_hosting"]))
            time.sleep(.2)

    udp.close()
    if split:
        relay.close()
    tcp.close()
    expect(start(directory, config), "DIRECTORY READY.*")
    verify({}, 1)
    if host_dedicated:
        @contextmanager
        def launch(seconds):
            args = [*discovery, "--host-dedicated", "--bot", "--duel", "--bind", HOST,
                    "--capacity", "3", "--seconds", str(seconds)]
            # A private process group lets us detect and clean up a surviving server.
            with subprocess.Popen(args, cwd=root, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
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
            state = verify({code: {1: "direct"}}, 4)
            assert state["totals"]["issued"] == 0
            # Only the child logs JOIN. Check all seats via the directory.
            punched = join(None, code, 2, "--route", "punch")
            relayed = join(None, code, 3, "--route", "relay")
            refused("Room full", "--code", code)
            state = verify({code: {1: "direct", 2: "punch", 3: "relay"}}, 4)
            assert state["rooms"][0]["issued"] == state["totals"]["issued"] == 2
            for player in (punched, relayed, owner):
                stats = finish(player)
                assert stats["rx"] and stats["tx"], stats
        verify({}, 3)
        refused("Room code not found", "--code", code)
        print("PASS  Dedicated host joined directly, friends used two tickets and the code retired", flush=True)

        with launch(60) as owner:
            code = expect(owner, r"ROOM ([A-Z]{4})")[1]
            expect(owner, "PLAYER 1 joined")
            state = verify({code: {1: "direct"}}, 4)
            admin(state, "terminate", room=state["rooms"][0]["id"])
            out, err = owner.communicate(timeout=7)
            assert owner.returncode and b"Room ended by administrator" in err, (out, err)
        verify({}, 3)
        refused("Room code not found", "--code", code)

        admin(admin(), enabled=False)
        with launch(60) as owner:
            out, err = owner.communicate(timeout=7)
            assert owner.returncode and b"disabled" in err.lower(), (out, err)
            assert b"ROOM " not in out and b"PLAYER " not in out, out
        admin(admin(), enabled=True)
        verify({}, 3)
        print("PASS  Administrator shutdown and disabled hosting left no server running")
        return
    if controls:
        def guest_host():
            child = start(*discovery, "--host", "--bot", "--duel", "--seconds", "60", stderr=subprocess.PIPE)
            return child, expect(child, r"ROOM ([A-Z]{4})")[1]

        playing, first = guest_host()
        assert verify({first: {}}, 3)["rooms"][0]["empty_s"] >= 0
        player = join(playing, first, 1, "--route", "relay", seconds=60)
        occupied = {first: {1: "relay"}}
        verify(occupied, 5)
        started = time.monotonic()
        idle, second = guest_host()
        before = verify({**occupied, second: {}}, 3)
        assert before["limits"] == dict(relay_kib_s=32768, guest_idle_s=600)
        rooms = {room["name"]: room for room in before["rooms"]}
        assert rooms[first]["empty_s"] is None and rooms[second]["empty_s"] >= 0
        room = rooms[first]["id"]

        for rate, seconds in ((15, 5), (32769, 5), (256, 4), (256, 86401)):
            admin(before, "limits", relay_kib_s=rate, guest_idle_s=seconds, status=400)
        admin(before, "limits", relay_kib_s=256, status=400)
        admin(before, "limits", guest_idle_s=5, status=400)
        assert admin()["limits"] == before["limits"]
        limits = dict(relay_kib_s=256, guest_idle_s=5)
        changed = admin(before, "limits", **limits)
        assert changed["limits"] == limits and changed["revision"] > before["revision"]
        admin(before, "limits", **before["limits"], status=409)
        admin(before, "terminate", room=room, status=409)

        # Both games have a local pilot. Only the remote player prevents expiry.
        out, err = idle.communicate(timeout=10)
        assert idle.returncode and b"Room expired after inactivity" in err, (out, err)
        assert time.monotonic() - started >= 5
        current = verify(occupied, 4)
        assert current["limits"] == limits and current["rooms"][0]["empty_s"] is None
        assert player.poll() is None and playing.poll() is None
        refused("Room code not found", "--code", second)
        print("PASS  Live limits, stale revisions and idle expiry with another room relaying", flush=True)

        ended = admin(current, "terminate", room=room)
        assert ended["revision"] > current["revision"]
        out, err = playing.communicate(timeout=5)
        assert playing.returncode and b"Room ended by administrator" in err, (out, err)
        verify({}, 4)
        refused("Room code not found", "--code", first)
        # Closing the relay may prevent delivery of the game's final QUIC packet.
        stop(player)
        print("PASS  Administrator ended the occupied guest room and retired its invitation")
        return
    if full:
        host = start(*discovery, "--host", "--bot", "--duel", "--seconds", "12")
        code = expect(host, r"ROOM ([A-Z]{4})")[1]
        clients = [join(host, code, seat, "--route", "relay") for seat in range(1, 16)]
        refused("Room full", "--code", code)
        verify({code: {seat: "relay" for seat in range(1, 16)}}, 4)
        for client in clients:
            assert finish(client)["rx"]
        stats = finish(host)
        assert stats["peak"] == stats["joins"] == 15
        print("PASS  Local player plus fifteen guests, sixteenth guest refused")
        return
    if outage:
        # Lose the host's control path and the client's relay path at the
        # same time. Neither side may need a new code, ticket or game seat.
        proxy, local_port = reserve()
        blocked_host = forward(stack, proxy, port)
        client_proxy = stack.enter_context(socket.socket(socket.AF_INET, socket.SOCK_DGRAM))
        client_proxy.bind(("127.0.0.2", relay_port))
        blocked_game = forward(stack, client_proxy, relay_port)
        host = start(*discovery, "--host", "--bot", "--directory-port", str(local_port), "--seconds", "17")
        code = expect(host, r"ROOM ([A-Z]{4})")[1]
        guest = start(*discovery, "--bot", "--code", code, "--directory", "127.0.0.2",
                      "--directory-port", str(relay_port), "--route", "relay", "--seconds", "14")
        expect(guest, "PLAYER 1 joined")
        expect(host, "JOIN 1")
        verify({code: {1: "relay"}}, 5)
        admin(admin(), enabled=False)
        blocked_host.set()
        blocked_game.set()
        deadline = time.monotonic() + 7
        while admin()["guest_hosting"]["reserved"] != 1:
            assert time.monotonic() < deadline, "Host code was not reserved"
            time.sleep(.1)
        blocked_host.clear()
        expect(host, f"ROOM {code}")
        blocked_game.clear()
        expect(guest, "PLAYER 1 resumed")
        expect(host, "RESUMED 1")
        assert not admin()["guest_hosting"]["enabled"]
        admin(admin(), enabled=True)
        verify({code: {1: "relay"}}, 4)
        # A second player sees an explicit end instead of retrying the dead match.
        late = start(*discovery, "--bot", "--code", code, "--seconds", "30")
        expect(late, "PLAYER 2 joined")
        expect(host, "JOIN 2")
        out, _ = guest.communicate(timeout=12)
        assert not guest.returncode and b"reconnects=1" in out, out
        assert finish(host, resumes=1)["joins"] == 2
        assert late.wait(timeout=3) != 0
        verify({}, 3)
        print("PASS  Code reclaim while paused, same-seat resume, and intentional host shutdown")
        return
    playing = start(*discovery, "--host", "--bot", "--duel", "--threaded", "--capacity", "2", "--seconds", "10")
    first = expect(playing, r"ROOM ([A-Z]{4})")[1]
    online = admin()
    assert online["guest_hosting"]["active"] == 1
    paused = admin(online, enabled=False)
    assert paused["guest_hosting"] == dict(enabled=False, limit=2, active=1, reserved=0)
    admin(online, enabled=True, status=409)
    refused("disabled", "--host")
    # A pause only gates new hosts. Existing invitations must still work.
    guest = join(playing, first, 1)
    relayed = join(playing, first, 2, "--route", "relay")
    refused("Room full", "--code", first)
    assert admin(paused, enabled=True)["guest_hosting"]["enabled"]

    dedicated = start(*discovery, "--host", "--server", "--bind", HOST, "--seconds", "8")
    second = expect(dedicated, r"ROOM ([A-Z]{4})")[1]
    assert first != second
    refused("Service busy", "--host")
    # No dedicated pool is configured. CREATE must never claim a guest slot.
    refused("Admission denied", "--create")
    alone = join(dedicated, second, 1, "--route", "punch")
    verify({first: {1: "punch", 2: "relay"}, second: {1: "punch"}}, 5)
    print("PASS  Host issuance, admin pause and resume, room limits, default punch and forced relay", flush=True)

    for client in (guest, relayed, alone):
        stats = finish(client)
        assert stats["rx"] and stats["tx"], stats
    server = finish(dedicated)
    host = finish(playing)
    assert server["peak"] == server["joins"] == 1 and not server["hits"], server
    assert host["peak"] == host["joins"] == 2 and host["kills"] > 0, host
    # A clean quit should free both slots without waiting for the outage grace period.
    verify({}, 3)
    refused("Room code not found", "--code", first)
    refused("Room code not found", "--code", second)
    print("PASS  Local host duel, guest-only dedicated simulation and prompt code retirement")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("arena", type=Path)
    parser.add_argument("--split-port", action="store_true", help="Use a distinct UDP port for relay")
    cases = parser.add_mutually_exclusive_group()
    cases.add_argument("--full", action="store_true", help="Play with fifteen relayed guests")
    cases.add_argument("--outage", action="store_true", help="Test disconnect and resume on the shared port")
    cases.add_argument("--controls", action="store_true", help="Change live limits, expire idle rooms and end a game")
    cases.add_argument("--dedicated", action="store_true", help="Start a local dedicated server and play in its first seat")
    args = parser.parse_args()
    if args.outage and args.split_port:
        parser.error("--outage requires the shared UDP port")
    os.umask(0o077)
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        check(args.directory.resolve(), args.arena.resolve(), Path(tmp).resolve(), stack,
              args.split_port, args.outage, args.full, args.controls, args.dedicated)
