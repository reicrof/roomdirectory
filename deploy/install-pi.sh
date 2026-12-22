#!/bin/bash
# Run from the extracted arm64 package on Raspberry Pi OS Lite.
set -euo pipefail
export PATH=/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C
umask 077
cd -- "$(dirname -- "$0")"

fail() { echo "Setup failed: $*" >&2; exit 1; }
usage() {
    echo "Usage: sudo ./install-pi.sh HOSTNAME"
    echo "Example: sudo ./install-pi.sh fieldwork.mynetgear.com"
    echo "Use the public hostname maintained by your router. No DNS provider key is needed."
}
if [[ ${1:-} == --help ]]; then usage; exit 0; fi
if (( $# != 1 )); then usage >&2; exit 2; fi
host=${1,,}
label='[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?'
[[ ${#host} -le 253 && $host =~ ^($label\.)+[a-z]{2,63}$ &&
    $host != *.local && $host != *.localhost ]] || fail "Enter a public DNS name without a URL, port or path."

(( EUID == 0 )) || fail "Run with sudo on the Pi."
[[ $(dpkg --print-architecture) == arm64 && -d /run/systemd/system ]] ||
    fail "This package requires 64-bit Raspberry Pi OS with systemd."
[[ -f room-directory && -f room-directory.service ]] || fail "Extract the complete Pi package first."

service=room-directory
conf=/etc/room-directory
state=/var/lib/room-directory
binary=/usr/local/bin/room-directory
unit=/etc/systemd/system/room-directory.service
public=/usr/local/share/room-directory
exec 9>/run/room-directory-setup.lock
flock -n 9 || fail "Another setup is running."

# Never turn a damaged install into a new, open directory. Only re-use
# configurations previously provisioned for this exact DNS identity.
fresh=true
if [[ -e $conf ]]; then
    [[ -f $conf/router-hostname && $(<"$conf/router-hostname") == "$host" ]] ||
        fail "Existing installation or different hostname. Preserve $conf and follow the manual upgrade guide."
    fresh=false
    [[ -f $conf/directory.toml && -f $state/passwords/room-passwords.json ]] ||
        fail "Missing configuration or password store. Restore the original files from backup."
elif [[ -e $binary || -e $unit || -e $state ]]; then
    fail "Existing installation without a managed configuration. Check $conf and $state before proceeding."
fi

if ! command -v openssl >/dev/null || ! command -v curl >/dev/null; then
    apt-get update
    apt-get install -y --no-install-recommends openssl curl
fi
if ! id "$service" >/dev/null 2>&1; then
    useradd --system --user-group --no-create-home --home-dir /nonexistent \
        --shell /usr/sbin/nologin "$service"
fi
[[ $(id -u "$service") != 0 && $(id -gn "$service") == "$service" &&
    $(getent passwd "$service" | cut -d: -f7) == /usr/sbin/nologin ]] ||
    fail "Expected a dedicated room-directory service account with no login."

[[ -d /usr/local/bin ]] || install -d -m 0755 /usr/local/bin
staged_bin=$(mktemp /usr/local/bin/.room-directory.XXXXXXXX)
stage=
cleanup() {
    rm -f -- "$staged_bin"
    if [[ -n $stage ]]; then rm -rf -- "$stage"; fi
}
trap cleanup EXIT
install -m 0755 room-directory "$staged_bin"
if $fresh; then
    stage=$(mktemp -d /etc/.room-directory.XXXXXXXX)
    chgrp "$service" "$stage"
    chmod 0750 "$stage"
    printf '%s\n' "$host" > "$stage/router-hostname"

    # Players trust this specific public certificate in Fieldwork's --ca
    # bundle. Never transfer the directory key to the Linux game host.
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 \
        -nodes -sha256 -days 730 -subj /CN=Fieldwork-Directory \
        -addext "subjectAltName=DNS:$host" -addext 'basicConstraints=critical,CA:FALSE' \
        -addext 'extendedKeyUsage=serverAuth' \
        -keyout "$stage/directory.key" -out "$stage/directory.pem"
    for name in admin imn0 pool1 pool2 pool3; do
        openssl rand -hex 32 > "$stage/$name.secret"
    done
    chown "$service:$service" "$stage/directory.key" "$stage"/*.secret
    chmod 0600 "$stage/directory.key" "$stage"/*.secret

    cat > "$stage/directory.toml" <<EOF
listen = "0.0.0.0:42001"
# Uncomment to share the discovery socket for IPv4 hole punching and relay.
# relay_port = 42001
# Only with relay_port. All rooms share 16-32768 KiB/s of forwarding capacity.
# relay_kib_s = 32768
# With relay_port, any compatible client can host code-only rooms (1-16, default 0).
# guest_rooms = 4
# Only with guest_rooms above zero. Seconds without a remote player (5-86400).
# guest_idle_s = 600
certificate = "directory.pem"
private_key = "directory.key"
password_dir = "$state/passwords"

[admin]
listen = "127.0.0.1:42080"
token_file = "admin.secret"

[[rooms]]
name = "imn0"
alias = "PINE"
host = "$host"
port = 42002
key_file = "imn0.secret"
EOF
    for i in 1 2 3; do
        cat >> "$stage/directory.toml" <<EOF

[[rooms]]
on_demand = true
host = "$host"
port = $((42002 + i))
key_file = "pool$i.secret"
lease_file = "$state/pool$i.lease"
EOF
    done
    chgrp "$service" "$stage/directory.toml" "$stage/directory.pem"
    chmod 0640 "$stage/directory.toml" "$stage/directory.pem"
    install -d -o "$service" -g "$service" -m 0700 "$state" "$state/passwords"
    printf '{}\n' > "$state/passwords/room-passwords.json"
    chown "$service:$service" "$state/passwords/room-passwords.json"
    # Publish the initial files together so an interrupted install can be
    # retried without issuing new credentials. No service is running yet.
    mv -T -- "$stage" "$conf"
    stage=
fi

openssl verify -purpose sslserver -verify_hostname "$host" -CAfile "$conf/directory.pem" \
    "$conf/directory.pem" >/dev/null || fail "Check the directory certificate, hostname and Pi clock."
runuser -u "$service" -- "$staged_bin" --check "$conf/directory.toml"
# A no-op rerun must not disconnect hosts or clear the dashboard's live stats.
restart=false
if ! cmp -s "$staged_bin" "$binary"; then
    mv -Tf -- "$staged_bin" "$binary"
    restart=true
fi
if ! cmp -s room-directory.service "$unit"; then
    install -m 0644 room-directory.service "$unit"
    systemctl daemon-reload
    restart=true
fi
install -d -m 0755 "$public"
install -m 0644 "$conf/directory.pem" "$public/directory.pem"
systemctl enable "$service.service"
if $restart; then
    systemctl restart "$service.service"
else
    systemctl start "$service.service"
fi

# A public HTML page alone doesn't prove that access to the API is restricted.
status() {
    curl -q --silent --noproxy '*' --max-time 2 -o /dev/null -w '%{http_code}' "http://127.0.0.1:42080$1"
}
ready=false
for ((i=0; i<15; ++i)); do
    if systemctl is-active --quiet "$service.service" &&
       [[ $(status /) == 200 && $(status /api/status) == 401 ]]; then
        ready=true
        break
    fi
    sleep 1
done
$ready || fail "Admin startup check failed. Inspect sudo journalctl -u room-directory -n 30."
echo "Directory ready on UDP 42001. Admin requires authentication on 127.0.0.1:42080."
echo "Public certificate for Fieldwork: $public/directory.pem"
openssl x509 -in "$conf/directory.pem" -noout -enddate
if ip=$(getent ahostsv4 "$host" | awk 'NR==1 {print $1}') && [[ -n $ip ]]; then
    echo "Router hostname $host resolves to $ip. Compare with your router's WAN IPv4."
else
    echo "Warning: $host has no visible IPv4 record yet. Check Dynamic DNS on the router." >&2
fi
echo "Forward UDP 42001 to this Pi and UDP 42002-42005 to Linux. Keep the admin port private."
echo "IMN0 (PINE) and three pool slots are configured. Start the game servers separately."
