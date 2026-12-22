"""Run headless Fieldwork matches against the standalone directory on loopback."""
import argparse
from contextlib import ExitStack
import os
from pathlib import Path
import re
import secrets
import select
import socket
import subprocess
import tempfile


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


def expect(process, pattern):
    if not select.select([process.stdout], [], [], 8)[0]:
        raise TimeoutError(f"Waiting for {pattern!r} from {process.args}")
    line = process.stdout.readline().decode().strip()
    match = re.fullmatch(pattern, line)
    if not match:
        raise AssertionError(f"Expected {pattern!r}, got {line!r} from {process.args}")
    return match


def check(directory, arena, named, root, stack):
    cert, key = root / "cert.pem", root / "key.pem"
    subprocess.run([
        "openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1",
        "-nodes", "-days", "1", "-subj", "/CN=localhost",
        "-addext", f"subjectAltName=DNS:localhost,IP:{HOST}", "-keyout", key, "-out", cert,
    ], check=True, timeout=10)

    # Keep each UDP port reserved until its listener starts.
    def reserve():
        sock = stack.enter_context(socket.socket(socket.AF_INET, socket.SOCK_DGRAM))
        sock.bind((HOST, 0))
        return sock, sock.getsockname()[1]

    listener, port = reserve()
    config = root / "directory.toml"
    config.write_text(f"listen = '{HOST}:{port}'\ncertificate = '{cert}'\nprivate_key = '{key}'\n")

    def room(options=""):
        sock, port = reserve()
        secret = secrets.token_hex(32)
        path = root / f"{port}.key"
        path.write_text(secret + "\n")
        with config.open("a") as out:
            out.write(f"\n[[rooms]]\nhost = '{HOST}'\nport = {port}\nkey_file = '{path}'\n{options}\n")
        return sock, port, secret

    fixed = room("name = 'CHARLES'\nalias = 'ABCD'")
    automatic = room()
    pool = room("on_demand = true")
    if named:
        mixed = room("name = 'imn0'")

    discovery = ["--ca", cert, "--directory", HOST, "--directory-port", str(port)]

    def start(*args, secret=None):
        env = dict(os.environ, FW_ROOM_KEY=secret) if secret else None
        process = subprocess.Popen(args, cwd=root, env=env, stdout=subprocess.PIPE, bufsize=0)
        stack.callback(stop, process)
        return process

    def host(slot, seconds=60, executable=arena):
        sock, port, secret = slot
        sock.close()
        server = start(executable, "--server", "--bind", HOST, "--port", str(port), "--cert", cert,
                       "--key", key, *discovery, "--seconds", str(seconds), secret=secret)
        expect(server, f"LISTEN {port}")
        return server

    def bot(*args, client=arena):
        return start(client, "--bot", *discovery, *args, "--seconds", "1")

    def refused(reason, *args, client=arena):
        result = subprocess.run([client, "--bot", *discovery, *args, "--seconds", "3"],
                                cwd=root, capture_output=True, text=True, timeout=8)
        if not result.returncode or reason not in result.stderr or "PLAYER " in result.stdout:
            raise AssertionError((reason, result))

    def join(server, code, player=1, client=arena):
        guest = bot("--code", code, client=client)
        expect(guest, f"PLAYER {player} joined")
        expect(server, f"JOIN {player}")
        return guest

    def finish(*bots):
        for child in bots:
            out, _ = child.communicate(timeout=8)
            if child.returncode or not re.search(rb"(?m)^STATS ticks=[1-9]\d* ", out):
                raise AssertionError((child.args, child.returncode, out))

    subprocess.run([directory, "--check", config], check=True, timeout=10)
    listener.close()
    service = start(directory, config)
    expect(service, "DIRECTORY READY.*")
    refused("Room code not found", "--code", "ABCD")

    # An idle pool server receives its code only when a creator arrives.
    waiting = host(pool)
    random_host = host(automatic)
    assigned = expect(random_host, r"ROOM ([A-Z]{4})")[1]
    first = host(fixed, seconds=3)
    expect(first, "ROOM ABCD")
    guests = [join(first, "abcd"), join(random_host, assigned.lower())]
    if named:
        guests.append(join(first, "cHaRlEs", 2, named))
        mixed_host = host(mixed, executable=named)
        expect(mixed_host, "ROOM IMN0")
        guests.append(join(mixed_host, "ImN0", 1, named))
        for digit in range(1, 10):
            refused("Room code not found", "--code", f"IMN{digit}", client=named)
    finish(*guests)

    if select.select([waiting.stdout], [], [], 0)[0]:
        raise AssertionError(f"Unexpected output before CREATE: {waiting.stdout.readline()!r}")
    creator = bot("--create")
    code = expect(creator, r"ROOM ([A-Z]{4})")[1]
    expect(waiting, f"ROOM {code}")
    expect(creator, "PLAYER 1 joined")
    expect(waiting, "JOIN 1")
    finish(creator, join(waiting, code.lower(), 2))
    refused("Service busy", "--create")

    if first.wait(timeout=6):
        raise AssertionError("First named host failed")
    refused("Room code not found", "--code", "ABCD")
    if named:
        refused("Room code not found", "--code", "CHARLES", client=named)
    restarted = host(fixed)
    expect(restarted, "ROOM ABCD")
    finish(join(restarted, "charles", client=named) if named else join(restarted, "ABCD"))
    # Loss of discovery does not end a running game. On reconnect, an
    # on-demand host must keep its invitation, never accept another CREATE.
    stop(service)
    if named:
        # Configure the other nine after proving that they stay unavailable
        # by default. Each now has its own secret and destination.
        additional = [(i, room(f"name = 'imn{i}'")) for i in range(1, 10)]
    service = start(directory, config)
    expect(service, "DIRECTORY READY.*")
    expect(waiting, f"ROOM {code}")
    refused("Service busy", "--create")
    returning = bot("--code", code)
    expect(returning, r"PLAYER [0-9]+ joined")
    finish(returning)
    print("PASS  On-demand code retained across a directory restart")
    print("PASS  Fieldwork aliases, generated codes, CREATE, offline lookup and host restart")
    if named:
        print("PASS  Named joins for CHARLES and imn0, unassigned IMN1 through IMN9 unavailable")
        expect(mixed_host, "ROOM IMN0")
        servers = [(i, host(slot, executable=named)) for i, slot in additional]
        for i, server in servers:
            expect(server, f"ROOM IMN{i}")
        guests = [join(server, f"imn{i}", client=named) for i, server in servers]
        last = bot("--code", "imn0", client=named)
        expect(last, r"PLAYER [0-9]+ joined")
        expect(mixed_host, r"JOIN [0-9]+")
        finish(last, *guests)
        print("PASS  IMN0 through IMN9 simultaneously routed to ten distinct dedicated servers")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("arena", type=Path)
    parser.add_argument("named", nargs="?", type=Path, help="arena built with named room support")
    args = parser.parse_args()
    os.umask(0o077)
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        check(args.directory.resolve(), args.arena.resolve(), args.named and args.named.resolve(),
              Path(tmp).resolve(), stack)
