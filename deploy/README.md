# Install the room directory on a Raspberry Pi 3 or 4

Use **Raspberry Pi OS Lite 64-bit** with SSH enabled, a working internet
connection, a correct clock and a user with sudo access. The Pi stays on
for directory lookups, room passwords and the admin dashboard. Each host runs
the game on their own computer. The router updates the public DNS record. No DDNS credentials are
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
   Triggering**. Forward UDP 42001 to the Pi and allow it through the Pi firewall. [Port forwarding](https://www.downloads.netgear.com/files/GDC/RAX20/RAX20_UM_EN.pdf#page=136)

| UDP port | Destination | Purpose |
| --- | --- | --- |
| 42001 | Pi | Discovery, UDP hole punching and encrypted game relay |

Keep **TCP 42080** private. No SSH port forward on the router is needed
for local administration. A changing WAN address is fine as long as DDNS
tracks it. DNS alone cannot provide inbound connectivity through carrier
NAT. Confirm public access with a client outside your LAN.

## Room limit and lifetime

The directory starts empty. Dedicated and in-game hosts register on demand
and share one limit. To change it permanently, run
`sudoedit /etc/room-directory/directory.toml` on the Pi and edit this line
above `[admin]`. Valid values are 1 through 16.

```toml
room_limit = 8
```

Wait for matches to end. Validate and restart on the Pi.

```sh
sudo -u room-directory /usr/local/bin/room-directory --check /etc/room-directory/directory.toml &&
  sudo systemctl restart room-directory
sudo room-directory status --once
```

For a live change press **l** in `sudo room-directory status` or use **Edit
limits** in the web panel. Live changes last until restart. Active rooms
and 30-second reconnect holds count together. Lowering the limit below
this total fails. Each source IPv4 address can have at most two rooms.

Rooms close on clean shutdown, after ten minutes without connected players
or after 24 hours total. The installer allows anyone with a compatible game
to host. Use **g** to pause new hosting. Existing matches can still resume.
The Pi keeps any room password in memory until the match ends. A service
restart clears live rooms and interrupts relayed games.

Optional settings above `[admin]` include `idle_s = 600` (5 to 86,400 seconds)
and `relay_kib_s = 32768` (16 to 32,768 KiB/s shared across relay traffic).
The default relay port follows `listen`. If you specify a different
`relay_port`, also forward that UDP port to the Pi. The Pi never needs an
incoming port per game. Clients on the same LAN may use the relay.

## Planned Pi firewall

**Option 1 · planned only.** The current installer leaves the firewall alone.
The Pi will use a dedicated [nftables](https://manpages.debian.org/trixie/nftables/nft.8.en.html)
`inet` table covering IPv4 and IPv6. Linux will initiate administration and
game registration. The Pi can reply without opening connections to LAN devices.

| Traffic | Planned policy |
| --- | --- |
| Directory | Accept IPv4 UDP 42001 from players and hosts. Allow UDP 42006 only if configured separately. |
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
a dedicated account, TLS, an admin token and the systemd unit. It checks
the configuration as the service user and verifies that the dashboard
requires authentication. The scripts leave the router and firewall unchanged.

Re-run the command for binary updates. It preserves credentials and
operator settings for this hostname. To install directly on the Pi,
[verify and extract the package](#transfer-and-verify), then run
`sudo ./install-pi.sh fieldwork.mynetgear.com` in the extracted folder.
Skip the manual setup below if you use the installer.

### Migrating a directory with preconfigured rooms

Older configurations are rejected before an installer upgrade changes the
running service. Schedule the migration between matches. Update Crosswind
first, especially hosts that previously registered with private credentials.

1. Confirm there are no active or reconnecting games. Record any admission
   or password policies you need to reapply. Back up the old binary,
   configuration, host keys and state in a root-only directory.
2. Keep the existing TLS files, `listen`, `[admin]`, `relay_port` and relay
   bandwidth settings. Remove every `[[rooms]]` block and `password_dir`.
   Replace `guest_rooms` with `room_limit = 8` above `[admin]`. If configured,
   rename `guest_idle_s` to `idle_s`. Ensure the new limit suits the number
   of simultaneous games you intend to allow.
3. Re-run the installer for a managed installation. For a manual install,
   validate with the new executable as the service user before replacing
   the binary and restarting. If validation fails, restore your saved config.
4. Verify the dashboard starts empty. Launch a new server with the public
   certificate and join its assigned code. Archive old host keys and the
   password database privately. New matches start open, even when an old
   room used a password. To roll back, restore both binary and configuration.

## Terminal dashboard over SSH

After logging in on the Pi, run `sudo room-directory status`. You can also
launch it directly from Linux or request a single snapshot.

```sh
ssh -t charles@directory.local 'sudo room-directory status'
ssh charles@directory.local 'sudo room-directory status --once'
```

The interactive view refreshes every two seconds. Select a server with
the arrows and press Enter to see each player’s ping and connection method.
Use **/** to find a room, **Tab** for activity and traffic, **c** for code
allocation, **l** for the room limit, **?** for all commands and **q** to quit. Confirm changes with
**y**. The command uses the Pi’s local admin token and the existing loopback
listener. No port forwarding or token entry is needed.

## Access the dashboard from Linux

From the RoomDirectory checkout, install the **RoomDirectory Admin** desktop
shortcut for your SSH login. If you need the sign-in token, read it in
a private terminal and save it in your password manager.

```sh
./tools/admin.sh --install charles@directory.local
ssh -t charles@directory.local sudo cat /etc/room-directory/admin.secret
```

Double-click the shortcut and sign in with the token. The launcher waits
for SSH and the dashboard before opening http://127.0.0.1:42081 in your
default browser. The Pi still listens on 42080. Leave the terminal open while using the panel. Close it or press Ctrl+C to disconnect.
Opening the shortcut again reuses its tunnel. The shortcut stores no token.
Run the install command again after moving the checkout or changing the login.

To launch without installing the shortcut, run `./tools/admin.sh charles@directory.local`.
The launcher uses OpenSSH, curl and xdg-open. For a manual
[SSH tunnel](https://man.openbsd.org/ssh.1#L), use

```sh
ssh -N -o ExitOnForwardFailure=yes -L 127.0.0.1:42080:127.0.0.1:42080 charles@directory.local
```

Visit [http://127.0.0.1:42080](http://127.0.0.1:42080) on Linux. If the
local port is busy, change only the first 42080 in the manual command to
42082 and open port 42082 in your browser.

The list starts empty. Set a password on an active room before sharing its
code if you want a private match. Keep the admin token private.

## Connect a Linux game host

Copy the public certificate from an installer-managed Pi. In a directory
containing your current Concourse executable, run

```sh
scp charles@directory.local:/usr/local/share/room-directory/directory.pem .
./concourse --multiplayer --directory fieldwork.mynetgear.com --ca directory.pem
```

Press **Tab** to host in-game or **F2** to launch a dedicated server and
join over localhost. For an independent server run

```sh
./concourse --multiplayer --server --directory fieldwork.mynetgear.com --ca directory.pem
```

Share the assigned code. Other players run the first game command, type the
code and press **Enter**. To use the LAN address for discovery while keeping
the public certificate name, replace `--directory fieldwork.mynetgear.com`
with `--directory 192.168.1.35 --directory-name fieldwork.mynetgear.com`,
substituting your Pi's address.

The random code setting applies only to new matches. Uncheck it to assign
the lowest free code from `IMN0` to `IMN9`, followed by random letters if all
ten are taken. The installer sets `code_mode_file` under `[admin]` to save
the choice across restarts.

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

## Provision TLS

Obtain a PEM certificate chain for the DNS name clients use to reach the
directory and its matching unencrypted PEM private key. Replace the two
source paths below with your own paths. Keep the directory's TLS key on the Pi.
Game servers generate temporary credentials at runtime.

```sh
sudo install -m 0640 -o root -g room-directory /path/to/fullchain.pem \
  /etc/room-directory/directory.pem
sudo install -m 0600 -o room-directory -g room-directory /path/to/privkey.pem \
  /etc/room-directory/directory.key
```

Edit `/etc/room-directory/directory.toml`. The sample listens on loopback.
For remote hosts set `listen = "0.0.0.0:42001"`. To enable the terminal and
web dashboards, uncomment the `[admin]` section and create its token once.

```sh
sudo sh -c 'set -C; umask 077; openssl rand -hex 32 > /etc/room-directory/admin.secret' &&
  sudo chown room-directory:room-directory /etc/room-directory/admin.secret
```

## Validate and start

Check the configuration, TLS material and optional admin settings as the service
user before enabling the unit. The check runs without binding a socket.
Continue only if it succeeds.

```sh
sudo -u room-directory /usr/local/bin/room-directory --check /etc/room-directory/directory.toml
sudo systemctl daemon-reload
sudo systemctl enable --now room-directory.service
sudo journalctl -u room-directory.service -n 30 --no-pager
```

Look for `DIRECTORY READY`. Distribute the public trust bundle to hosts
and players. Use `--directory HOST --directory-port PORT --ca ROOTS` on both.

After a certificate renewal, key rotation or configuration change, repeat
the check and run `sudo systemctl restart room-directory.service`. For a binary
upgrade, verify the new package and replace the executable and unit only.
Run `sudo systemctl daemon-reload` if the unit changed, then check and restart.
Use `sudo systemctl disable --now room-directory.service` to stop it and
disable startup at boot.
