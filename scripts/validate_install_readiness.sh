#!/usr/bin/env bash
# Exercise install.sh with real loopback servers and a fake systemd user bus.
set -euo pipefail
umask 077
binary=$(realpath -- "${1:?Pass the Workboard binary to test}")
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
installer=${WORKBOARD_TEST_INSTALLER:-$root/install.sh}
tmp=$(mktemp -d)
server=
pending=
cleanup() {
    for pid in "$server" "$pending"; do
        if [[ -n $pid ]]; then
            kill "$pid" 2>/dev/null || true
            wait "$pid" 2>/dev/null || true
        fi
    done
    rm -rf -- "$tmp"
}
trap cleanup EXIT

mkdir "$tmp/bin"
cat >"$tmp/bin/systemctl" <<'STUB'
#!/usr/bin/env bash
set -eu
[[ $1 == --user ]]
shift
case "$*" in
    'show-environment'|'daemon-reload'|'is-active --quiet soulsteads-workboard.service') ;;
    'start soulsteads-workboard.service') printf '%s\n' start >>"$XDG_CONFIG_HOME/manager.log" ;;
    'enable soulsteads-workboard.service'|'enable --now soulsteads-workboard.service')
        printf '%s\n' enable >>"$XDG_CONFIG_HOME/manager.log"
        touch "$XDG_CONFIG_HOME/enabled" ;;
    'stop soulsteads-workboard.service') printf '%s\n' stop >>"$XDG_CONFIG_HOME/manager.log" ;;
    'show --property=MainPID --value soulsteads-workboard.service')
        printf '%s\n' probe >>"$XDG_CONFIG_HOME/manager.log"
        printf '%s\n' "$WORKBOARD_TEST_MAINPID" ;;
    *) exit 2 ;;
esac
STUB
chmod 700 "$tmp/bin/systemctl"
export PATH="$tmp/bin:$PATH"
export HOME="$tmp" XDG_CONFIG_HOME="$tmp/config" WORKBOARD_BIN="$binary"
unset WORKBOARD_API_KEY

for db in board other; do
    "$binary" --db "$tmp/$db.sqlite3" setup >/dev/null
done

start_listener() {
    "$binary" --db "$1" web --listen 127.0.0.1:7878 >"$tmp/server.log" 2>&1 &
    server=$!
    for (( attempt=0; attempt<25; attempt++ )); do
        if ! kill -0 "$server" 2>/dev/null; then
            cat "$tmp/server.log" >&2
            return 1
        fi
        if curl --noproxy '*' -fsS --max-time 1 http://127.0.0.1:7878/ >/dev/null 2>&1; then
            return 0
        fi
        sleep .2
    done
    cat "$tmp/server.log" >&2
    return 1
}
install_service() {
    WORKBOARD_TEST_MAINPID=$1 bash "$installer" --db "$tmp/board.sqlite3" --install-service
}

start_listener "$tmp/board.sqlite3"
install_service "$server" >"$tmp/install.log" 2>&1 || { cat "$tmp/install.log" >&2; exit 1; }
grep -Fq 'Workboard is ready: http://127.0.0.1:7878' "$tmp/install.log"
kill "$server"
wait "$server" 2>/dev/null || true
server=

# A different Workboard can return the same HTML with status 200. The unit
# being installed cannot bind, while the fake manager still reports active.
start_listener "$tmp/other.sqlite3"
if "$binary" --db "$tmp/board.sqlite3" web --listen 127.0.0.1:7878 >"$tmp/bind.log" 2>&1; then
    echo 'Expected Workboard to reject the occupied port' >&2
    exit 1
fi
grep -qi 'address already in use' "$tmp/bind.log"
sleep 90 &
pending=$!
original_config=$XDG_CONFIG_HOME
export XDG_CONFIG_HOME="$tmp/new-config"
if install_service "$pending" >"$tmp/install.log" 2>&1; then
    cat "$tmp/install.log" >&2
    echo 'Installer accepted an unrelated HTTP listener' >&2
    exit 1
fi
grep -Fq 'Could not confirm the Workboard service is listening' "$tmp/install.log"
if grep -Fq 'Workboard is ready:' "$tmp/install.log"; then
    cat "$tmp/install.log" >&2
    exit 1
fi
if [[ -e $XDG_CONFIG_HOME/enabled ]]; then
    echo 'Installer enabled a new Workboard service that could not bind' >&2
    exit 1
fi
[[ $(head -1 "$XDG_CONFIG_HOME/manager.log") == start ]]
[[ $(tail -1 "$XDG_CONFIG_HOME/manager.log") == stop ]]
[[ -f $tmp/board.sqlite3 && -f $XDG_CONFIG_HOME/systemd/user/soulsteads-workboard.service ]]

export XDG_CONFIG_HOME="$original_config"
[[ -f $XDG_CONFIG_HOME/enabled ]]
[[ $(head -1 "$XDG_CONFIG_HOME/manager.log") == start ]]
[[ $(tail -1 "$XDG_CONFIG_HOME/manager.log") == enable ]]
: >"$XDG_CONFIG_HOME/manager.log"
if install_service "$pending" >"$tmp/install.log" 2>&1; then
    echo 'Installer accepted an unrelated listener for an existing service' >&2
    exit 1
fi
[[ -f $XDG_CONFIG_HOME/enabled ]]
! grep -E '^(stop|enable)$' "$XDG_CONFIG_HOME/manager.log" || exit 1
echo 'Readiness and enablement verified for healthy, failed-new, and existing services'
