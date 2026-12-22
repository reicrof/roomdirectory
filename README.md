# RoomDirectory

A small, standalone Rust directory for the Fieldwork v2 room protocol. The Pi
stays online while the game servers can come and go. Friends use a room name
or code to obtain an address and a single-use ticket, then play directly on
the dedicated server. The directory never runs the game or carries its traffic.

**IMN0 through IMN9 are permanently reserved for the operator.** Names ignore
case. Each assignment needs an explicit server and a separate registration
key. An unused or disconnected name returns "Room code not found". A host
cannot request another name or advertise an arbitrary destination.

## Try a named room

The [Pi setup guide](deploy/README.md) covers installation, credentials,
certificates and the systemd unit. The [sample config](deploy/directory.example.toml)
has a single room and a loopback listener. Paths in TOML resolve relative to
the configuration file. For example, on a Pi with LAN address 192.168.1.50
and DNS record rooms.example.com, use a configuration like this.

```toml
listen = "192.168.1.50:42001"
certificate = "directory.pem"
private_key = "directory.key"

[[rooms]]
name = "imn0"
alias = "PINE"
host = "game.example.com"
port = 42000
key_file = "imn0.secret"
```

Set the listener to an address on the Pi. Set the room's host to a DNS name
or IP address that **players** can reach. When the host's IP changes, updating
its DNS record keeps the same room name. A dynamic DNS client, router setup,
relay and NAT traversal are outside this program. For private testing, all
machines can also use a shared VPN with reachable addresses.

Run the game on the machine that owns the room. Use a game certificate valid
for game.example.com. Transfer only this host's registration secret to a
private file on that machine. Use the server and client built from the
Fieldwork room-hosting branch, tested at `294e9c7`.

```sh
FW_ROOM_KEY="$(cat imn0.secret)" ./arena --server --bind 0.0.0.0 --port 42000 \
  --directory rooms.example.com --directory-port 42001 \
  --cert game.pem --key game.key --ca roots.pem
```

An unchanged client joins by alias. Players need a CA bundle that trusts
both servers. They never need a registration key or a TLS private key.

```sh
./arena --directory rooms.example.com --directory-port 42001 --ca roots.pem --code PINE
```

The [optional client patch](integrations/README.md) lets friends type
`--code imn0` or enter a 3–24 character name in the menu. Stock clients
only accept four letters or four digits. Both forms of the same room
go to the same host. An alias is optional. When set, the host reports
the alias so an unchanged host can display it too.

**A reserved name controls hosting.** Anyone who knows or guesses it can
ask for a ticket. Use the game's admission rules or a private network to
restrict who plays. Changing the config or credentials requires restarting
the directory. Existing admitted players stay connected to the game.

## Other room types

Configure up to 16 hosts. All entries require a unique advertised host/port
pair and a distinct private key file containing the 64 hexadecimal characters
from `openssl rand -hex 32`. Keep both registration and TLS private keys at
mode 0600. The service accepts one registration per key at a time.

- A **named** host gets its configured name each time it registers. Names
  contain only ASCII letters and digits. Names and aliases must be unique
  even when the host is offline.
- A **random** host omits `name` and `alias`. It receives four random letters
  when it registers. The directory excludes every reserved or configured
  name and every current assignment. Retired codes stay out of circulation
  for 60 seconds in the running process.
- A **waiting** host opts into `--create`. Start one dedicated server per
  slot in advance. A create request selects a waiting host with the same
  game protocol. The first accepted request assigns it a random code. When
  no waiting host is free, the client gets "Service busy". With no pool
  configured, creation is disabled.

```toml
[[rooms]]
host = "game.example.com"
port = 42002
key_file = "pool1.secret"
on_demand = true
lease_file = "/var/lib/room-directory/pool1.lease"
```

Every waiting host needs its own writable lease path. By default the name is
the key path with `.lease` appended. With systemd use the state directory
shown above. The service records only the generated code before publishing
it. A disconnect or a directory restart preserves that assignment. This
prevents a second party from claiming a live match. An explicit host QUIT
releases it. After a crash or a lost QUIT, a replacement host using the
same key inherits the code. To retire it manually, stop that game server and
the directory, confirm the match has ended, archive that lease file, then
restart both. Never clear a lease while the match is live.

## Protocol and limits

Fieldwork uses QUIC over UDP with TLS 1.3 and ALPN `fieldwork/2`. The first
bidirectional stream carries length-prefixed control messages. A server
registers with its game protocol ID and secret. A lookup only matches the
same protocol. The directory generates a fresh 32-byte ticket, forwards it
to that host and waits for confirmation before giving the client its
destination. The game server checks ticket expiry, single use, capacity
and locks. The directory accepts neither executable paths nor connection
destinations over the wire.

The service uses one Tokio event loop, limits concurrent control sessions
to 48, requires QUIC address validation and allows 32 connection attempts
per 10 seconds per IPv4 address or IPv6 /64. Requests and ticket offers
have five-second deadlines. Eight seconds without a host heartbeat removes
its live listing. The service does not log secrets or tickets. The admin
listener is disabled by default. Source code in this crate forbids unsafe Rust. The
QUIC and TLS libraries use their own native platform and crypto code.

## Live admin dashboard

The dashboard ships inside the executable. It requires no additional web
server or frontend build. For a local checkout, generate a private token file
in the same directory as your config. The command refuses to overwrite a file.

```sh
(set -C; umask 077; openssl rand -hex 32 > admin.secret)
```

Place the following section after the TLS settings and before `[[rooms]]`.

```toml
[admin]
listen = "127.0.0.1:42080"
token_file = "admin.secret"
```

Start the directory and open [the local dashboard](http://127.0.0.1:42080).
Sign in with the token from the file. For remote access use the
[Pi SSH tunnel instructions](deploy/README.md#optional-admin-panel).
The server refuses public admin bind addresses and reused room credentials.

Inspect online and offline hosts, round-trip times, heartbeats, room codes,
tickets, refusals and recent activity. Click a code to copy it. The IMN filter
shows the configured reserved names. Unassigned names remain reserved.
Player counts and game traffic are known only to the game servers.

Pause and resume admissions for one host or the whole directory. Global
resume preserves individual pauses. Current matches and tickets that have
already been issued stay valid. These controls, the last 100 events and
ten minutes of two-second samples reset on process restart. A stale action
is rejected if another operator, host change or restart has changed its target.

## Build and test

Use a current stable Rust toolchain on Linux. The Pi target is **64-bit**
Raspberry Pi OS. Cross-compiling requires Clang and GNU binutils on the
build host. Neither Rust nor a compiler is required on the Pi.

```sh
cargo test --locked
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo build --release --locked
rustup target add aarch64-unknown-linux-musl
./tools/build-pi4.sh
./tools/package-pi4.sh
```

The archive and its SHA-256 file are in `dist/`. Validate locally with
`target/release/room-directory --check directory.toml`. Start the listener
by omitting `--check`. The check reads the configuration, keys and certificate
chain without binding the socket. It does not check public reachability.

The optional end-to-end test uses Python 3, OpenSSL and real headless
Fieldwork processes on loopback. Omit the last argument to test only the
stock binary. See [the integration instructions](integrations/README.md)
to build both executables outside your existing checkout.

```sh
python3 tests/fieldwork.py target/release/room-directory /path/to/arena-stock /path/to/arena-named
python3 -B tests/admin.py target/release/room-directory /path/to/arena-stock
```
