"""Check real game paths, reported RTTs, relay fallback and same-seat reconnects."""
from fieldwork import HOST, expect, finish, parser, run


def server(match):
    child = match.game("--host", "--server", "--bind", HOST)
    return child, expect(child, r"ROOM ([A-Z]{4})")[1]


def mixed(match):
    first, a = server(match)
    second, b = server(match)
    clients = [
        match.join(first, a, 1, "--route", "auto"),
        match.join(first, a, 2, "--route", "punch"),
        match.join(first, a, 3, "--route", "relay"),
        match.join(second, b, 1, "--route", "relay"),
        match.join(second, b, 2, "--route", "relay"),
    ]
    totals = {"punch": 2, "relay": 3}
    match.verify({a: {1: "punch", 2: "punch", 3: "relay"}, b: {1: "relay", 2: "relay"}}, joins=totals)
    for client in clients:
        finish(client)
    match.verify({a: {}, b: {}}, joins=totals)
    print("PASS  Mixed punched and relayed clients, game RTTs and confirmed join totals across rooms")


def outage(match):
    host, code = server(match)
    blocked, via = match.remote()
    player = match.join(host, code, 1, *via, "--route", "auto", seconds=15)
    occupied = {code: {1: "relay"}}
    match.verify(occupied, joins={"relay": 1})
    blocked.set()
    match.verify({code: {}}, timeout=8, joins={"relay": 1})
    blocked.clear()
    expect(player, "PLAYER 1 resumed")
    expect(host, "RESUMED 1")
    state = match.verify(occupied, joins={"relay": 1})
    assert state["totals"]["issued"] == 1
    finish(player, resumes=1)
    print("PASS  Automatic relay fallback and same-seat resume after a UDP outage")


def full(match):
    host, code = server(match)
    clients = [match.join(host, code, seat, "--route", "relay", seconds=11) for seat in range(1, 17)]
    match.refused("Room full", "--code", code)
    match.verify({code: {seat: "relay" for seat in range(1, 17)}}, joins={"relay": 16})
    for player in clients:
        finish(player)
    match.verify({code: {}}, joins={"relay": 16})
    print("PASS  All 16 seats relayed through one game socket")


if __name__ == "__main__":
    cli = parser(__doc__)
    cli.add_argument("--outage", action="store_true", help="Also test fallback/resume using 127.0.0.2")
    cli.add_argument("--full", action="store_true", help="Also relay 16 simultaneous players")
    cli.add_argument("--shared-port", action="store_true", help="Share one UDP port for QUIC and relay")
    args = cli.parse_args()
    scenarios = [mixed]
    if args.outage:
        scenarios.append(outage)
    if args.full:
        scenarios.append(full)
    for scenario in scenarios:
        with run(args, split=not args.shared_port) as match:
            scenario(match)
