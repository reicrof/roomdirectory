# Install the room directory on a Raspberry Pi 4

Use **64-bit Raspberry Pi OS** with systemd. The directory handles QUIC discovery
and admission. Run the game servers separately. The example listens only on
loopback. These steps leave all firewall rules and router settings unchanged.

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
  accepts up to 16 rooms in total.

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
upgrades. The lease holds the four-letter invitation so a running match
survives a directory restart. A clean host QUIT releases the assignment.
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
- A directory restart resets statistics and all pauses. Named rooms and
  saved assignments keep their existing rules. If the directory changes
  while a confirmation is open, review the refreshed state and retry.
- The dashboard counts issued tickets. Gameplay and player departures happen
  on the dedicated server, so this figure cannot tell you how many players
  are still in a match.

To disable the panel, remove the admin section and restart. To revoke a
token, replace the private token file with a fresh one and restart.
