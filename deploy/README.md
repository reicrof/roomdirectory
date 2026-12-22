# Install the room directory on a Raspberry Pi 4

Use **Raspberry Pi OS Lite 64-bit** with SSH enabled, a working internet
connection, a correct clock and a user with sudo access. The Pi stays on
for directory lookups, room passwords and the admin dashboard. Linux hosts
the games. The router updates the public DNS record. No DDNS credentials are
needed on either computer.

## One-time router setup

1. On the home network, sign into your [NETGEAR RAX20](http://192.168.1.1).
   In **Advanced → Advanced Setup → Dynamic DNS**, enable the service and
   register a NETGEAR hostname or use an existing supported account. Complete
   provider activation. Check that the hostname resolves to the router's WAN
   IPv4. Use your actual hostname wherever this guide uses
   `fieldwork.mynetgear.com`. [RAX20 manual, page 116](https://www.downloads.netgear.com/files/GDC/RAX20/RAX20_UM_EN.pdf#page=116)
2. Reserve LAN addresses under **Advanced → Setup → LAN Setup → Address
   Reservation**. For example, use `192.168.1.10` for the Pi and
   `192.168.1.6` for Linux if those addresses are available for these
   devices. [Address reservations](https://www.downloads.netgear.com/files/GDC/RAX20/RAX20_UM_EN.pdf#page=61)
3. If using the [planned Pi firewall](#planned-pi-firewall), complete its
   local checks before opening public ports. When ready for public
   connections, add UDP rules with matching internal
   and external ports in **Advanced → Advanced Setup → Port Forwarding/Port
   Triggering**. Only forward the game slots you run. Allow the same UDP
   ports through any host firewall. [Port forwarding](https://www.downloads.netgear.com/files/GDC/RAX20/RAX20_UM_EN.pdf#page=136)

| UDP port | Destination | Purpose |
| --- | --- | --- |
| 42001 | Pi | RoomDirectory discovery and optional UDP hole punching and relay |
| 42002 | Linux | IMN0, also called PINE |
| 42003–42005 | Linux | Optional waiting servers pool1–pool3 |

Keep **TCP 42080** private. No SSH port forward on the router is needed
for local administration. A changing WAN address is fine as long as DDNS
tracks it. DNS alone cannot provide inbound connectivity through carrier
NAT. Confirm public access with a client outside your LAN.

## Optional UDP hole punching and relay

On the Pi, use `sudoedit /etc/room-directory/directory.toml`. Set
`relay_port = 42001` immediately below `listen = "0.0.0.0:42001"`, above
`[admin]` and `[[rooms]]`. Matching ports let discovery and relay share
one IPv4 socket and one router rule. The installer leaves relay disabled.
If you already use `relay_port = 42006`, you can keep that setting and
the extra UDP 42006 rule on the router and firewall.

To let anyone with a compatible client host a match, add `guest_rooms = 4`
next to `relay_port`. Choose 1–16 simultaneous rooms. Zero is the default
and disables public hosting. The **Player hosting** switch in the dashboard
pauses new rooms until resumed or restarted. Current matches can continue.
Each IP can hold two rooms and make four new requests per ten seconds.
Anyone with the four letters can join, so budget for relay traffic.

You can set two optional limits above `[admin]` and `[[rooms]]` in the same
file. The values shown are the defaults.

| Setting | When to use it | Allowed values |
| --- | --- | --- |
| `relay_kib_s = 32768` | Only with `relay_port`. All relayed games share the forwarding budget in both directions. | 16–32,768 KiB/s |
| `guest_idle_s = 600` | Only with `guest_rooms` above zero. Ends empty player-hosted rooms. | 5–86,400 seconds |

Validate the file before restarting the service.

```sh
sudo -u room-directory /usr/local/bin/room-directory --check /etc/room-directory/directory.toml &&
  sudo systemctl restart room-directory
```

For player-hosted rooms, launch the updated game with
`--directory YOUR_HOSTNAME --ca directory.pem` and choose **Host Game**
(Tab) or **Host Dedicated Game** (F2).
Share the four letters with friends using the same launch options.
They can enter the code and press **Enter**. No game server key or
router change is needed on their end. The empty-room timer starts when a code
is issued and restarts when the last connected client leaves. F2's loopback
client counts. The in-process Tab host, unspent tickets and reserved seats
do not count. Even an occupied player-hosted room expires after 24 hours.
Configured servers are exempt from both directory timeouts.

Keep the admin port private. For configured servers, add `--route auto` to both the Linux server
and each new player. Use `--route relay` on a player to test forwarding.
Check **Player ping** in the dashboard to see the route used.

When the Linux game host registers with the Pi over the LAN, the Pi
forwards relay traffic to the host's verified LAN address. Keep Linux
port forwards for direct play and older clients. The Pi skips punching
if it sees a private address for either side, so a failed direct attempt
uses the relay.

A configured server's advertised hostname must match its game certificate.
A relay restart disconnects relayed players and requires a fresh join.

## Planned Pi firewall

**Option 1 · planned only.** The current installer leaves the firewall alone.
The Pi will use a dedicated [nftables](https://manpages.debian.org/trixie/nftables/nft.8.en.html)
`inet` table covering IPv4 and IPv6. Linux will initiate administration and
game registration. The Pi can reply without opening connections to LAN devices.

| Traffic | Planned policy |
| --- | --- |
| Directory | Accept IPv4 UDP 42001 from players and hosts. Allow UDP 42006 only if configured separately. Game ports 42002–42005 stay on Linux. |
| Administration | Accept TCP 22 only from the reserved Linux address on the LAN interface. Keep the dashboard on `127.0.0.1:42080` behind the authenticated SSH tunnel. |
| Replies | Allow loopback, established replies and related network errors. |
| Maintenance | Allow required DHCP and ICMP including IPv6 neighbor discovery. Limit DNS, time sync and package updates to designated services and destinations. DDNS stays on the router. |
| Everything else | Deny new inbound and outbound connections and forwarding by default. Cover all LAN prefixes including global and link-local IPv6, router management and paths back through the public address. |

### Rollout and recovery

1. Confirm the reservations, trusted SSH source and maintenance endpoints.
   Check for conflicting firewall managers. Save the previous managed table
   and validate the proposed rules with `nft --check`. Leave other tables intact.
2. Before applying the rules atomically, arm a [systemd rollback timer](https://manpages.debian.org/trixie/systemd/systemd-run.1.en.html)
   on the Pi. Unless explicitly confirmed, it restores the previous rules
   even if SSH disconnects. Test this once by letting the timer expire.
3. Keep the original session open. From Linux, use a [fresh SSH connection](https://man.openbsd.org/ssh.1#S)
   (`ssh -S none charles@192.168.1.10` with the example reservation).
   Test dashboard login through the tunnel using the numeric Pi address,
   game registration, heartbeats, DNS, clock sync and package updates.
4. Verify another LAN device cannot SSH in and neither device can reach
   TCP 42080 directly. Verify the Pi cannot initiate connections to known
   listeners on Linux, another LAN device or router management over either
   IP family. Check firewall counters to distinguish drops from closed ports.
5. Confirm and persist only after those checks pass. Load the confirmed
   rules before starting the directory on boot. Reboot and repeat the checks,
   then enable the router forwards and test a room join from outside the LAN.
6. If locked out after reboot, use the Pi's local console to stop the directory
   and restore the last working table and boot configuration before restarting.

An attacker with root access on the Pi could disable these rules. A separate
network segment with rules enforced upstream remains a future option.

## Install from Linux

In the RoomDirectory checkout with the packaged release in `dist/`, run

```sh
./tools/setup-pi.sh charles@directory.local fieldwork.mynetgear.com
```

Replace the SSH login and public hostname. The Pi's reserved LAN address
works in place of `directory.local`. Use the hostname without a scheme or port.
If you need to build the archive first, run `./tools/build-pi4.sh` followed
by `./tools/package-pi4.sh`. See the [build prerequisites](../README.md#build-and-test)
in the repository.

The wrapper checks the archive locally and on the Pi, then runs the installer
with sudo. Verify the Pi's SSH host key on first connection. The installer
uses OpenSSL and curl, installing missing packages with apt. It provisions
a dedicated account, TLS, independent host keys, an admin token, a private
password store and the systemd unit. It checks the configuration as the
service user and verifies that the dashboard requires authentication.
A DNS lookup is a diagnostic, not proof of public reachability. The scripts
leave the router and firewall unchanged.

Re-run the same command for binary updates. It preserves credentials, room
assignments, password hashes and operator edits. It refuses a hostname change,
an unmanaged installation or a missing password store. To install directly
on the Pi, [verify and extract the package](#transfer-and-verify), then run
`sudo ./install-pi.sh fieldwork.mynetgear.com` in the extracted folder.
Skip the manual setup sections below if you used either installer.

## Access the dashboard from Linux

On a private terminal, read the token and save it in your password manager.
Open an [SSH local forward](https://man.openbsd.org/ssh.1#L) on that Linux
computer and leave it running.

```sh
ssh -t charles@directory.local sudo cat /etc/room-directory/admin.secret
ssh -N -o ExitOnForwardFailure=yes -L 127.0.0.1:42080:127.0.0.1:42080 charles@directory.local
```

Visit [http://127.0.0.1:42080](http://127.0.0.1:42080) on Linux. Sign in
with the token. Ctrl+C closes the tunnel. If the local port is busy, change
only the first 42080 to 42081 and open port 42081 in your browser.

Rooms start offline and without a player password. Select **Set password**
before bringing a host online if you want a private match. Never give the
admin token or a host's registration key to players.

## Connect a Linux game host

The installer provisions one named slot and three optional waiting slots.
Each requires a separate Fieldwork server process. The Pi does not launch
those processes. For IMN0, copy the public directory certificate over SSH.
Generate a separate TLS key for the game on Linux. Run the following **once**
in a new, private directory. Use the router hostname you registered.

```sh
umask 077
mkdir -m 700 -p "$HOME/.config/fieldwork"
cd "$HOME/.config/fieldwork"
scp charles@directory.local:/usr/local/share/room-directory/directory.pem .
name=fieldwork.mynetgear.com
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 \
  -nodes -sha256 -days 730 -subj /CN=Fieldwork-Game \
  -addext "subjectAltName=DNS:$name" -addext 'basicConstraints=critical,CA:FALSE' \
  -addext 'extendedKeyUsage=serverAuth' -keyout game.key -out game.pem
cat directory.pem game.pem > roots.pem
```

Only `roots.pem` is for players. Share it over a trusted channel and use
it with Fieldwork's `--ca`. These are application-specific, self-signed
certificates. Keep the private keys separate. The installer prints the
directory certificate expiry. Replace both certificates before their
two-year expiry and redistribute the updated public bundle. To renew the
directory certificate, replace the pair in `/etc/room-directory` with the
same hostname and permissions, validate as below, restart the service and
refresh the public copy and client bundle. Do not install these certificates
in the operating system trust store.

To start IMN0, read the corresponding registration key privately on the Pi
with `sudo cat /etc/room-directory/imn0.secret`. In a Linux Bash terminal
from the Fieldwork room-hosting checkout, run the following and paste that
key at the hidden prompt. Connecting to the Pi by LAN address with the
public TLS name avoids relying on router loopback for registration.

```sh
make arena
d="$HOME/.config/fieldwork"
read -rsp 'IMN0 registration key: ' host_key && echo
FW_ROOM_KEY="$host_key" build/debug/arena --server --bind 0.0.0.0 --port 42002 \
  --directory 192.168.1.10 --directory-name fieldwork.mynetgear.com \
  --ca "$d/directory.pem" --cert "$d/game.pem" --key "$d/game.key"
unset host_key
```

Use `pool1.secret`, `pool2.secret` and `pool3.secret` on UDP 42003, 42004
and 42005 respectively for additional waiting servers. External players
can join with `build/debug/arena --directory fieldwork.mynetgear.com --ca roots.pem --code IMN0`.
Local clients may need split DNS if the router lacks NAT loopback. In that
case resolve the public hostname to Linux on the LAN and use the Pi's LAN
address with `--directory-name` for the first connection, as above.

## Manual installation alternative

These instructions use operator-provided certificates and a loopback-only
example. They are an alternative to the installer.

## Transfer and verify

From the repository root on the build machine, run `./tools/build-pi4.sh` and
then `./tools/package-pi4.sh`. Transfer the archive and its `.sha256` file from
`dist/` to the same empty directory on the Pi over a trusted connection.

Run these commands on the Pi. Continue only if the architecture is `arm64`
and the checksum reports `OK`.

```sh
dpkg --print-architecture
sha256sum --check room-directory-pi4-arm64.tar.gz.sha256
tar -xzf room-directory-pi4-arm64.tar.gz
cd room-directory-pi4-arm64
```

## Install once

The [service account](https://manpages.debian.org/bookworm/passwd/useradd.8.en.html)
has no login shell or home directory. Root owns the executable, service unit,
configuration and containing directory. The [systemd unit](https://manpages.debian.org/bookworm/systemd/systemd.exec.5.en.html)
runs the directory with a read-only system filesystem and no capabilities.

```sh
sudo useradd --system --user-group --no-create-home --home-dir /nonexistent \
  --shell /usr/sbin/nologin room-directory
sudo install -d -m 0750 -o root -g room-directory /etc/room-directory
sudo install -m 0755 room-directory /usr/local/bin/room-directory
sudo install -m 0644 room-directory.service /etc/systemd/system/
sudo install -m 0640 -o root -g room-directory directory.example.toml \
  /etc/room-directory/directory.toml
```

## Provision TLS and one room

Obtain a PEM certificate chain for the DNS name clients use to reach the
directory and its matching unencrypted PEM private key. Replace the two
source paths below with your own paths. Keep the directory's TLS key on the Pi.
Each game server needs its own TLS credentials for its advertised host.

```sh
sudo install -m 0640 -o root -g room-directory /path/to/fullchain.pem \
  /etc/room-directory/directory.pem
sudo install -m 0600 -o room-directory -g room-directory /path/to/privkey.pem \
  /etc/room-directory/directory.key
```

Generate a separate registration secret for `imn0` using
[OpenSSL](https://docs.openssl.org/3.0/man1/openssl-rand/). This command
refuses to overwrite an existing secret. Keep the file owned by the service
account with mode `0600`.

```sh
sudo sh -c 'set -C; umask 077; openssl rand -hex 32 > /etc/room-directory/imn0.secret' &&
  sudo chown room-directory:room-directory /etc/room-directory/imn0.secret
sudoedit /etc/room-directory/directory.toml
```

- Set `host` and `port` to the game server address and UDP port players can
  reach. Replace `game.example.com`. Players connect directly to that server.
- Keep `listen = "127.0.0.1:42001"` for local testing. For remote use, choose
  a specific address assigned to the Pi and an unprivileged UDP port.
  Plan DNS and any required firewall or NAT rules separately. Use the same
  directory address and port on game servers and clients.
- `imn0` and its four-letter alias `PINE` identify the same room, ignoring case.
  Stock Fieldwork clients can use `PINE`. Clients with named-room support can
  also use `imn0`. Neither name grants registration rights.
- To enable `imn1` through `imn9`, add one `[[rooms]]` block per server. Give
  each a unique name, alias, host/port pair and secret. Repeat the generation
  step with each new filename. Unconfigured names stay reserved. The directory
  accepts up to 16 configured servers, including waiting servers, plus up to
  16 player-hosted rooms.

## Validate and start

Check the configuration, TLS material and registration files as the service
user before enabling the unit. The check runs without binding a socket.
Continue only if it succeeds.

```sh
sudo -u room-directory /usr/local/bin/room-directory --check /etc/room-directory/directory.toml
sudo systemctl daemon-reload
sudo systemctl enable --now room-directory.service
sudo journalctl -u room-directory.service -n 30 --no-pager
```

Look for `DIRECTORY READY`. Securely provision only the matching game server
with the 64 hexadecimal characters from its registration file. Pass them as
`FW_ROOM_KEY` without the newline, preserving case. Never give players this key.
Configure both sides with `--directory HOST --directory-port PORT --ca ROOTS`.
Players' CA bundles must validate both the directory and the game server.
Try joining `PINE` after the game server registers. A configured room stays
unavailable while its server is offline.

After a certificate renewal, key rotation or configuration change, repeat
the check and run `sudo systemctl restart room-directory.service`. For a binary
upgrade, verify the new package and replace the executable and unit only.
Run `sudo systemctl daemon-reload` if the unit changed, then check and restart.
Use `sudo systemctl disable --now room-directory.service` to stop it and
disable startup at boot.

## Optional waiting servers

Run one dedicated server in advance for each slot you want available to
the client's Create button. The service does not launch game processes.
Give each waiting server a separate key and a unique lease path. Provision
its key the same way as the named server's key.

```toml
[[rooms]]
host = "game.example.com"
port = 42002
key_file = "pool1.secret"
on_demand = true
lease_file = "/var/lib/room-directory/pool1.lease"
```

The systemd unit creates this private state directory. Keep it across
upgrades on a filesystem that supports atomic hard links, such as ext4.
The service links a completed lease into place without replacing an existing
assignment. The lease preserves the four-letter invitation across directory
restarts. A clean host QUIT or **End** in the dashboard releases the assignment.
If the host crashes, it resumes the same invitation when restarted. To
retire a stale lease, first stop the host and the directory and confirm
that the match ended. Then move its lease file aside and restart both.

## Optional admin panel

The service also contains a browser dashboard. It opens **no HTTP listener**
unless you add an `[admin]` section. The panel binds only to loopback and
uses a separate 64-character hexadecimal token. Keep this token private.
Giving it to a game host or a player gives them administration rights.

On the Pi, generate a new token once. The command refuses to overwrite an
existing file. Store the token in a password manager and install it on the
Pi with mode 0600. For example, if you generate it on the Pi, the following
commands create the protected file and open the configuration.

```sh
sudo sh -c 'set -C; umask 077; openssl rand -hex 32 > /etc/room-directory/admin.secret' &&
  sudo chown room-directory:room-directory /etc/room-directory/admin.secret
sudoedit /etc/room-directory/directory.toml
```

Uncomment the three admin lines in the sample config, or add this section
after the top-level TLS settings and before the first `[[rooms]]` entry.

```toml
[admin]
listen = "127.0.0.1:42080"
token_file = "admin.secret"
```

Check the configuration and restart the service. If needed, retrieve the
token on a private terminal using `sudo cat /etc/room-directory/admin.secret`.
Avoid pasting it in a command line, URL or shared log.

```sh
sudo -u room-directory /usr/local/bin/room-directory --check /etc/room-directory/directory.toml &&
  sudo systemctl restart room-directory.service
```

From your workstation, replace `user@pi.local` with your SSH login on the Pi.
Keep the tunnel open while using the panel.

```sh
ssh -N -o ExitOnForwardFailure=yes -L 127.0.0.1:42080:127.0.0.1:42080 user@pi.local
```

Open [http://127.0.0.1:42080](http://127.0.0.1:42080) and paste the token
into the sign-in form. The page keeps the token in tab memory until sign-out
or reload. The panel uses plain HTTP inside the tunnel. Do not forward the
admin port at the router or expose it through a public web proxy.

- The live view refreshes every two seconds while visible. The chart keeps
  ten minutes of ticket activity, and the feed keeps the 100 most recent
  events in memory. The room table reports the directory's round trip to
  each registered server and the age of its last heartbeat.
- **Pause admissions** stops new tickets and room creation. A row's pause
  applies only to that configured host, including its alias or future code.
  Global resume preserves individual pauses. Pausing leaves existing players,
  previously issued tickets and direct reconnects alone.
- **Edit limits** applies the new relay budget to active connections. A shorter
  timeout immediately ends online player-hosted rooms already empty that long.
  Restarting the service restores the values in `directory.toml`.
- **End** removes one listing and stops its relay traffic immediately. It
  frees a player-hosted slot even during the reconnect window. A dedicated
  host cannot register again until you **Resume** admissions on its row or
  restart the directory. You may also need to restart the game server.
  The stock host stops on receipt of the notice. A modified host could keep
  direct connections open. Relayed players may time out because the relay
  can no longer forward the final disconnect.
- A directory restart resets statistics and all pauses. Named rooms and
  saved assignments keep their existing rules. If the directory changes
  while a confirmation is open, review the refreshed state and retry.
- **Client connections** shows live clients and confirmed joins by route,
  separately from ticket issuance. Rebuild the Fieldwork game server with
  player reporting to include its clients. Existing direct players need no
  changes. Resumes restore the live count without adding a join. **Player
  ping** shows each confirmed peer's game RTT and selected route under the
  room. **Host RTT** measures the separate directory connection.

To disable the panel, remove the admin section and restart. To revoke a
token, replace the private token file with a fresh one and restart.

## Optional room passwords

Use the **Rust directory** and a password-capable Fieldwork client. The
dedicated server keeps registering with its existing key. Initialize the
store **once** on the Pi. These commands refuse to overwrite existing hashes.

```sh
sudo install -d -m 0700 -o room-directory -g room-directory /var/lib/room-directory
sudo install -d -m 0700 -o room-directory -g room-directory /var/lib/room-directory/passwords
sudo -u room-directory sh -c 'set -C; umask 077; echo "{}" > /var/lib/room-directory/passwords/room-passwords.json'
```

Uncomment this **top-level** setting before `[admin]` and `[[rooms]]`.

```toml
password_dir = "/var/lib/room-directory/passwords"
```

Validate and restart the service once. In the [admin panel](#optional-admin-panel),
click **Set password** on a room. Enter one or choose **Generate**, copy it
before saving, and share it privately. To rotate or remove a password click
**Protected**. A change takes effect immediately for new admissions. You can
set a password on an offline host before bringing it online. Existing tickets
and authenticated reconnects stay valid.

Back up the private JSON file. The directory stores salted Argon2id hashes
and cannot show saved passwords. It refuses to start with missing, malformed
or publicly accessible storage when configured. Keep `password_dir` configured
even after disabling the dashboard. **Removing the setting opens all rooms.**

A lock follows a configured name and its alias, including IMN0 through IMN9.
On unnamed hosts it follows the advertised host and port. On-demand hosts
keep their password across generated codes and require it to create and join.
If you use a pool, use the same password on its slots so players can create
a room regardless of which waiting host is selected. When changing a name or
an unnamed host's destination, set the new identity's password before starting
that host. These settings do not protect a separate server run in direct mode.
