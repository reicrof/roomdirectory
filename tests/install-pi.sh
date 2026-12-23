#!/usr/bin/env bash
# Run unprivileged with a native release binary or a Pi build and QEMU_AARCH64.
set -euo pipefail
[[ $EUID -ne 0 ]] || { echo 'Run this test as a regular user.' >&2; exit 1; }
cd "$(dirname "$0")/.."
root=$(mktemp -d)
export root
trap 'rm -rf -- "$root"' EXIT
mkdir -p "$root"/{run/systemd/system,etc/systemd/system,package}
cp "${1:-target/release/room-directory}" "$root/package/room-directory"
cp deploy/room-directory.service "$root/package/"
# Substitute OS integration only in this test copy. Use real key generation,
# file installation, configuration parsing, TLS and dynamic room configuration.
# shellcheck disable=SC2016  # Match the literal shell variable in the test copy.
sed -e 's/(( EUID == 0 ))/(( EUID != 0 ))/' \
    -e "s| /run/| $root/run/|g; s|>/run/|>$root/run/|g" \
    -e "s|/etc/|$root/etc/|g; s|/usr/local/|$root/usr/local/|g; s|/var/lib/|$root/var/lib/|g" \
    -e 's/-o "\$service" -g "\$service" //' \
    deploy/install-pi.sh > "$root/package/install-pi.sh"
cd "$root"
dpkg() { echo arm64; }
id() { if [[ $1 == -gn ]]; then echo room-directory; else echo 500; fi; }
getent() {
    if [[ $1 == passwd ]]; then echo 'room-directory:x:500:500::/nonexistent:/usr/sbin/nologin'
    else echo "192.0.2.1 STREAM $2"; fi
}
apt-get() { exit 1; }
useradd() { exit 1; }
chown() { :; }
chgrp() { :; }
systemctl() { echo "$*" >> "$root/operations"; }
runuser() {
    [[ $1 == -u && $2 == room-directory && $3 == -- ]]
    shift 3
    if [[ -n ${QEMU_AARCH64:-} ]]; then "$QEMU_AARCH64" -cpu cortex-a72 "$@"
    else "$@"; fi
}
curl() { if [[ ${!#} == */api/status ]]; then echo 401; else echo 200; fi; }
export -f dpkg id getent apt-get useradd chown chgrp systemctl runuser curl
setup() { bash package/install-pi.sh "$@" > log 2>&1; }
reject() {
    if setup "$@"; then echo "Unexpected success for $*" >&2; exit 1; fi
}
for invalid in '' 192.168.1.1 pi.local 'test..org' 'http://my.host' 'abc.com:42001' 'abc.com;echo'; do
    reject "$invalid"
done
[[ ! -e operations && ! -e etc/room-directory ]]
host=games.example.org
setup "$host" || { cat log >&2; exit 1; }
conf=etc/room-directory
state=var/lib/room-directory
grep -q 'enable room-directory.service' operations
grep -q 'restart room-directory.service' operations
grep -q '127.0.0.1:42080' "$conf/directory.toml"
grep -q '0.0.0.0:42001' "$conf/directory.toml"
grep -q '^code_mode_file = ' "$conf/directory.toml"
grep -q '^room_limit = 8$' "$conf/directory.toml"
if grep -Eq '^(name|alias|guest_rooms|key_file|password_dir) =|\[\[rooms\]\]' "$conf/directory.toml"; then exit 1; fi
[[ $(stat -c %a "$state") == 700 && $(stat -c %a "$conf/directory.key") == 600 ]]
[[ $(find "$conf" -name '*.secret' | wc -l) == 1 && -f "$conf/admin.secret" ]]
for key in "$conf"/*.secret; do
    [[ $(stat -c %a "$key") == 600 ]]
    grep -Fq -f "$key" log && exit 1
done
cmp "$conf/directory.pem" usr/local/share/room-directory/directory.pem
echo '# keep operator settings' >> "$conf/directory.toml"
echo imn > "$state/code-mode"
sed -i 's/^room_limit = 8$/room_limit = 11/' "$conf/directory.toml"
sha256sum "$conf"/* "$state/code-mode" > retained
setup GAMES.EXAMPLE.ORG
sha256sum --quiet --check retained
[[ $(grep -c '^restart ' operations) == 1 ]]
reject other.example.org
mv "$conf/admin.secret" backup
reject "$host"
[[ ! -e $conf/admin.secret ]]
mv backup "$conf/admin.secret"
cp "$conf/directory.toml" old-config
echo '[[rooms]]' >> "$conf/directory.toml"
reject "$host"
grep -q "migration guide" log
mv old-config "$conf/directory.toml"
cp package/room-directory old-binary
printf '#!/bin/sh\nexit 1\n' > package/room-directory
reject "$host"
cmp old-binary usr/local/bin/room-directory
sha256sum --quiet --check retained
echo 'PASS  Pi preflight, TLS, no static rooms, configurable limit, stable rerun and failed upgrade'
