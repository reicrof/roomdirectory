# RoomDirectory

A Rust directory and UDP relay for Fieldwork games. The game runs on the host's
computer. Each dedicated server or in-game host that connects gets one room.
An idle directory has zero rooms and runs no game processes.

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

Forward UDP 42001 to the Pi. Discovery, UDP hole punching and relay share
the port. Hosts need the public directory certificate and an updated
[Fieldwork build](integrations/README.md). The Pi keeps the private key.

## Room limit

The Pi installer and [sample configuration](deploy/directory.example.toml)
set a single shared limit. Edit this line above `[admin]` in
`/etc/room-directory/directory.toml` to choose 1 through 16 concurrent games.

```toml
room_limit = 8
```

Validate and restart during a quiet period using the
[deployment instructions](deploy/README.md#room-limit-and-lifetime).
For a live change, press **l** in the terminal or choose **Edit limits**
in the browser. These overrides expire on service restart. You cannot
lower the limit below the number of active and reconnecting rooms.

- Each source IPv4 address can hold two rooms and attempt four new
  registrations in ten seconds. Machines behind the same NAT may share a limit.
- Hosts report connected players even when the admin interface is disabled.
  A room expires after `idle_s` seconds empty (default 600, range 5–86,400)
  or after 24 hours total. The F2 localhost client counts as a connected
  player. The in-process host and unclaimed tickets do not count.
- A clean quit immediately frees capacity. After an unexpected loss, the
  host gets 30 seconds from detection to reclaim the same room. The hold
  counts toward the limit. Reclaiming a held room works at capacity.
- The directory starts empty on restart. Plan maintenance between matches.
  A restart interrupts relayed games and clears invitations and passwords.

## Room codes

**Randomly generated codes** starts checked. Uncheck it to assign the lowest
free code from `IMN0` through `IMN9`, then four random letters if all ten are
taken. Changing mode affects future allocations. Existing codes survive
mode changes and reconnects. The Pi saves the choice in `code_mode_file`.

For example, if `IMN0` disconnects while `IMN1` is active, the next room
gets `IMN2`. After the hold ends the next assignment can use `IMN0` again.
Clean quit or **End** frees an IMN code immediately. Random codes have a
60-second reuse delay. A code can lead to a different match later.

## Protocol and limits

Fieldwork uses QUIC over UDP with TLS 1.3 and ALPN `fieldwork/2`. The host
registers its protocol ID, temporary certificate fingerprint and private
resume token on the first bidirectional stream. A client looks up a code
with a matching protocol. The directory sends a fresh single-use ticket
to the host, then returns the ticket and the host fingerprint to the client
after confirmation. The server checks expiry, capacity and ticket use.
Fieldwork sets the playable seat count with `FW_NET_PLAYERS` in
`src/fieldwork/players.h`. The directory accepts reports across the whole
64-bit participant mask, with one bit reserved for the local host. The relay
also allows 16 extra routes per room for pending joins and departing
clients, subject to the shared 512-route limit. Changing the game capacity
within this range does not require rebuilding the directory.

The directory uses observed UDP endpoints to offer a hole punch when both
public endpoints qualify. A failed or unavailable punch uses the relay.
A LAN client joining by code can therefore report Relay. The default
aggregate relay budget is 32,768 KiB/s, adjustable via `relay_kib_s`.
An explicit `relay_port` can separate relay and discovery if needed.

The control connection budget covers one host for each room plus one full
party of incoming players. The directory can hold a full party at password
prompts. It checks at most two passwords concurrently and limits answers
to 16 per source address per ten seconds. The
service requires QUIC address validation and allows 32 connection attempts
per ten seconds per source IPv4 address. Requests and ticket offers have
five-second deadlines. Eight seconds without a heartbeat signals host loss.

## Terminal administration

Use the same directory and admin settings over SSH. No tunnel or browser
is needed. On the Pi, run `sudo room-directory status`. From Linux, run

```sh
ssh -t charles@directory.local 'sudo room-directory status'
```

The view refreshes every two seconds. Use the arrow keys or **j/k** to
select a room, **Enter** to expand its players and **/** to find a code. **Tab** cycles between rooms, activity and traffic. **?** lists the
controls. **q** quits. Confirm changes with **y** or cancel with **Esc**.
The client pauses refresh while you confirm an edit and rejects an edit
if the directory has changed since you opened it.

| Keys | Action |
| --- | --- |
| c | Toggle random or lowest available IMN codes |
| p / e | Pause or resume admissions to the selected room / end it |
| w / x | Set or remove the selected room’s password |
| a / g | Toggle all admissions / new rooms |
| l | Change the shared room limit |
| b / i | Set relay bandwidth / empty-room timeout |
| r | Refresh immediately |

Use `status --once` for a plain-text snapshot. Redirection also selects
this mode. The command reads the private token file and loopback address
from `[admin]` in `/etc/room-directory/directory.toml`. To use another
configuration, run `room-directory status /path/to/directory.toml` on the
directory host. The service must be running with the admin listener enabled.

## Live admin dashboard

The dashboard ships inside the executable. It requires no additional web
server or frontend build. For a local checkout, generate a private token file
in the same directory as your config. The command refuses to overwrite a file.

```sh
(set -C; umask 077; openssl rand -hex 32 > admin.secret)
```

Place the following section after the TLS settings.

```toml
[admin]
listen = "127.0.0.1:42080"
token_file = "admin.secret"
# Optional. Use a dedicated path in a writable state directory to persist changes.
# code_mode_file = "/var/lib/room-directory/code-mode"
```

Start the directory and open [the local dashboard](http://127.0.0.1:42080).
Sign in with the token from the file. For remote access use the
[Pi SSH tunnel instructions](deploy/README.md#access-the-dashboard-from-linux).
The server refuses public admin bind addresses.

Expand a room to see each player's peer number, ping and route (direct,
UDP hole punch or relay). **Host RTT** measures the separate connection
between the server and directory. `GET /api/status` reports aggregate
route counts in `paths`. A room’s `players` is null without a report, empty
with no connected players, or an array of `{peer, path, ping_ms}`.
A pending ping is null. Tickets issued and players connected are different
counts. Activity keeps the last 100 events and ten minutes of samples.

**Pause** blocks new admissions. **End** retires the room, stops its relay
traffic and asks the stock game server to exit. A modified host can keep
direct connections open. Disabling hosting blocks new rooms while letting
running matches continue. Lowering the idle timeout can immediately end
a game that has already been empty that long.

### Optional room passwords

A new room starts open. Set its password before sharing the code. Choose
8–128 UTF-8 bytes without control characters. The directory checks the
password before admitting a new player and keeps an Argon2id hash in memory
for that match. A returning player with valid game credentials can resume.
An unrelated host that later gets the same code starts with an open room.

### Admin API

For automation, send the admin token as a Bearer token on each request.
Read `GET /api/status` first. Include its current `instance` and `revision`
in each JSON object below and use `Content-Type: application/json`. On a
409 conflict, fetch the status again and verify the target before retrying.

| Request | Additional required JSON fields |
| --- | --- |
| `POST /api/codes` | Set `random_codes` to a boolean. Status includes the policy and `next_code` (null if the next assignment uses random letters). |
| `POST /api/limits` | Send all three integers from `limits` at the top level. Edit `room_limit`, `relay_kib_s` or `idle_s` as needed. |
| `POST /api/hosting` | `enabled` controls new hosting. |
| `POST /api/admission` | `paused` and `room`. Use null for all rooms. |
| `POST /api/password` | `room` and `password`. Use null for the password to clear it. |
| `POST /api/terminate` | `room` ends that match or reconnect hold. |

Use the current numeric `rooms[].id` for `room`. IDs last for a match,
including its reconnect hold. Never use the row position or room code as
the ID. After a restart or conflict, reload status and verify the target.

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

The integration tests run real Crosswind processes on loopback with temporary
certificates. They require Python 3, OpenSSL and a [Concourse build](integrations/README.md).
The web test uses Node, Playwright and Chromium.

```sh
rd=target/release/room-directory
concourse=/path/to/Fieldwork/zig-out/test/bin/concourse
cargo test --locked -- --include-ignored
./tests/admin.sh
node tests/admin_ui.js
python3 -B tests/status.py "$rd"
python3 -B tests/automatic_codes.py "$rd" "$concourse"
python3 -B tests/fieldwork.py "$rd" "$concourse"
python3 -B tests/hosting.py "$rd" "$concourse" --dedicated
python3 -B tests/hosting.py "$rd" "$concourse" --full
python3 -B tests/hosting.py "$rd" "$concourse" --controls
python3 -B tests/hosting.py "$rd" "$concourse" --outage
python3 -B tests/admin.py "$rd" "$concourse" --controls
python3 -B tests/admin.py "$rd" "$concourse" --passwords --paths
python3 -B tests/routes.py "$rd" "$concourse" --shared-port --outage --full
python3 -B tests/routes.py "$rd" "$concourse"
```
