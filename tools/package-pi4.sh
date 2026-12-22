#!/bin/sh
# Package only the release binary and the public deployment templates.
set -eu
cd "$(dirname "$0")/.."
name=room-directory-pi4-arm64
release=${CARGO_TARGET_DIR:-target}/aarch64-unknown-linux-musl/release
if [ ! -x "$release/room-directory" ]; then
    echo "Run ./tools/build-pi4.sh before packaging." >&2
    exit 1
fi

mkdir -p dist
tar -czf "dist/$name.tar.gz" --owner=0 --group=0 --numeric-owner --mode=go-w \
    --transform="s,^,$name/," \
    -C "$release" room-directory \
    -C "$PWD/deploy" room-directory.service directory.example.toml install-pi.sh README.md
cd dist
sha256sum "$name.tar.gz" > "$name.tar.gz.sha256"
