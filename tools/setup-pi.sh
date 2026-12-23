#!/usr/bin/env bash
# Run on the Linux workstation after packaging the Pi release.
set -euo pipefail
export LC_ALL=C

usage() {
    echo "Usage: $0 user@pi-host-or-IPv4 public-ddns-name" >&2
    echo "Example: $0 charles@directory.local fieldwork.mynetgear.com" >&2
    exit 2
}

[[ $# == 2 ]] || usage
pi=$1
host=${pi#*@}
ddns=${2,,}

# SSH passes its command through the remote shell. Allow only plain names.
label='[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?'
dns="^$label(\.$label)*$"
[[ $pi =~ ^[A-Za-z_][A-Za-z0-9_-]{0,31}@ && ${#host} -le 253 && $host =~ $dns ]] || usage
number='(0[xX][0-9a-fA-F]+|[0-9]+)'
if [[ $host =~ ^$number(\.$number)*$ ]]; then
    octet='(0|[1-9][0-9]?|1[0-9]{2}|2[0-4][0-9]|25[0-5])'
    [[ $host =~ ^$octet(\.$octet){3}$ ]] || usage
fi
[[ ${#ddns} -le 253 && $ddns =~ $dns && $ddns =~ \.[a-z]{2,}$ &&
    $ddns != *.local && $ddns != *.localhost ]] || usage

cd "$(dirname "$0")/.."
name=room-directory-pi4-arm64
archive=$name.tar.gz
if [[ ! -f dist/$archive || ! -f dist/$archive.sha256 ]]; then
    echo "Run ./tools/build-pi4.sh and ./tools/package-pi4.sh first." >&2
    exit 1
fi
cd dist
checksum=$(sha256sum "$archive")
if [[ $checksum != "$(< "$archive.sha256")" ]]; then
    echo "Local checksum mismatch for $archive." >&2
    exit 1
fi

stage=$(ssh -nT -- "$pi" 'mktemp -d /tmp/room-directory.XXXXXXXXXX')
if [[ ! $stage =~ ^/tmp/room-directory\.[A-Za-z0-9]{10}$ ]]; then
    echo "Unexpected staging path from the Pi." >&2
    exit 1
fi
trap 'ssh -nT -- "$pi" "rm -rf -- $stage"' EXIT

# Keep the binary stream separate from the interactive sudo prompt.
ssh -T -- "$pi" "cd $stage && cat > $archive &&
    echo '$checksum' | sha256sum --check - && tar -xzf $archive" < "$archive"
ssh -t -- "$pi" "cd $stage/$name && sudo ./install-pi.sh $ddns"

cat <<EOF
Open the live terminal dashboard
  ssh -t $pi 'sudo room-directory status'
For the web dashboard, read the token in a private terminal
  ssh -t $pi sudo cat /etc/room-directory/admin.secret
Keep this tunnel running while using the dashboard
  ssh -N -o ExitOnForwardFailure=yes -L 127.0.0.1:42080:127.0.0.1:42080 $pi
Open http://127.0.0.1:42080 and sign in with the token.
EOF
