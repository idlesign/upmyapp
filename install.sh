#!/bin/sh
set -eu
umask 022
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH

fail() {
    printf 'install.sh: %s\n' "$1" >&2
    exit 1
}

[ "$(uname -sm)" = "Linux x86_64" ] || fail "Linux x86-64 is required"
[ -d /run/systemd/system ] || fail "systemd is required"
[ "$#" -le 1 ] || fail "usage: install.sh [path-to-trusted-local-binary]"

destination=/usr/local/bin/uma
root=/opt/uma
[ ! -e "$destination" ] && [ ! -L "$destination" ] || fail "uma already exists; use uma self-update"
[ ! -e "$root" ] && [ ! -L "$root" ] || fail "refusing to overwrite /opt/uma"

for tool in systemd-run openssl curl sha256sum; do
    command -v "$tool" >/dev/null || fail "missing $tool"
done

temporary=$(mktemp -d)
trap 'rm -rf -- "$temporary"' EXIT
trap 'exit 1' INT TERM HUP

if [ "$#" -eq 1 ]; then
    [ -f "$1" ] || fail "expected a local executable"
    cp -- "$1" "$temporary/uma"
else
    url=https://github.com/idlesign/upmyapp/releases/latest/download/uma-linux-x86_64
    curl -qfsSL --proto '=https' --proto-redir '=https' -o "$temporary/uma" "$url"
    curl -qfsSL --proto '=https' --proto-redir '=https' -o "$temporary/checksum" "$url.sha256"
    expected=$(awk 'NR == 1 {print $1}' "$temporary/checksum")
    actual=$(sha256sum "$temporary/uma" | cut -d ' ' -f 1)
    [ "$expected" = "$actual" ] || fail "checksum mismatch"
fi

as_root() {
    if [ "$(id -u)" -eq 0 ]; then
        "$@"
    else
        sudo -- "$@"
    fi
}

as_root mkdir -m 0755 "$root"
as_root install -o root -g root -m 0755 "$temporary/uma" "$root/uma"
printf 'upmyapp\n' > "$temporary/owner"
as_root install -o root -g root -m 0600 "$temporary/owner" "$root/.owner"
as_root install -d -o root -g root -m 0700 "$root/apps"
as_root ln -s "$root/uma" "$destination"
printf '%s\n' "UMA installed. Run uma --help."
