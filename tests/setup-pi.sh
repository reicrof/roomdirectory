#!/usr/bin/env bash
# Exercise the workstation wrapper without network access or root privileges.
set -euo pipefail
testdir=$(mktemp -d)
trap 'rm -rf -- "$testdir"' EXIT
export testdir PATH="$testdir/bin:$PATH"
mkdir "$testdir/bin" "$testdir/tools" "$testdir/dist"
cp "$(dirname "$0")/../tools/setup-pi.sh" "$testdir/tools/"
cd "$testdir"

cat > bin/ssh <<'SH'
#!/usr/bin/env bash
set -eu
echo "$3" >> "$testdir/connections"
[[ $2 == -- && $# == 4 ]]
if [[ $4 == *sudo* ]]; then [[ $1 == -t ]]; fi
if [[ $1 == -T && -n ${CORRUPT:-} ]]; then
    printf 'bad upload' | sh -c "$4"
else
    sh -c "$4"
fi
SH
cat > bin/sudo <<'SH'
#!/bin/sh
test "$1" = ./install-pi.sh || exit 1
exec "$@"
SH
name=room-directory-pi4-arm64
mkdir "$name"
cat > "$name/install-pi.sh" <<'SH'
#!/bin/sh
test "$(stat -c %a ..)" = 700 || exit 1
echo "$*" > "$testdir/installed"
dirname "$PWD" > "$testdir/stage"
exit "${INSTALL_STATUS:-0}"
SH
chmod +x bin/* "$name/install-pi.sh"
tar -czf "dist/$name.tar.gz" "$name"

reject() {
    if tools/setup-pi.sh "$@" >output 2>&1; then
        echo "Unexpected success for $*" >&2
        exit 1
    fi
}
pi=charles@directory.local
ddns=fieldwork.mynetgear.com
reject "$pi" "$ddns"
echo invalid > "dist/$name.tar.gz.sha256"
reject "$pi" "$ddns"
grep -q 'Local checksum mismatch' output
(cd dist && sha256sum "$name.tar.gz" > "$name.tar.gz.sha256")
for invalid in '-oX@pi' 'a@pi;id' 'a@pi@pi' 'a@127.1' 'a@192.168.00.1' 'a@256.1.1.1'; do
    reject "$invalid" "$ddns"
done
# shellcheck disable=SC2016  # Deliberately pass literal metacharacters.
for invalid in pi pi.LOCAL 192.168.1.1 'a..com' 'a-.com' 'a.com;id' '$(id).com'; do
    reject "$pi" "$invalid"
done
[[ ! -e connections ]]
CORRUPT=1 reject "$pi" "$ddns"
grep -q FAILED output
[[ ! -e installed ]]
INSTALL_STATUS=4 reject charles@192.168.1.50 "$ddns"
[[ $(<installed) == "$ddns" && ! -e $(<stage) ]]
tools/setup-pi.sh "$pi" FIELDWORK.MYNETGEAR.COM >output
[[ $(<installed) == "$ddns" && ! -e $(<stage) ]]
grep -Fq "ssh -t $pi 'sudo room-directory status'" output
grep -Fq "ssh -t $pi sudo cat /etc/room-directory/admin.secret" output
grep -Fq "127.0.0.1:42080:127.0.0.1:42080 $pi" output
grep -Fq "http://127.0.0.1:42080" output
