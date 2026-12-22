# Crosswind named rooms

The Rust directory runs independently of Fieldwork. Stock Crosswind can use
a four-letter or four-digit alias such as `ABCD` or `0123`. Apply
[fieldwork-names.patch](fieldwork-names.patch) to clients that need to type
`CHARLES`, `imn0` or other names outside the stock format. Apply it to a
dedicated server to display those names as well.

**Password-capable Fieldwork builds already support names.** Skip this
legacy patch on those builds. The patch alone only supports open rooms.
For protected rooms, build `make arena` in the updated Fieldwork checkout.
Use the separate Rust directory for password administration. Current clients
prompt only when required and use their existing session credential to resume.

## Build in a separate checkout

These commands assume sibling `RoomDirectory` and `Fieldwork` repositories,
the Fieldwork build dependencies and a local copy of commit `294e9c7` from
`codex/room-hosting`. Start in `RoomDirectory`.

```sh
cargo build --release --locked
git clone --no-checkout ../Fieldwork ../Fieldwork-names
cd ../Fieldwork-names
git checkout --detach 294e9c7
if [ -d ../Fieldwork/.sdk ]; then ln -s ../Fieldwork/.sdk .sdk; fi
make -j4 arena
cp build/debug/arena build/debug/arena-stock
git apply --check ../RoomDirectory/integrations/fieldwork-names.patch
git apply ../RoomDirectory/integrations/fieldwork-names.patch
make -j4 arena
make test-net-guard test-net-directory
python3 ../RoomDirectory/tests/fieldwork.py ../RoomDirectory/target/release/room-directory \
    build/debug/arena-stock build/debug/arena
```

The last command starts temporary loopback services and headless bots. It
uses its own test certificates. To run the broader Fieldwork suite, use
`make test-network`.

## Join a room

With a registered host online, replace the directory host and CA bundle
below. The bundle must cover both the directory and the game host.

```sh
build/debug/arena --directory rooms.example.org --ca roots.pem --code CHARLES
build/debug/arena --directory rooms.example.org --ca roots.pem --room imn0
```

`--room` and `--code` are equivalent. Omit both to type a name in the menu.
Use Backspace to edit and Enter to join. Names contain 3–24 ASCII letters
or digits. Letters become uppercase and leading zeros are preserved.
Space and `--create` still request a generated four-letter code on directories
that provide room creation.

## Host and protocol details

Set the room's `name` in the [directory configuration](../README.md). The
game host still registers with `FW_ROOM_KEY`. When an `alias` is configured,
the host displays that alias for stock compatibility. Otherwise the patched
host displays the full name. Clients display the name or alias they entered.

`FIND` carries byte 10, the existing four-byte big-endian game protocol,
then the uppercase name. `LISTED` carries byte 9 and the uppercase name or
alias. Each name occupies the remaining 3–24 bytes of its message without
a length prefix or terminator. Registration, tickets, lookup results and
on-demand creation retain their original formats.

Native integrations can use `fw_net_room_name(session)` for the full name.
The pointer is valid until the next update or disconnect. The public
`fw_net_stats_t` layout is unchanged. Its `code` field stays empty for
names that do not fit the four-character format.
