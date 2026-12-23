#!/usr/bin/env bash
# Exercise desktop installation, readiness, reuse and shutdown without a Pi.
set -euo pipefail
cd "$(dirname "$0")/.."
export testdir
testdir=$(mktemp -d)
trap 'if [[ -n ${owner:-} ]]; then kill "$owner" 2>/dev/null || true; fi; rm -rf -- "$testdir"' EXIT
export PATH="$testdir:$PATH" XDG_RUNTIME_DIR="$testdir"
cat > "$testdir/xdg-user-dir" <<'SH'
#!/bin/sh
echo "$testdir"
SH
cat > "$testdir/ssh" <<'SH'
#!/bin/bash
if [[ $1 == -S ]]; then
    [[ $3 == -O && $4 == check && -e $testdir/connected ]]
    exit
fi
[[ $* == *ExitOnForwardFailure=yes* && $* == *"-L 127.0.0.1:42081:127.0.0.1:42080 dev@pi.local" ]] || exit 1
[[ ! -e $testdir/busy ]] || exit 1
trap 'rm -f "$testdir/connected"; exit' TERM
echo launched >> "$testdir/starts"
touch "$testdir/connected"
while true; do sleep .05; done
SH
cat > "$testdir/curl" <<'SH'
#!/bin/bash
[[ -e $testdir/connected && ! -e $testdir/offline ]]
SH
cat > "$testdir/xdg-open" <<'SH'
#!/bin/sh
echo "$1" >> "$testdir/urls"
SH
ln -s /bin/true "$testdir/gio"
chmod +x "$testdir"/{xdg-user-dir,ssh,curl,xdg-open}
run() { tools/admin.sh dev@pi.local </dev/null; }
wait_for() {
    for i in {1..100}; do
        if "$@"; then return; fi
        sleep .05
    done
    exit 1
}

tools/admin.sh --install dev@pi.local
file="$testdir/roomdirectory-admin.desktop"
[[ -x $file ]]
grep -Fxq "Exec=\"$PWD/tools/admin.sh\" dev@pi.local" "$file"
if command -v desktop-file-validate >/dev/null; then desktop-file-validate "$file"; fi
touch "$testdir/busy"
if run; then exit 1; fi
mv "$testdir/busy" "$testdir/offline"
if run; then exit 1; fi
wait_for test ! -e "$testdir/connected"
[[ ! -e $testdir/urls ]]
rm "$testdir/offline"
tools/admin.sh dev@pi.local </dev/null &
owner=$!
wait_for test -s "$testdir/urls"
run
[[ $(wc -l < "$testdir/starts") == 2 ]]
[[ $(grep -Fxc 'http://127.0.0.1:42081/' "$testdir/urls") == 2 ]]
kill "$owner"
wait "$owner"
owner=
wait_for test ! -e "$testdir/connected"
echo 'PASS  Desktop shortcut, busy port, offline dashboard, browser launch, reuse and disconnect'
