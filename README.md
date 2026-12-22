# RoomDirectory

A small, standalone Rust directory for the Fieldwork v2 room protocol. The Pi
stays online while the game servers can come and go. Friends use a room name
or code to obtain a single-use ticket. A dedicated server or
[player host](#player-hosted-rooms) runs the game.
With [assisted routing](#optional-udp-hole-punching-and-relay)
enabled, the Pi can help open a direct path or forward encrypted game packets.

**IMN0 through IMN9 are permanently reserved for the operator.** Names ignore
case. Each assignment needs an explicit server and a separate registration
key. An unused or disconnected name returns "Room code not found". A host
cannot request another name or advertise an arbitrary destination.

## Quick install on a Pi

With 64-bit Raspberry Pi OS Lite, SSH and a router-managed DNS hostname,
deploy the [Pi package](#build-and-test) from Linux. Substitute your Pi
login and your registered public hostname.

```sh
./tools/setup-pi.sh charles@directory.local fieldwork.mynetgear.com
```

See the [NETGEAR settings](deploy/README.md#one-time-router-setup),
[admin tunnel](deploy/README.md#access-the-dashboard-from-linux) and
[Linux game server instructions](deploy/README.md#connect-a-linux-game-host).
This setup uses UDP 42001 on the Pi, IMN0 on Linux UDP 42002, and three
optional waiting slots on Linux UDP 42003–42005.

## Player-hosted rooms

To enable **Host Game**, edit the top-level settings in the directory TOML
before any tables, then restart. Keep the existing TLS settings. This
example shares the IPv4 discovery port on the Pi.

```toml
listen = "0.0.0.0:42001"
relay_port = 42001
relay_kib_s = 32768
guest_rooms = 4
guest_idle_s = 600
```

Set `guest_rooms` to 1–16 or leave it at zero to disable hosting.
It requires [IPv4 relay](#optional-udp-hole-punching-and-relay).
You can omit `[[rooms]]` entirely when hosting is enabled.

Everyone runs an updated Crosswind client with the same directory.

```sh
./arena --directory rooms.example.com --ca roots.pem
```

Choose **Host Dedicated Game** (**F2** or `--host-dedicated`) to start a separate
server and join it automatically over localhost. Share the four letters
with friends. They type the code and press **Enter**. Your client uses one
seat and up to 15 friends can join. Closing your client ends the match.

**Host Game** (**Tab** or `--host`) runs the simulation in the game process.
Use `--host --server` to run a server independently. The host needs no
registration key, public game port or certificate file of its own. Clients
check the host's temporary certificate against the fingerprint supplied by
the directory and use hole punching with relay fallback.

- **Any compatible client can request a room.** There is no game ownership
  check. Anyone with the code can join. Passwords apply only to configured
  rooms. Public hosting can consume the Pi's relay bandwidth.
- Each source IPv4 address can hold two rooms and make four new hosting
  attempts per ten seconds. Friends behind one router share these limits.
- An issued player-hosted room expires after **10 minutes empty** by default.
  The timer starts when the directory issues the code. It stops while the
  host reports any connected players and starts over when the last one
  leaves. F2's loopback client counts. The in-process host, unclaimed
  tickets and disconnected players' reserved seats don't count. The optional
  `guest_idle_s` requires `guest_rooms` above zero and accepts 5–86,400 seconds.
  Operator-managed rooms are exempt. The timeout works even with the
  dashboard disabled.
- Temporary rooms last at most 24 hours. Quitting ends the match. If the
  host loses its control connection, the directory holds the code for up to
  30 seconds for that same session. A restart clears temporary assignments.
- **Player hosting** in the dashboard pauses new hosts until resumed or
  the service restarts. Existing rooms still accept joins and reconnects.
  Use the room's admission control to pause new joins separately.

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
its DNS record keeps the same room name. The router handles dynamic DNS.
The default setup requires a reachable game port. For private testing,
all machines can also use a shared VPN with reachable addresses.

Run the game on the machine that owns the room. Use a game certificate valid
for game.example.com. Transfer only this host's registration secret to a
private file on that machine. Use the server and client built from the
Fieldwork room-hosting branch.

```sh
FW_ROOM_KEY="$(cat imn0.secret)" ./arena --server --bind 0.0.0.0 --port 42000 \
  --directory rooms.example.com --directory-port 42001 \
  --cert game.pem --key game.key --ca roots.pem
```

Older clients can join open rooms by alias. Players need a CA bundle that trusts
both servers. They never need a registration key or a TLS private key.

```sh
./arena --directory rooms.example.com --directory-port 42001 --ca roots.pem --code PINE
```

Current Crosswind clients can type `--code imn0` or enter a 3–24 character
room name in the menu. Older clients accept four letters or four digits.
Both forms of the same room go to the same host. The optional alias is also
the name shown to the host. The [legacy patch](integrations/README.md)
only adds names to older clients.

**A reserved name controls hosting.** By default anyone with the name can
ask for a ticket. Enable [room passwords](#optional-room-passwords) to
restrict new admissions. Existing players stay connected to the game.

## Optional UDP hole punching and relay

For a new installation, set `relay_port` to the port of the IPv4 listener.
For example, place `relay_port = 42001` below `listen` in the TOML above.
Discovery, hole punching and relay then share one UDP socket on the Pi.
Forward UDP 42001 to that same port on the Pi. Existing deployments with
`relay_port = 42006` can keep both UDP ports. Omit `relay_port` for direct
connections only. See the [Pi instructions](deploy/README.md#optional-udp-hole-punching-and-relay).

For configured servers, rebuild the host and player and add `--route auto`
to **both** commands above. The same option works with `--create` and a
waiting server. Clients that omit it dial the advertised address directly.
Player-hosted rooms have no advertised address and start at step 2 even
with the default join options.

1. **Direct QUIC**. The client probes the advertised game port for 350 ms.
2. **UDP hole punch**. Both game sockets prove their observed address to the
   directory. When the directory sees two public IPv4 endpoints, it shares
   those endpoints with the pair. Both send probes to open the path. The
   client waits up to one second. See [RFC 5128 §3.3](https://www.rfc-editor.org/rfc/rfc5128.html#section-3.3).
3. **Active relay**. If punching is unavailable or times out, the Pi forwards
   the game's encrypted QUIC packets between the two proven sockets. Only
   this route uses the Pi's bandwidth for the duration of the game.

An initial QUIC timeout after a successful probe can also advance to the
next route. Players verify configured servers against the room hostname
on every route. Use `--route punch` on a player to skip the
advertised endpoint or `--route relay` to require the relay. Each Fieldwork
session keeps one UDP socket for discovery, probes, play and reconnects.
Each side must use the same source IPv4 address for discovery and relay binding.

If the Pi and host share a LAN, the Pi generally sees a private host IP.
It skips punching in that case and can relay to the host's proven LAN
socket. Keep the direct game port forward if you want players to bypass
the Pi. Existing direct and punched connections survive directory outages.
A relayed connection can resume after a brief interruption on the same
mapping. Losing the mapping or restarting the relay requires joining again.

With `relay_port` enabled, the optional top-level `relay_kib_s` sets the total
forwarding budget across rooms and directions. It accepts 16–32,768 KiB/s
and defaults to 32,768 KiB/s (32 MiB/s). Forwarding counts the 20-byte relay
header on every datagram. Direct and punched game traffic bypasses this budget.

The directory accepts 32 pending or active pairs per room and 512 total.
Each direction still has a limit of 512 packets and 256 KiB per second.
The whole relay can forward up to 65,536 packets per second. Each limit
allows a one-second burst. The relay drops excess packets. Pairs with no
two-way traffic expire after 15 seconds. Active pairs expire after 90 seconds
of inactivity in either direction. Normal exits release the slot early.

## Other room types

Configure up to 16 dedicated hosts in addition to any player-hosted rooms.
Each entry requires a unique advertised host/port pair and a distinct private
key file containing 64 hexadecimal characters from `openssl rand -hex 32`.
Keep both registration and TLS private keys at mode 0600.
The service accepts one registration per key at a time.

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
  configured, `--create` is disabled. Player hosting uses its own slots.

```toml
[[rooms]]
host = "game.example.com"
port = 42002
key_file = "pool1.secret"
on_demand = true
lease_file = "/var/lib/room-directory/pool1.lease"
```

Every waiting host needs its own writable lease path on a filesystem that
supports hard links, such as ext4. The default is the key path with `.lease`
appended. With systemd use the state directory
shown above. The service records only the generated code before publishing
it. A disconnect or a directory restart preserves that assignment. This
prevents a second party from claiming a live match. An explicit host QUIT
releases it. After a crash or a lost QUIT, a replacement host using the
same key inherits the code. Ending a live room in the dashboard releases its
assignment. To retire an offline assignment manually, stop that game server and
the directory, confirm the match has ended, archive that lease file, then
restart both. Never clear a lease while the match is live.

## Protocol and limits

Fieldwork uses QUIC over UDP with TLS 1.3 and ALPN `fieldwork/2`. The first
bidirectional stream carries length-prefixed control messages. A configured
server registers with its game protocol ID and secret. A player host sends
its protocol ID, certificate fingerprint and a private resume token.
A lookup only matches the same protocol. The directory generates a fresh
32-byte ticket, forwards it to the host and waits for confirmation before
giving the client its destination. The game server checks ticket expiry,
single use, capacity and locks. The directory accepts neither executable paths nor connection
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

**Client connections** shows live players and successful joins by route.
The live count includes only confirmed game connections. A dropped client
leaves the live count while its seat is reserved. Resuming restores that
count without adding a join. A fresh join counts again. Issuing a ticket
alone never adds a client. A playing host's local seat has no network
connection and is excluded. Each room shows its current count under Status.

Counts come from registered hosts. The dashboard shows how many online
hosts report them. Older hosts can still register and issue tickets. They
contribute no samples. A route with no supporting reporters shows
**Unsupported**, or **Unknown** when no hosts report at all. The host reports
the selected path on each confirmed game connection. A client requesting
a punch that falls back to the relay counts under **Active relay**.

The directory adds new joins from each registration's reports and keeps
those totals until it restarts. A disconnected host drops out of the live
counts. When it relists, existing clients reappear without another join.
Joins during a control outage or lost before the final report can be missed.

**Player ping** lists the room-local peer number, route and smoothed game
round-trip time for every confirmed player, including the full relay trip.
**Host RTT** measures a separate connection from the host to the directory.
Enabled hosts refresh player data every two seconds and after seat changes.
A missing RTT reads **Unknown**. In `/api/status`, each room's `players` is
null without a report, empty with no active players, or an array of
`{peer, path, ping_ms}`. The dashboard receives no player addresses, credentials
or game packets.

Pause and resume admissions for one host or the whole directory. Global
resume preserves individual pauses. Current matches and tickets that have
already been issued stay valid. These controls, the last 100 events and
ten minutes of two-second samples reset on process restart. A stale action
is rejected if another operator, host change or restart has changed its target.

### Change limits or end a room

**Edit limits** changes the relay budget for existing and new connections
and the empty-room timeout for player hosts. Lowering the timeout immediately
ends any online player-hosted room that has already been empty that long.
Changes last until restart. Set `relay_kib_s` and `guest_idle_s` in the TOML
file to choose startup values.

Choose **End** on a room and confirm **End room** to remove its listing and
stop all its relay traffic immediately. The action affects only that room.

- For a player host, this retires the code and frees the slot, even if the
  directory was holding it for a reconnect.
- For a dedicated host, this blocks registration until you **Resume** that
  room's admissions or restart the directory. Resuming all admissions leaves
  the individual pause in place. Restart the game server if it has stopped.

The stock host stops the match when it receives the end notice. The directory
cannot force a modified host to close direct or punched connections. Relayed
players can see a timeout because the relay is already closed when the host
sends its final disconnect.

For automation, send the admin token as a Bearer token on each request.
Read `GET /api/status` first. Include its current `instance` and `revision`
in each JSON object below and use `Content-Type: application/json`. On a
409 conflict, fetch the status again and verify the target before retrying.

| Request | Additional required JSON fields |
| --- | --- |
| `POST /api/limits` | Copy both `relay_kib_s` and `guest_idle_s` from the status response's `limits` object into the top level of the request. Use integers for enabled features and keep disabled ones at JSON `null`. At least one feature must be enabled. |
| `POST /api/terminate` | Set `room` to the one-based integer `id` of one online or reconnecting room from the `rooms` array. Omitting it or sending `null` is invalid. |
| `POST /api/admission` | To let an ended dedicated host register again, send its numeric `room` and `"paused": false`. |

## Optional room passwords

The [Pi setup](deploy/README.md#optional-room-passwords) includes the service
account and storage permissions. For local development, run these commands
once beside the configuration file.

```sh
mkdir -m 700 passwords
(set -C; umask 077; echo '{}' > passwords/room-passwords.json)
```

Add `password_dir = "passwords"` **above** `[admin]` and `[[rooms]]`, then
restart. Without this setting all rooms are open and the controls are hidden.
With it the directory refuses to start if the private store is missing or
invalid. Turning off the admin listener alone keeps all locks in effect.

For a configured host, use **Set password** or **Protected** in the room
table to generate, replace or remove a password, even while the host is
offline. Enter 8–128 UTF-8 bytes, with no control characters. Case and spaces
matter. Avoid reusing credentials. The panel rejects the current admin
token and host keys.
Copy generated passwords before saving. Only salted Argon2id hashes persist.
The dashboard shows protections and failed attempts, never passwords or hashes.

- The lock follows the configured name, including its alias. For unnamed
  hosts the normalized host and port identify the slot. Reordering rooms
  preserves their passwords. Renaming a room or changing an unnamed endpoint
  creates a different identity. Secure it before starting that host.
- On-demand slots check both creation and joining. A prompt reserves no
  slot. The lock persists across generated codes. Use a common password for
  interchangeable pool slots.
- Players enter a password only on request. The directory sends frame 20 on
  the original QUIC stream after FIND or CREATE. A client has 60 seconds to
  send frame 21 with the UTF-8 bytes. A wrong answer closes with 110, timeout
  with 111. Unprotected rooms keep the old exchange. Older clients cannot
  join protected rooms. Headless Crosswind tests use `FW_ROOM_PASSWORD`.
- The directory verifies before offering a ticket. A pending challenge or
  offer is invalidated when the room password changes. Already-issued tickets
  stay valid until consumed or expired. Connected players and direct resumes
  with a valid game-server credential bypass the directory. An expired seat
  or a fresh game process must join again using the current password.
- There are at most 16 open prompts and 16 answers per IPv4 address or IPv6
  /64 per 10 seconds. Two verification workers and one admin writer run off
  the network loop. Each hash uses 19 MiB, two iterations and one lane
  ([OWASP Argon2id guidance](https://cheatsheetseries.owasp.org/cheatsheets/Password_Storage_Cheat_Sheet.html)).
  Overload returns 108. A separate administrator can still rotate credentials.

The authenticated `POST /api/password` endpoint accepts the current
`instance` and `revision` from `GET /api/status`, a one-based integer
`room` and an explicit `password` string or JSON `null` for removal.
The directory stages changes in a private file, rechecks the revision,
then atomically replaces the store. A stale update returns 409.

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
./tests/setup-pi.sh
./tests/install-pi.sh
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
cargo test --locked -- --include-ignored
python3 -B tests/hosting.py target/release/room-directory /path/to/arena
python3 -B tests/hosting.py target/release/room-directory /path/to/arena --dedicated
python3 -B tests/hosting.py target/release/room-directory /path/to/arena --controls
python3 -B tests/admin.py target/release/room-directory /path/to/arena --controls
python3 -B tests/hosting.py target/release/room-directory /path/to/arena --outage
python3 -B tests/hosting.py target/release/room-directory /path/to/arena --full
# Linux. Test a partial path failure, relay blackout and 16 players.
python3 -B tests/routes.py target/release/room-directory /path/to/arena --shared-port --outage --full
# Check compatibility with separate discovery and relay ports.
python3 -B tests/routes.py target/release/room-directory /path/to/arena
python3 tests/fieldwork.py target/release/room-directory /path/to/arena-stock /path/to/arena-named
python3 -B tests/admin.py target/release/room-directory /path/to/arena-stock
FW_LEGACY_ARENA=/path/to/arena-stock python3 -B tests/admin.py target/release/room-directory /path/to/arena --paths
FW_LEGACY_ARENA=/path/to/arena-stock python3 -B tests/admin.py target/release/room-directory /path/to/arena --passwords --paths
```
