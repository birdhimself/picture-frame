#!/usr/bin/env bash
# Tries the plane kiosk on an installed frame for about a minute, and compares
# it with the browser. Changes nothing permanently: the browser comes back when
# the script ends, however it ends.
#
#   sudo ./try-on-pi.sh
#   sudo ./try-on-pi.sh --stay    keep running until Ctrl+C
set -euo pipefail

cd "$(dirname "$0")"
echo "try-on-pi.sh, version 4"
stay=0
for arg in "$@"; do
    case "$arg" in
        --stay) stay=1 ;;
        *) echo "unknown option: $arg" >&2; exit 2 ;;
    esac
done
[ "$(id -u)" -eq 0 ] || { echo "run this with sudo" >&2; exit 1; }
[ -x ./plane-kiosk ] || { echo "plane-kiosk must be next to this script" >&2; exit 1; }
unit="plane-kiosk-try"
# The frame's user may not have access to this folder.
program="$(mktemp /var/tmp/plane-kiosk-try.XXXXXX)"
trap 'rm -f "$program"' EXIT
install -m 0755 plane-kiosk "$program"
# Memory a unit uses, in MB. Shared memory is split between the processes
# sharing it, so that nothing is counted twice.
memory() {
    local pid total=0 kb
    for pid in $(cat "/sys/fs/cgroup/system.slice/$1.service/cgroup.procs" 2>/dev/null); do
        kb="$(awk '/^Pss:/ {print $2}' "/proc/$pid/smaps_rollup" 2>/dev/null || true)"
        total=$((total + ${kb:-0}))
    done
    echo $((total / 1024))
}
# Includes what graphics buffers and the compositor take, which memory() misses.
available() { awk '/^MemAvailable:/ {print int($2 / 1024)}' /proc/meminfo; }
cpu_ms() {
    local ns
    ns="$(systemctl show -p CPUUsageNSec --value "$1.service")"
    case "$ns" in '' | *[!0-9]*) echo 0 ;; *) echo $((ns / 1000000)) ;; esac
}
# Five slide changes, 12 seconds apart. Prints memory and processor use.
measure() {
    local begin i
    begin="$(cpu_ms "$1")"
    for i in 1 2 3 4 5; do
        curl -s -o /dev/null -X POST http://localhost/api/slideshow/next || true
        sleep 12
        [ "$i" -lt 5 ] || echo "$(memory "$1") MB, $((($(cpu_ms "$1") - begin) / 600)) % CPU, $(available) MB available on the whole Pi"
    done
}

restore() {
    trap - EXIT INT TERM
    echo "restoring the browser..."
    systemctl stop "$unit.service" 2>/dev/null || true
    systemctl start labwc.service kiosk-browser.service
    rm -f "$program"
}

user="$(systemctl show -p User --value labwc.service)"
browser="not running"
if systemctl is-active --quiet kiosk-browser.service; then
    echo "measuring the browser for a minute..."
    browser="$(measure kiosk-browser)"
fi

trap restore EXIT INT TERM
systemctl reset-failed "$unit.service" 2>/dev/null || true
systemctl stop kiosk-browser.service labwc.service
since="$(date '+%Y-%m-%d %H:%M:%S')"
systemd-run --quiet --unit="$unit" --uid="$user" -p SupplementaryGroups=video "$program"

echo "starting the plane kiosk..."
for _ in $(seq 90); do
    [ "$(journalctl -u "$unit" --since "$since" -o cat | grep -c '^first photo')" -eq 0 ] || break
    systemctl is-active --quiet "$unit.service" || break
    sleep 1
done
if ! systemctl is-active --quiet "$unit.service"; then
    echo "the plane kiosk stopped by itself:" >&2
    journalctl -u "$unit" --since "$since" --no-pager -o cat >&2
    exit 1
fi
echo "measuring the plane kiosk for a minute, have a look at the screen..."
planes="$(measure "$unit")"
if [ "$stay" -eq 1 ]; then
    echo "staying on, Ctrl+C to go back to the browser"
    while systemctl is-active --quiet "$unit.service"; do sleep 2; done
fi

echo
echo "=== log ==="
journalctl -u "$unit" --since "$since" --no-pager -o cat
echo
echo "=== result ==="
echo "browser: $browser"
echo "planes:  $planes"
