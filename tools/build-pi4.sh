#!/bin/sh
# Build a standalone executable for Raspberry Pi OS 64-bit on a Linux host.
set -eu
cd "$(dirname "$0")/.."
target=aarch64-unknown-linux-musl

if [ ! -d "$(rustc --print target-libdir --target "$target")" ]; then
    echo "Install the Rust target with 'rustup target add $target'." >&2
    exit 1
fi

# ring builds its C and assembly with Clang. Rust supplies musl and the linker.
export CC_aarch64_unknown_linux_musl=clang
export AR_aarch64_unknown_linux_musl=ar
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld

exec cargo build --locked --release --target "$target" --bin room-directory "$@"
