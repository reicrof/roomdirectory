#!/usr/bin/env bash
# Launch RoomDirectory through a local SSH forward owned by this terminal.
set -euo pipefail

install=false
if [[ ${1:-} == --install ]]; then
    install=true
    shift
fi
if [[ $# != 1 || ! $1 =~ ^[a-zA-Z_][a-zA-Z0-9_-]*@[a-zA-Z0-9][a-zA-Z0-9.-]*$ ]]; then
    echo "Usage: $0 [--install] user@pi-host-or-IPv4" >&2
    exit 2
fi
pi=$1

if $install; then
    desktop=$(xdg-user-dir DESKTOP)
    [[ -d $desktop && $desktop != "$HOME" ]] || { echo 'No desktop folder configured.' >&2; exit 1; }
    file="$desktop/roomdirectory-admin.desktop"
    script=$(realpath "$0")
    # Exec is a desktop entry, with its own quoting and field codes.
    [[ $script =~ ^[[:alnum:]_./\ +-]+$ ]] || { echo 'Unsupported checkout path.' >&2; exit 1; }
    if [[ -L $file ]] || { [[ -e $file ]] && ! grep -Fxq 'X-RoomDirectory-Launcher=true' "$file"; }; then
        echo "Refusing to replace $file" >&2
        exit 1
    fi
    cat > "$file" <<EOF
[Desktop Entry]
Type=Application
Name=RoomDirectory Admin
Comment=Open the admin dashboard through SSH to $pi
Exec="$script" $pi
Icon=network-server
Terminal=true
Categories=Network;
X-RoomDirectory-Launcher=true
EOF
    chmod 755 "$file"
    gio set "$file" metadata::trusted true 2>/dev/null || echo 'Choose Allow Launching if prompted.'
    echo "Installed $file"
    exit 0
fi

fail() {
    echo "$*" >&2
    if [[ -t 0 ]]; then read -rp 'Press Enter to close.' _ || true; fi
    exit 1
}

# Keep port 42080 available for the manual SSH command.
local_addr=127.0.0.1:42081
url=http://$local_addr/
# %C is OpenSSH's connection hash. Only reuse our own tunnel to this host.
socket="${XDG_RUNTIME_DIR:-$HOME/.ssh}/roomdirectory-%C"
connected() { ssh -S "$socket" -O check "$pi" >/dev/null 2>&1; }
ready() { curl -q --noproxy '*' --max-time 2 -fs -o /dev/null "$url"; }

if connected; then
    ready || fail "The tunnel is open but the dashboard is unavailable on $pi."
    exec xdg-open "$url"
fi

echo "Connecting to $pi…"
ssh -NT -M -S "$socket" -o ControlPersist=no -o ExitOnForwardFailure=yes \
    -o ConnectTimeout=10 -o ServerAliveInterval=15 -o ServerAliveCountMax=3 \
    -L "$local_addr:127.0.0.1:42080" "$pi" &
tunnel=$!
trap 'kill "$tunnel" 2>/dev/null || true; wait "$tunnel" 2>/dev/null || true' EXIT
trap 'exit 0' INT TERM HUP
until connected; do
    if ! kill -0 "$tunnel" 2>/dev/null; then
        trap - EXIT
        fail "SSH failed. Check the Pi address and whether $local_addr is busy."
    fi
    sleep 0.2
done
ready || fail "SSH connected but the dashboard is unavailable. Check the room-directory service on the Pi."
echo "RoomDirectory Admin   $url"
echo 'Keep this window open. Press Ctrl+C or close this window to disconnect.'
xdg-open "$url" || echo "Open $url in your browser."
status=0
wait "$tunnel" || status=$?
trap - EXIT
if (( status )); then fail 'The SSH tunnel disconnected.'; fi
