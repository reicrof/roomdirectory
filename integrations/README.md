# Crosswind with RoomDirectory

Build a current Fieldwork checkout with `zig build -j4 demo`. Use the same game
protocol on all machines. The Pi supplies discovery and relay service.
Each host runs its own game and registers on demand.

From the Fieldwork checkout, point at the Pi's public certificate.

```sh
zig-out/test/bin/concourse --multiplayer --directory fieldwork.mynetgear.com --ca directory.pem
```

- **Tab** hosts and plays in one process. The local player occupies one seat.
- **F2** launches a dedicated child server and joins it over localhost.
  Closing the parent ends this match.
- Add `--server` for an independent headless host with all seats available to guests.
  Wait for `ROOM` followed by a code. The equivalent explicit flags are
  `--host --server`.
- Enter the code and press **Enter** to join. Add `--code IMN0` to skip
  entry, substituting the actual invitation. For an automated client
  use `--bot --code IMN0 --seconds 10`. Codes are case-insensitive.

For local DNS or NAT loopback issues, use `--directory 192.168.1.35
--directory-name fieldwork.mynetgear.com` with your Pi's address.
Use only the public trust bundle here. The Pi needs no game executable,
host key file or list of game servers. `--create` and configured server
keys belong to the separate C directory included in Fieldwork.

Run `zig-out/test/bin/concourse --multiplayer --max-players` to read the seat count from the
current game build.

## Integration tests

In RoomDirectory, run `cargo build --release --locked` then use the
[loopback checks](../README.md#build-and-test). Pass the path to the
Fieldwork `concourse` executable. The tests add `--multiplayer`, create temporary certificates,
start independent hosts and bots and do not contact the Pi.
