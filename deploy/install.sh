#!/usr/bin/env bash
# Fetch, verify, and provision the picture-frame on a Raspberry Pi. See --help.
set -euo pipefail

REPO="birdhimself/picture-frame"
# Trust anchor; must match deploy/minisign.pub and the updater's embedded key.
MINISIGN_PUBKEY="RWTcX4PUE0prKzxRvYDayxtzeT6E7UoPgw2AtBDQvH4e3lM5dDHLfim6"
# An account of its own, without a login or sudo rights, for everything the frame runs.
DEFAULT_USER="pictureframe"
DEFAULT_DIR="/var/lib/picture-frame"
UNIT_DIR="/etc/systemd/system"
POLKIT_DIR="/etc/polkit-1/rules.d"
POLKIT_RULES="50-pictureframe-networkmanager 50-pictureframe-power"

DRY_RUN=0
NON_INTERACTIVE=0
DO_UNINSTALL=0
VERSION="latest"
ARCH_OVERRIDE=""
INSTALL_DIR=""
SERVICE_USER=""
DISPLAY_BACKEND=""
DISPLAY_BACKEND_SET=0
SWITCH_DISPLAY=0
MIGRATE_USER=0
DISPLAY_OUTPUT=""
DISPLAY_OUTPUT_SET=0
GITHUB_TOKEN=""
NO_AP=0
AP_SSID="PictureFrame"
AP_SSID_SET=0
AP_PASSWORD=""
AP_PASSWORD_SET=0
APP_PASSWORD=""
APP_PASSWORD_SET=0
UNATTENDED_UPGRADES=1
UNATTENDED_UPGRADES_SET=0

ARCH=""
WLAN_IFACE=""
HOSTNAME=""
NEW_HOSTNAME=""
DISPLAY_CONN=""
SRC_DIR=""      # deploy/ templates
PAYLOAD_DIR=""  # the programs
APT_UPDATED=0
RELEASE_TAG=""
RELEASE_JSON=""
TARBALL=""
WORKDIR=""

# The install found on this device, if any.
OLD_USER=""
OLD_DIR=""

# How far a migration got, for undo_migration.
ACCOUNT_CREATED=0
DIR_CREATED=0
FRAME_STOPPED=0
RUNNING_UNITS=""

log()  { printf '==> %s\n' "$*"; }
warn() { printf 'WARN: %s\n' "$*" >&2; }
err()  { printf 'ERROR: %s\n' "$*" >&2; exit 1; }

# return 0 so an empty WORKDIR (dry-run) doesn't make the trap's status exit 1.
cleanup() {
    [ "$MIGRATE_USER" -eq 0 ] || undo_migration
    [ -n "${WORKDIR:-}" ] && rm -rf "$WORKDIR"
    return 0
}
trap cleanup EXIT

run_cmd() {
    if [ "$DRY_RUN" -eq 1 ]; then
        printf '[dry-run] %s\n' "$*"
    else
        "$@"
    fi
}

write_file() {
    local path="$1"
    if [ "$DRY_RUN" -eq 1 ]; then
        printf '[dry-run] write %s:\n' "$path"
        sed 's/^/    | /'
    else
        cat > "$path"
    fi
}

# The service user controls INSTALL_DIR and may be compromised, so root never reads, writes
# or runs anything in there itself: a symlink could point it at any file on the system.
as_user() { (cd / && runuser -u "$SERVICE_USER" -- "$@"); }
as_old_user() { (cd / && runuser -u "$OLD_USER" -- "$@"); }

# Writes stdin to a file in INSTALL_DIR. Replaced, not overwritten: a running program's
# file can't be written to.
put_file() {
    local mode="$1" path="$2"
    if [ "$DRY_RUN" -eq 1 ]; then
        printf '[dry-run] write %s\n' "$path"
        cat > /dev/null
        return
    fi
    # shellcheck disable=SC2016 # expanded by the inner shell
    as_user sh -c 'umask 077; rm -f "$2.new"; cat > "$2.new" && chmod "$1" "$2.new" && mv -fT "$2.new" "$2"' sh "$mode" "$path" \
        || err "could not write $path as $SERVICE_USER"
}

# apt-get update runs once per invocation.
apt_install() {
    if [ "$APT_UPDATED" -eq 0 ]; then
        run_cmd apt-get update
        APT_UPDATED=1
    fi
    run_cmd apt-get install -y "$@"
}

remove_unit() {
    local name="$1" path="$UNIT_DIR/$1.service"
    if [ -f "$path" ] || [ "$DRY_RUN" -eq 1 ]; then
        run_cmd systemctl disable --now "$name.service" 2>/dev/null || true
        run_cmd rm -f "$path"
    fi
}

# /dev/tty so prompts work under `curl | sudo bash` (stdin is the script).
prompt()        { read -r -p "$1" "${2?}" < /dev/tty; }
prompt_secret() { read -r -s -p "$1" "${2?}" < /dev/tty; printf '\n' > /dev/tty; }

# Echoes the path or "". Must return 0: a non-zero return aborts `cfg="$(...)"` under set -e.
find_boot_file() {
    local f
    for f in "/boot/firmware/$1" "/boot/$1"; do
        [ -f "$f" ] && { printf '%s' "$f"; return 0; }
    done
    return 0
}

gh_curl() {
    if [ -n "$GITHUB_TOKEN" ]; then
        curl -fsSL -H "Authorization: Bearer $GITHUB_TOKEN" "$@"
    else
        curl -fsSL "$@"
    fi
}

ap_wanted() { [ "$NO_AP" -eq 0 ] && [ "$AP_SSID_SET" -eq 1 ]; }

# Sets `key = value` under [section], replacing a commented/existing key, else
# appending. value is verbatim (caller quotes). via ENVIRON, not -v: -v eats backslashes.
set_toml_key() {
    local file="$1" section="[$2]" key="$3" value="$4" tmp
    tmp="$(mktemp)"
    as_user cat "$file" | pf_val="$value" awk -v section="$section" -v key="$key" '
        BEGIN { in_section=0; done=0; value=ENVIRON["pf_val"] }
        /^\[/ {
            if (in_section && !done) { print key " = " value; done=1 }
            in_section = ($0 == section)
            print; next
        }
        {
            if (in_section && !done) {
                line=$0; sub(/^[[:space:]]*#?[[:space:]]*/, "", line)
                if (line ~ "^" key "[[:space:]]*=") { print key " = " value; done=1; next }
            }
            print
        }
        END {
            if (in_section && !done) { print key " = " value; done=1 }
            if (!done) { print ""; print section; print key " = " value }
        }
    ' > "$tmp"
    put_file 0600 "$file" < "$tmp"
    rm -f "$tmp"
}

# Sets a key in config.toml, and in the settings saved from the web UI, which win.
set_config_key() {
    local section="$1" key="$2" value="$3" file
    set_toml_key "$INSTALL_DIR/config.toml" "$section" "$key" "$value"
    file="$INSTALL_DIR/runtime-overrides.toml"
    if as_user grep -qxF "[$section]" "$file" 2>/dev/null; then
        set_toml_key "$file" "$section" "$key" "$value"
    fi
}

usage() {
    cat <<'EOF'
install.sh: fetch, verify, and provision the picture-frame.

Usage:
  curl -fsSL https://github.com/birdhimself/picture-frame/releases/latest/download/install.sh | sudo bash
  sudo bash install.sh [flags]
  sudo bash install.sh --uninstall

Flags:
  --version <tag>             Install a specific release (default: latest stable).
  --arch <armv6|armv7|arm64>  Override CPU-arch autodetection.
  --install-dir <path>        Install location (default: where the frame is already
                              installed, else /var/lib/picture-frame).
  --user <name>               Service user, created if missing (default: what the
                              frame already uses, else pictureframe).
  --migrate-user              Only move an installed frame from a login account to
                              an account of its own, with its settings and photos,
                              then exit. The old folder is kept.
  --display-backend <name>    wlopm, vcgencmd or planes. Default: what the frame
                              already uses, else planes on ARMv6, else wlopm.
                              vcgencmd is a legacy fallback: lighter on RAM/CPU
                              (no compositor) but showed instability in testing
                              that labwc/wlopm does not.
                              planes replaces the browser with plane-kiosk, for
                              a Pi 1 or Zero W; not on a 64-bit OS.
  --switch-display <name>     Only change the display backend of an installed
                              frame, then restart its services and exit.
  --display-output <name>     Override the detected connector (e.g. HDMI-A-2, DSI-1).
  --hostname <name>           Rename the device. Without this flag you are asked,
                              or, with --non-interactive, the name is kept.
  --ssid <name>               Enable the WiFi-recovery AP with this SSID.
  --ap-password <pw>          AP password (optional; open AP if omitted).
  --no-ap                     Do not configure the AP fallback.
  --app-password <pw>         Admin web-UI password (bcrypt-hashed locally).
  --github-token <token>      Token for fetching from a private repo.
  --no-unattended-upgrades    Skip enabling automatic OS security updates
                              (enabled by default; security origin only, no reboot).
  --non-interactive, --yes    Never prompt; use flags/defaults only.
  --dry-run                   Print actions without executing them.
  --uninstall                 Reverse a previous install and exit.
  -h, --help                  Show this help.
EOF
}

parse_args() {
    while [ $# -gt 0 ]; do
        case "$1" in
            --version)         VERSION="${2:?--version requires a value}"; shift 2 ;;
            --arch)            ARCH_OVERRIDE="${2:?--arch requires a value}"; shift 2 ;;
            --install-dir)     INSTALL_DIR="${2:?--install-dir requires a value}"; shift 2 ;;
            --user)            SERVICE_USER="${2:?--user requires a value}"; shift 2 ;;
            --display-backend) DISPLAY_BACKEND="${2:?--display-backend requires a value}"; DISPLAY_BACKEND_SET=1; shift 2 ;;
            --switch-display)  DISPLAY_BACKEND="${2:?--switch-display requires a value}"; DISPLAY_BACKEND_SET=1; SWITCH_DISPLAY=1; shift 2 ;;
            --migrate-user)    MIGRATE_USER=1; shift ;;
            --display-output)  DISPLAY_OUTPUT="${2:?--display-output requires a value}"; DISPLAY_OUTPUT_SET=1; shift 2 ;;
            --hostname)        NEW_HOSTNAME="${2:?--hostname requires a value}"; shift 2 ;;
            --ssid)            AP_SSID="${2:?--ssid requires a value}"; AP_SSID_SET=1; shift 2 ;;
            --ap-password)     AP_PASSWORD="${2:?--ap-password requires a value}"; AP_PASSWORD_SET=1; shift 2 ;;
            --no-ap)           NO_AP=1; shift ;;
            --app-password)    APP_PASSWORD="${2:?--app-password requires a value}"; APP_PASSWORD_SET=1; shift 2 ;;
            --github-token)    GITHUB_TOKEN="${2:?--github-token requires a value}"; shift 2 ;;
            --no-unattended-upgrades) UNATTENDED_UPGRADES=0; UNATTENDED_UPGRADES_SET=1; shift ;;
            --non-interactive|--yes) NON_INTERACTIVE=1; shift ;;
            --dry-run)         DRY_RUN=1; shift ;;
            --uninstall)       DO_UNINSTALL=1; shift ;;
            -h|--help)         usage; exit 0 ;;
            *) err "unknown argument: $1 (see --help)" ;;
        esac
    done
    case "$DISPLAY_BACKEND" in
        ""|wlopm|vcgencmd|planes) ;;
        *) err "invalid display backend: $DISPLAY_BACKEND (want wlopm, vcgencmd or planes)" ;;
    esac
    if [ "$MIGRATE_USER" -eq 1 ] && [ $((DISPLAY_BACKEND_SET + DO_UNINSTALL)) -gt 0 ]; then
        err "--migrate-user can't be combined with --uninstall, --display-backend or --switch-display"
    fi
}

require_root() {
    [ "$DRY_RUN" -eq 1 ] && return
    [ "$(id -u)" -eq 0 ] || err "must run as root, re-run with: sudo bash install.sh"
}

require_tty() {
    [ "$NON_INTERACTIVE" -eq 1 ] && return
    if [ ! -e /dev/tty ] || ! { : < /dev/tty; } 2>/dev/null; then
        err "no terminal for prompts, re-run with --non-interactive (and flags)"
    fi
}

account_field() { getent passwd "$1" | cut -d: -f"$2" || true; }

# True for an account someone can log in to, so one that may well have sudo rights.
is_login_account() {
    case "$(account_field "$1" 7)" in
        ""|*/nologin|*/false) return 1 ;;
    esac
}

unit_setting() { sed -n "s/^$1=//p" "$UNIT_DIR/kiosk-backend.service" 2>/dev/null | head -1 || true; }

find_existing_install() {
    OLD_USER="$(unit_setting User)"
    OLD_DIR="$(unit_setting WorkingDirectory)"
    [ -z "$OLD_USER" ] || return 0
    # Uninstalling leaves settings and photos behind; pick them up again.
    local home=""
    [ -z "${SUDO_USER:-}" ] || home="$(account_field "$SUDO_USER" 6)"
    if [ -f "$DEFAULT_DIR/config.toml" ]; then
        OLD_USER="$DEFAULT_USER" OLD_DIR="$DEFAULT_DIR"
    elif [ -n "$home" ] && [ -f "$home/picture-frame/config.toml" ]; then
        OLD_USER="$SUDO_USER" OLD_DIR="$home/picture-frame"
    fi
}

resolve_user_and_dir() {
    find_existing_install
    if [ "$MIGRATE_USER" -eq 1 ]; then
        SERVICE_USER="${SERVICE_USER:-$DEFAULT_USER}"
        INSTALL_DIR="${INSTALL_DIR:-$DEFAULT_DIR}"
        return
    fi
    if [ -z "$SERVICE_USER" ]; then
        SERVICE_USER="${OLD_USER:-$DEFAULT_USER}"
        [ -n "$OLD_USER" ] || ! is_login_account "$SERVICE_USER" \
            || err "'$SERVICE_USER' is a login account here; pass --user with another name to create, or --user $SERVICE_USER to use it anyway"
    fi
    [ -z "$INSTALL_DIR" ] || return 0
    if [ "$SERVICE_USER" = "$OLD_USER" ]; then
        INSTALL_DIR="$OLD_DIR"
    elif is_login_account "$SERVICE_USER"; then
        INSTALL_DIR="$(account_field "$SERVICE_USER" 6)/picture-frame"
    else
        INSTALL_DIR="$DEFAULT_DIR"
    fi
}

create_service_user() {
    ! id -u "$SERVICE_USER" >/dev/null 2>&1 || return 0
    log "creating the account $SERVICE_USER, without a login"
    run_cmd useradd --system --user-group --home-dir "$INSTALL_DIR" --no-create-home \
        --shell /usr/sbin/nologin --comment "Picture frame" "$SERVICE_USER"
    ACCOUNT_CREATED=1
}

create_install_dir() {
    if [ "$DRY_RUN" -eq 1 ]; then log "[dry-run] would create $INSTALL_DIR"; return; fi
    if [ ! -d "$INSTALL_DIR" ]; then
        # As the user first, so that root creates nothing in a folder someone else controls.
        as_user mkdir -p -- "$INSTALL_DIR" 2>/dev/null \
            || install -d -m 0750 -o "$SERVICE_USER" -g "$(id -gn "$SERVICE_USER")" -- "$INSTALL_DIR"
        DIR_CREATED=1
    fi
    # shellcheck disable=SC2016 # expanded by the inner shell
    as_user sh -c 'test -w "$1" && test -x "$1"' sh "$INSTALL_DIR" \
        || err "$SERVICE_USER can't write to $INSTALL_DIR; check who owns it, and that the folders above it are accessible"
    [ ! -e "$INSTALL_DIR/config.toml" ] || as_user test -r "$INSTALL_DIR/config.toml" \
        || err "$SERVICE_USER can't read $INSTALL_DIR/config.toml; it should be the owner"
}

suggest_migration() {
    is_login_account "$SERVICE_USER" || return 0
    log "the frame runs as the login account $SERVICE_USER. An account of its own is safer; to move it there, run this installer with --migrate-user"
}

detect_arch() {
    if [ -n "$ARCH_OVERRIDE" ]; then ARCH="$ARCH_OVERRIDE"; return; fi
    local m; m="$(uname -m)"
    case "$m" in
        aarch64) ARCH="arm64" ;;
        armv7l)  ARCH="armv7" ;;
        armv6l)  ARCH="armv6" ;;
        *)
            # --dry-run must run on a non-Pi dev box; assume a target rather than abort.
            if [ "$DRY_RUN" -eq 1 ]; then
                warn "non-Pi arch '$m'; dry-run assuming arm64 (use --arch to override)"
                ARCH="arm64"
            else
                err "unsupported architecture '$m'; pass --arch armv6|armv7|arm64"
            fi
            ;;
    esac
}

# The [display] backend a frame is set to; settings from the web UI win.
configured_display_backend() {
    local file value
    for file in "$INSTALL_DIR/runtime-overrides.toml" "$INSTALL_DIR/config.toml"; do
        [ -f "$file" ] || continue
        value="$(awk -F= '
            /^\[/ { in_section = ($0 == "[display]"); next }
            in_section && $1 ~ /^[[:space:]]*backend[[:space:]]*$/ {
                sub(/#.*/, "", $2); gsub(/[^a-z]/, "", $2); print $2; exit
            }' "$file")"
        [ -z "$value" ] || { printf '%s' "$value"; return 0; }
    done
}

choose_display_backend() {
    [ -z "$DISPLAY_BACKEND" ] || return 0
    DISPLAY_BACKEND="$(configured_display_backend)"
    [ -z "$DISPLAY_BACKEND" ] || return 0
    # A browser is too much for these; see plane-kiosk/README.md.
    if [ "$ARCH" = "armv6" ]; then DISPLAY_BACKEND="planes"; else DISPLAY_BACKEND="wlopm"; fi
}

resolve_release() {
    local api
    if [ "$VERSION" = "latest" ]; then
        api="https://api.github.com/repos/$REPO/releases/latest"
    else
        api="https://api.github.com/repos/$REPO/releases/tags/$VERSION"
    fi
    RELEASE_JSON="$(gh_curl "$api")" || err "could not query the release from $REPO"
    if [ "$VERSION" = "latest" ]; then
        # || true: an absent tag_name fails the pipeline, aborting before the check under set -e.
        RELEASE_TAG="$(printf '%s' "$RELEASE_JSON" | grep -m1 '"tag_name"' \
            | sed -E 's/.*"tag_name":[[:space:]]*"([^"]+)".*/\1/' || true)"
        [ -n "$RELEASE_TAG" ] || err "could not parse the latest release tag from $REPO (rate-limited? try --version)"
    else
        RELEASE_TAG="$VERSION"
    fi
    # goreleaser strips the leading v: v1.2.3 -> picture-frame_1.2.3_...
    TARBALL="picture-frame_${RELEASE_TAG#v}_linux_${ARCH}.tar.gz"
    log "release $RELEASE_TAG ($ARCH) -> $TARBALL"
}

# Numeric asset id for a name in RELEASE_JSON. "id" sits 2 lines above "name".
asset_id_for() {
    printf '%s' "$RELEASE_JSON" | grep -B3 -F "\"name\": \"$1\"" \
        | grep -oE '"id": [0-9]+' | head -1 | grep -oE '[0-9]+'
}

# API asset endpoint, not browser_download_url (which 404s on private repos even with a token).
download_asset() {
    local id
    id="$(asset_id_for "$1")"
    [ -n "$id" ] || err "release $RELEASE_TAG has no asset named $1"
    gh_curl -H "Accept: application/octet-stream" \
        "https://api.github.com/repos/$REPO/releases/assets/$id" -o "$2" \
        || err "download of $1 failed"
}

download_release() {
    WORKDIR="$(mktemp -d -p /var/tmp)" # not /tmp, which is in memory
    log "downloading release assets"
    download_asset "$TARBALL"              "$WORKDIR/$TARBALL"
    download_asset "checksums.txt"         "$WORKDIR/checksums.txt"
    download_asset "checksums.txt.minisig" "$WORKDIR/checksums.txt.minisig"
}

verify_release() {
    log "verifying signature and checksum"
    command -v minisign >/dev/null || err "minisign missing (the dependency step should have installed it)"
    ( cd "$WORKDIR" && minisign -V -P "$MINISIGN_PUBKEY" -m checksums.txt -x checksums.txt.minisig ) \
        || err "minisign signature verification failed"
    ( cd "$WORKDIR" && grep " ${TARBALL}\$" checksums.txt | sha256sum -c - ) \
        || err "sha256 checksum mismatch for $TARBALL"
}

extract_release() {
    PAYLOAD_DIR="$WORKDIR/payload"
    mkdir "$PAYLOAD_DIR"
    tar -xzf "$WORKDIR/$TARBALL" -C "$PAYLOAD_DIR" --no-same-owner
}

# Always from the signed release, never from an earlier download in INSTALL_DIR: root
# installs system files from it, and the service user could have changed that copy.
fetch_and_verify() {
    if [ "$DRY_RUN" -eq 1 ]; then
        log "[dry-run] would resolve/download/verify release '$VERSION' for $ARCH"
        return
    fi
    resolve_release
    download_release
    verify_release
    extract_release
}

# deploy/ next to this script, as in dist/pi-bundle. Not the one older versions left in the
# install dir, which the service user can change.
find_bundle() {
    local self="${BASH_SOURCE[0]:-}" dir installed
    [ -n "$self" ] && [ -f "$self" ] || return 0
    dir="$(cd "$(dirname "$self")" && pwd -P)"
    [ -d "$dir/systemd" ] || return 0
    for installed in "$INSTALL_DIR" "$OLD_DIR"; do
        [ -n "$installed" ] || continue
        case "$dir/" in
            "$(realpath -m -- "$installed")"/*) warn "ignoring $dir, downloading the release instead"; return 0 ;;
        esac
    done
    SRC_DIR="$dir"
}

# For changes to an installed frame: a bundle as it is, else the release.
prepare_payload() {
    find_bundle
    if [ -n "$SRC_DIR" ]; then
        PAYLOAD_DIR="$SRC_DIR/.."
        return
    fi
    detect_arch
    if ! command -v minisign >/dev/null || ! command -v curl >/dev/null; then
        apt_install minisign curl ca-certificates
    fi
    fetch_and_verify
    SRC_DIR="$PAYLOAD_DIR/deploy"
}

install_programs() {
    log "installing to $INSTALL_DIR"
    create_install_dir
    local name mode
    for name in plane-kiosk picture-frame config.example.toml LICENSE README.md \
        THIRD_PARTY_NOTICES.txt PLANE_KIOSK_NOTICES.txt; do
        [ -f "$PAYLOAD_DIR/$name" ] || continue
        case "$name" in picture-frame|plane-kiosk) mode=0755 ;; *) mode=0644 ;; esac
        put_file "$mode" "$INSTALL_DIR/$name" < "$PAYLOAD_DIR/$name"
    done
}

install_runtime_deps() {
    local pkgs="dnsmasq-base bluez avahi-daemon"
    # seatd brokers seat/DRM access for the User= compositor/browser (no login session).
    [ "$DISPLAY_BACKEND" = "planes" ] || pkgs="$pkgs seatd cog"
    [ "$DISPLAY_BACKEND" = "wlopm" ] && pkgs="$pkgs labwc wlopm wlr-randr"
    log "installing runtime packages: $pkgs"
    # shellcheck disable=SC2086 # intentional word-splitting of the package list
    apt_install $pkgs
}

# Fresh Pi OS soft-blocks Bluetooth via rfkill; unblock so the (optional) BLE
# sensor adapter can power on. systemd-rfkill persists this across reboots.
enable_bluetooth() {
    if command -v rfkill >/dev/null; then
        run_cmd rfkill unblock bluetooth
    else
        warn "rfkill not found; for BLE sensors run: sudo rfkill unblock bluetooth"
    fi
}

# Debian's default config is security-origin-only, so we add nothing, debconf
# just turns the periodic run on. No reboot policy: kernel fixes wait for the next
# power cycle (a forced Zero reboot flashes the screen for minutes).
configure_unattended_upgrades() {
    if [ "$UNATTENDED_UPGRADES" -eq 0 ]; then
        log "automatic OS security updates: disabled"
        return
    fi
    log "enabling automatic OS security updates (unattended-upgrades)"
    # Preseed enable=true before install so the package's setup writes an enabled
    # 20auto-upgrades regardless of the image's default.
    run_cmd debconf-set-selections <<<'unattended-upgrades unattended-upgrades/enable_auto_updates boolean true'
    apt_install unattended-upgrades
}

check_networkmanager() {
    if [ "$DRY_RUN" -eq 1 ]; then
        log "[dry-run] would verify NetworkManager is the active network backend"
        return
    fi
    if ! systemctl is-active --quiet NetworkManager; then
        err "NetworkManager is not active. This installer needs NM (Raspberry Pi OS default). Enable it (raspi-config -> Advanced -> Network Config -> NetworkManager) and re-run."
    fi
}

# The WiFi interface, or "" on a wired Pi.
wifi_interface() {
    local dev
    for dev in /sys/class/net/*; do
        if [ -e "$dev/wireless" ] || [ -e "$dev/phy80211" ]; then
            printf '%s' "${dev##*/}"
            return 0
        fi
    done
}

# A name no other frame has, from the MAC of the WiFi (or else the wired) interface.
unique_hostname() {
    local iface dev; iface="$(wifi_interface)"
    if [ -z "$iface" ]; then
        for dev in /sys/class/net/*; do
            [ -e "$dev/device" ] && { iface="${dev##*/}"; break; }
        done
    fi
    [ -r "/sys/class/net/$iface/address" ] || return 0
    awk -F: '{printf "pictureframe-%s%s", $5, $6}' "/sys/class/net/$iface/address"
}

set_hostname() {
    WLAN_IFACE="$(wifi_interface)"
    HOSTNAME="$(uname -n)"
    [ -n "$NEW_HOSTNAME" ] || { log "keeping hostname $HOSTNAME"; return 0; }
    HOSTNAME="$NEW_HOSTNAME"
    log "setting hostname to $HOSTNAME"
    run_cmd hostnamectl set-hostname "$HOSTNAME"
}

install_polkit() {
    log "installing polkit rules"
    local rule src dst
    for rule in $POLKIT_RULES; do
        src="$SRC_DIR/polkit/$rule.rules"
        [ -f "$src" ] || { warn "missing polkit rule $src"; continue; }
        dst="$POLKIT_DIR/$rule.rules"
        sed "s/@@USER@@/$SERVICE_USER/g" "$src" | write_file "$dst"
        run_cmd chmod 644 "$dst"
    done
}

# The units that show the kiosk. The rest is the same for every display backend.
display_units() {
    case "$1" in
        wlopm)    echo "labwc kiosk-browser" ;;
        vcgencmd) echo "kiosk-browser-drm" ;;
        planes)   echo "plane-kiosk" ;;
    esac
}

require_plane_kiosk() {
    [ "$DISPLAY_BACKEND" = "planes" ] || return 0
    [ "$DRY_RUN" -eq 1 ] || [ -f "$PAYLOAD_DIR/plane-kiosk" ] || [ -f "$INSTALL_DIR/plane-kiosk" ] \
        || err "plane-kiosk is missing. Releases have it for 32-bit systems only; use --display-backend wlopm."
}

install_units() {
    log "installing systemd units ($DISPLAY_BACKEND)"
    local units other svc src dst
    units="$(display_units "$DISPLAY_BACKEND") kiosk-backend picture-frame-rollback"
    for other in wlopm vcgencmd planes; do
        [ "$other" = "$DISPLAY_BACKEND" ] && continue
        for svc in $(display_units "$other"); do remove_unit "$svc"; done
    done
    for svc in $units; do
        src="$SRC_DIR/systemd/${svc}.service"
        [ -f "$src" ] || { warn "missing unit template $src"; continue; }
        dst="$UNIT_DIR/${svc}.service"
        sed -e "s|@@USER@@|$SERVICE_USER|g" -e "s|@@INSTALL_DIR@@|$INSTALL_DIR|g" "$src" | write_file "$dst"
        run_cmd chmod 644 "$dst"
    done
    if [ "$DISPLAY_BACKEND" = "wlopm" ]; then
        log "installing kiosk launch script"
        put_file 0755 "$INSTALL_DIR/kiosk-browser-launch.sh" < "$SRC_DIR/kiosk-browser-launch.sh"
    fi
}

install_labwc() {
    [ "$DISPLAY_BACKEND" = "wlopm" ] || return 0
    log "installing labwc config"
    [ "$DRY_RUN" -eq 1 ] || as_user mkdir -p "$INSTALL_DIR/labwc"
    local file
    for file in "$SRC_DIR"/labwc/*; do
        [ ! -f "$file" ] || put_file 0644 "$INSTALL_DIR/labwc/${file##*/}" < "$file"
    done
}

# HDMI needs an EDID to count: one forced on by an earlier pin reports "connected" with nothing attached.
# sysfs stats edid as 0 bytes, so read it. Keep in sync with display.ResolveOutput.
detect_display_connector() {
    if [ -n "$DISPLAY_OUTPUT" ]; then DISPLAY_CONN="$DISPLAY_OUTPUT"; return; fi
    local dir name hdmi="" panel=""
    for dir in /sys/class/drm/card*-*; do
        [ "$(cat "$dir/status" 2>/dev/null)" = "connected" ] || continue
        name="${dir##*/}"
        name="${name#card*-}"
        case "$name" in
            HDMI-A-*)
                if [ -z "$hdmi" ] && [ "$(head -c 1 "$dir/edid" 2>/dev/null | wc -c)" -gt 0 ]; then hdmi="$name"; fi ;;
            Writeback-*) ;;
            *) if [ -z "$panel" ]; then panel="$name"; fi ;;
        esac
    done
    DISPLAY_CONN="${hdmi:-${panel:-HDMI-A-1}}"
    log "display connector: $DISPLAY_CONN"
}

configure_display() {
    set_display_overlay
    if [ "$DISPLAY_BACKEND" = "vcgencmd" ]; then
        log "vcgencmd backend: skipping display cmdline pin (full-KMS-only fix)"
    else
        pin_display_cmdline
    fi
}

set_display_overlay() {
    local cfg want
    cfg="$(find_boot_file config.txt)"
    if [ "$DISPLAY_BACKEND" = "vcgencmd" ]; then want="vc4-fkms-v3d"; else want="vc4-kms-v3d"; fi
    if [ -z "$cfg" ]; then
        warn "no config.txt found; ensure 'dtoverlay=$want' is set manually"
        return
    fi
    log "setting dtoverlay=$want in $cfg"
    [ -f "$cfg.pictureframe.bak" ] || run_cmd cp "$cfg" "$cfg.pictureframe.bak"
    local tmp; tmp="$(mktemp)"
    awk -v want="$want" -v backend="$DISPLAY_BACKEND" '
        BEGIN { seen_overlay=0; seen_gpu=0 }
        /^[[:space:]]*dtoverlay=vc4-(kms|fkms)-v3d/ {
            if ($0 ~ "dtoverlay=" want) { print "dtoverlay=" want; seen_overlay=1 }
            else { print "#" $0 }
            next
        }
        /^[[:space:]]*#?[[:space:]]*gpu_mem=/ {
            if (backend == "vcgencmd") { print "gpu_mem=128"; seen_gpu=1; next }
            print; next
        }
        { print }
        END {
            if (!seen_overlay) print "dtoverlay=" want
            if (backend == "vcgencmd" && !seen_gpu) print "gpu_mem=128"
        }
    ' "$cfg" > "$tmp"
    write_file "$cfg" < "$tmp"
    rm -f "$tmp"
}

# Forces an HDMI connector connected so a DPMS-off panel's HPD drop doesn't lose the output.
# DSI/DPI panels have no HPD, and pinning HDMI beside them adds a phantom output.
pin_display_cmdline() {
    local cmdline; cmdline="$(find_boot_file cmdline.txt)"
    if [ -z "$cmdline" ]; then
        warn "no cmdline.txt found; skipping display pin (screen power-off may be unreliable)"
        return
    fi
    local orig bak="" tok line=""
    orig="$(cat "$cmdline")"
    [ -f "$cmdline.pictureframe.bak" ] && bak=" $(cat "$cmdline.pictureframe.bak") "
    # Tokens missing from the pre-install backup were added by an earlier run.
    local -a toks
    read -ra toks <<< "$orig"
    for tok in "${toks[@]}"; do
        case "$tok" in
            video=*:e|drm_kms_helper.poll=0)
                if [ -n "$bak" ] && [[ "$bak" != *" $tok "* ]]; then continue; fi ;;
        esac
        line="${line:+$line }$tok"
    done
    case "$DISPLAY_CONN" in
        HDMI-A-*)
            case " $line " in
                *" video=$DISPLAY_CONN:"*|*" video=$DISPLAY_CONN "*) ;;
                *) line="$line video=$DISPLAY_CONN:e" ;;
            esac
            case " $line " in
                *" drm_kms_helper.poll="*) ;;
                *) line="$line drm_kms_helper.poll=0" ;;
            esac
            ;;
        *) log "$DISPLAY_CONN has no hotplug detect, not pinning it" ;;
    esac
    if [ "$line" != "$orig" ]; then
        [ -f "$cmdline.pictureframe.bak" ] || run_cmd cp "$cmdline" "$cmdline.pictureframe.bak"
        printf '%s\n' "$line" | write_file "$cmdline"
        log "updated display pin ($DISPLAY_CONN) in $cmdline, reboot required"
    else
        log "$cmdline already set for $DISPLAY_CONN"
    fi
}

gather_input() {
    [ "$NON_INTERACTIVE" -eq 1 ] && return
    if [ -z "$NEW_HOSTNAME" ]; then
        local unique name
        unique="$(unique_hostname)"
        prompt "Hostname, for http://<name>.local (blank = keep '$(uname -n)'${unique:+, u = $unique}): " name
        case "$name" in
            [uU]) NEW_HOSTNAME="$unique" ;;
            *)    NEW_HOSTNAME="$name" ;;
        esac
        case "$NEW_HOSTNAME" in
            *[!a-zA-Z0-9-]*|-*|*-) err "'$NEW_HOSTNAME' is not a valid hostname (letters, digits and dashes)" ;;
        esac
    fi
    if [ "$NO_AP" -eq 0 ] && [ -z "$(wifi_interface)" ]; then
        log "no WiFi here, skipping the WiFi-recovery access point"
        NO_AP=1
    fi
    if [ "$NO_AP" -eq 0 ] && [ "$AP_SSID_SET" -eq 0 ]; then
        local ans ssid_in
        prompt "Configure the WiFi-recovery access point? [y/N] " ans
        case "$ans" in
            [Yy]*)
                prompt "  AP SSID [$AP_SSID]: " ssid_in
                [ -n "${ssid_in:-}" ] && AP_SSID="$ssid_in"
                AP_SSID_SET=1
                prompt_secret "  AP password (recommended; blank = open network): " AP_PASSWORD
                [ -n "$AP_PASSWORD" ] && AP_PASSWORD_SET=1
                ;;
            *) NO_AP=1 ;;
        esac
    fi
    if [ "$APP_PASSWORD_SET" -eq 0 ]; then
        local p1 p2
        prompt_secret "Set an admin web-UI password (recommended; blank = no password): " p1
        if [ -n "$p1" ]; then
            prompt_secret "  confirm: " p2
            [ "$p1" = "$p2" ] || err "passwords did not match"
            APP_PASSWORD="$p1"; APP_PASSWORD_SET=1
        fi
    fi
    if [ "$UNATTENDED_UPGRADES_SET" -eq 0 ]; then
        local uu
        prompt "Enable automatic OS security updates (recommended)? [Y/n] " uu
        case "$uu" in [Nn]*) UNATTENDED_UPGRADES=0 ;; esac
    fi
}

seed_config() {
    local cfg="$INSTALL_DIR/config.toml" fresh=0
    [ -f "$cfg" ] || fresh=1

    if [ "$DRY_RUN" -eq 1 ]; then
        log "[dry-run] would seed $cfg (fresh=$fresh): display.backend=$DISPLAY_BACKEND display.output=$([ "$DISPLAY_OUTPUT_SET" -eq 1 ] && echo "$DISPLAY_CONN" || echo auto) wifi.ap_ssid=$AP_SSID app_password=$([ "$APP_PASSWORD_SET" -eq 1 ] && echo set || echo unchanged)"
        return
    fi

    if [ "$fresh" -eq 1 ]; then
        log "seeding new $cfg from config.example.toml"
        put_file 0600 "$cfg" < "$PAYLOAD_DIR/config.example.toml"
    else
        log "existing $cfg left intact; updating only explicitly-flagged fields"
    fi

    if [ "$fresh" -eq 1 ] || [ "$DISPLAY_BACKEND_SET" -eq 1 ]; then
        set_display_backend
    fi
    # Unset, the backend detects the output with the same rule each boot.
    if [ "$DISPLAY_OUTPUT_SET" -eq 1 ]; then
        set_toml_key "$cfg" display output "\"$DISPLAY_CONN\""
    fi
    if [ "$fresh" -eq 1 ] || [ "$AP_SSID_SET" -eq 1 ]; then
        set_toml_key "$cfg" wifi ap_ssid "\"$AP_SSID\""
    fi
    if [ "$fresh" -eq 1 ] || [ "$AP_PASSWORD_SET" -eq 1 ]; then
        set_toml_key "$cfg" wifi ap_password "\"$AP_PASSWORD\""
    fi
    if [ "$APP_PASSWORD_SET" -eq 1 ]; then
        local hash
        hash="$(printf '%s' "$APP_PASSWORD" | "$PAYLOAD_DIR/picture-frame" -hash-password)" \
            || err "failed to hash the admin password"
        set_toml_key "$cfg" auth password_hash "\"$hash\""
    fi
}

set_display_backend() {
    log "setting display.backend = $DISPLAY_BACKEND"
    [ "$DRY_RUN" -eq 1 ] || set_config_key display backend "\"$DISPLAY_BACKEND\""
}

configure_ap() {
    if ! ap_wanted; then
        log "AP fallback disabled"
        run_cmd nmcli connection delete hotspot 2>/dev/null || true
        return
    fi
    [ -n "$WLAN_IFACE" ] || [ "$DRY_RUN" -eq 1 ] || err "the access point needs WiFi, and this device has none; use --no-ap"
    log "creating hotspot AP profile (SSID: $AP_SSID)"
    run_cmd nmcli connection delete hotspot 2>/dev/null || true
    local sec=()
    # psk briefly in argv (root install window). pmf=1: brcmfmac AP can't do 802.11w.
    [ "$AP_PASSWORD_SET" -eq 1 ] && sec=(wifi-sec.key-mgmt wpa-psk wifi-sec.psk "$AP_PASSWORD" wifi-sec.pmf 1)
    # band bg: the Pi radio is 2.4GHz-only. "${sec[@]+...}" guards the empty array (set -u, bash <4.4).
    run_cmd nmcli connection add type wifi ifname "$WLAN_IFACE" con-name hotspot \
        autoconnect no wifi.mode ap wifi.ssid "$AP_SSID" wifi.band bg \
        ipv4.method shared ipv4.addresses 192.168.42.1/24 ipv6.method disabled "${sec[@]+"${sec[@]}"}"
    log "installing dnsmasq captive-portal config"
    run_cmd mkdir -p /etc/NetworkManager/dnsmasq-shared.d
    run_cmd install -m 0644 "$SRC_DIR/dnsmasq.d/captive-portal.conf" \
        /etc/NetworkManager/dnsmasq-shared.d/captive-portal.conf
}

enable_units() {
    # shellcheck disable=SC2046 # intentional word-splitting of the unit list
    run_cmd systemctl enable kiosk-backend $(display_units "$DISPLAY_BACKEND")
    [ "$DISPLAY_BACKEND" = "planes" ] || run_cmd systemctl enable seatd.service
}

switch_display() {
    [ "$DRY_RUN" -eq 1 ] || [ -f "$INSTALL_DIR/config.toml" ] \
        || err "no installed frame at $INSTALL_DIR (try --user or --install-dir)"
    prepare_payload
    require_plane_kiosk
    install_programs
    local boot_before boot_after missing="" tool
    case "$DISPLAY_BACKEND" in
        wlopm)    for tool in labwc wlopm cog seatd; do command -v "$tool" >/dev/null || missing=1; done ;;
        vcgencmd) for tool in cog seatd; do command -v "$tool" >/dev/null || missing=1; done ;;
    esac
    [ -z "$missing" ] || install_runtime_deps
    install_units
    install_labwc
    detect_display_connector
    boot_before="$(boot_settings)"
    configure_display
    boot_after="$(boot_settings)"
    set_display_backend
    run_cmd systemctl daemon-reload
    enable_units
    if [ "$boot_before" != "$boot_after" ]; then
        log "done; boot settings changed, reboot to apply: sudo reboot"
        suggest_migration
        return
    fi
    log "restarting services"
    # shellcheck disable=SC2046 # intentional word-splitting of the unit list
    run_cmd systemctl restart kiosk-backend $(display_units "$DISPLAY_BACKEND")
    log "done, now using $DISPLAY_BACKEND"
    suggest_migration
}

# The images_dir setting, or "" if unset. Settings from the web UI win.
configured_images_dir() {
    local file value
    for file in runtime-overrides.toml config.toml; do
        as_old_user test -f "$OLD_DIR/$file" || continue
        value="$(as_old_user cat "$OLD_DIR/$file" | awk '
            /^\[/ { in_section = ($0 == "[slideshow]"); next }
            in_section && !done && /^[[:space:]]*images_dir[[:space:]]*=/ {
                sub(/^[^=]*=[[:space:]]*/, "")
                quote = substr($0, 1, 1); rest = substr($0, 2)
                print substr(rest, 1, index(rest, quote) - 1); done = 1
            }')"
        [ -z "$value" ] || { printf '%s' "$value"; return 0; }
    done
}

# Photos outside the install dir stay where they are, so the new account has to get at them.
check_photo_access() {
    local root="$1" dir problem=""
    as_old_user test -d "$root" || err "the photo folder $root doesn't exist; is its drive connected?"
    for dir in "$root" "$root/immich" "$root/icloud"; do
        as_old_user test -d "$dir" || continue
        if ! as_user test -r "$dir" || ! as_user test -x "$dir"; then problem="$dir"; break; fi
        if as_old_user test -w "$dir" && ! as_user test -w "$dir"; then problem="$dir"; break; fi
        problem="$(as_user find "$dir" -maxdepth 1 -type f ! -readable -print -quit)"
        [ -z "$problem" ] || break
    done
    [ -n "$problem" ] || return 0
    ACCOUNT_CREATED=0 # keep it, to give it access
    err "the frame's new account $SERVICE_USER can't use $problem. Nothing was changed, except that the account now exists. Give it access to $root, including the folders above it, and run this again. On a Linux file system for example:
    sudo chgrp -R $SERVICE_USER '$root' && sudo chmod -R g+rwX '$root'"
}

check_free_space() {
    local parent need free
    parent="$(dirname "$INSTALL_DIR")"
    while [ ! -d "$parent" ]; do parent="$(dirname "$parent")"; done
    # shellcheck disable=SC2016 # expanded by the inner shell
    need="$(as_old_user sh -c 'cd "$1" && shift && du -sck -- "$@"' sh "$OLD_DIR" "$@" | awk 'END { print $1 }')"
    need=$((need + 100 * 1024)) # the programs, and some room
    free="$(df -k --output=avail "$parent" | awk 'END { print $1 }')"
    [ "$free" -ge "$need" ] \
        || err "not enough space on $parent for a copy of the settings and photos: needs $((need / 1024)) MB, has $((free / 1024)) MB"
}

check_can_migrate() {
    local unit
    [ -n "$(unit_setting User)" ] || err "no installed frame found"
    if [ "$OLD_USER" = "$SERVICE_USER" ]; then
        is_login_account "$OLD_USER" && err "the frame runs as $OLD_USER, which is a login account; pass --user with another name to create"
        log "nothing to do, the frame already has an account of its own: $OLD_USER"
        MIGRATE_USER=0
        exit 0
    fi
    ! is_login_account "$SERVICE_USER" || err "$SERVICE_USER is a login account; pass --user with another name to create"
    [ ! -e "$INSTALL_DIR" ] || err "$INSTALL_DIR already exists; move or remove it first"
    case "$(realpath -m -- "$INSTALL_DIR")/" in
        "$(realpath -m -- "$OLD_DIR")"/*) err "the new folder can't be inside the old one" ;;
    esac
    for unit in kiosk-backend $(display_units "$DISPLAY_BACKEND"); do
        if grep -qs '^User=' "$UNIT_DIR/$unit.service.d/"*.conf; then
            err "$UNIT_DIR/$unit.service.d sets User=; remove that first"
        fi
        if grep -qsF "$OLD_DIR" "$UNIT_DIR/$unit.service.d/"*.conf; then
            warn "$UNIT_DIR/$unit.service.d mentions $OLD_DIR; change that afterwards"
        fi
    done
    systemctl is-active --quiet kiosk-backend || err "the frame isn't running, so there'd be no telling whether the move worked; start it first: sudo systemctl start kiosk-backend"
    [ ! -e "$OLD_DIR/.updating" ] || err "the frame is just checking an update; try again in a few minutes"
}

# The display backend whose services are installed, whatever the settings say.
installed_display_backend() {
    local backend unit
    for backend in planes vcgencmd wlopm; do
        for unit in $(display_units "$backend"); do
            [ ! -f "$UNIT_DIR/$unit.service" ] || { printf '%s' "$backend"; return 0; }
        done
    done
}

back_up_system_files() {
    local file
    mkdir "$WORKDIR/backup"
    for file in "${SYSTEM_FILES[@]}"; do
        [ ! -f "$file" ] || cp -p "$file" "$WORKDIR/backup/"
    done
}

stop_frame() {
    # shellcheck disable=SC2046 # intentional word-splitting of the unit list
    systemctl stop kiosk-backend picture-frame-rollback $(display_units "$DISPLAY_BACKEND")
    rm -rf /run/picture-frame # belongs to the previous user; the services make it again
}

start_frame() {
    local result=0
    # shellcheck disable=SC2086 # intentional word-splitting of the unit list
    systemctl start $RUNNING_UNITS || result=1
    # A display service that was only retrying, such as without a screen, goes on doing that.
    # shellcheck disable=SC2046
    systemctl start --no-block $(display_units "$DISPLAY_BACKEND") || true
    return "$result"
}

# Puts back whatever a failed migration changed. The old folder was only read.
undo_migration() {
    set +e
    trap '' INT TERM HUP
    if [ "$FRAME_STOPPED" -eq 1 ]; then
        warn "the move didn't work out, going back to $OLD_DIR"
        stop_frame 2>/dev/null
        local file
        for file in "${SYSTEM_FILES[@]}"; do
            if [ -f "$WORKDIR/backup/${file##*/}" ]; then
                cp -p "$WORKDIR/backup/${file##*/}" "$file"
            else
                rm -f "$file"
            fi
        done
        systemctl daemon-reload
        # shellcheck disable=SC2086 # intentional word-splitting of the unit list
        systemctl reset-failed $RUNNING_UNITS 2>/dev/null
        start_frame && warn "the frame is running as before, as $OLD_USER"
    fi
    [ "$DIR_CREATED" -eq 0 ] || rm -rf "$INSTALL_DIR"
    [ "$ACCOUNT_CREATED" -eq 0 ] || userdel "$SERVICE_USER"
}

# Whether everything that ran before the move runs again, and stays up for a while.
frame_works() {
    local deadline=$((SECONDS + 120)) stable=0 unit
    while [ "$SECONDS" -lt "$deadline" ]; do
        sleep 1
        stable=$((stable + 1))
        curl -fs --max-time 5 -o /dev/null http://localhost:80/healthz || stable=0
        for unit in $RUNNING_UNITS; do
            systemctl is-active --quiet "$unit" || stable=0
        done
        [ "$stable" -lt 10 ] || return 0
    done
    # shellcheck disable=SC2086 # intentional word-splitting of the unit list
    systemctl --no-pager --lines=5 status $RUNNING_UNITS >&2 || true
    return 1
}

migrate_user() {
    DISPLAY_BACKEND="$(installed_display_backend)"
    [ -n "$DISPLAY_BACKEND" ] || err "no installed frame found"
    if [ "$DRY_RUN" -eq 1 ]; then
        log "[dry-run] would move the frame from $OLD_USER in $OLD_DIR to $SERVICE_USER in $INSTALL_DIR"
        MIGRATE_USER=0
        return
    fi
    check_can_migrate
    log "moving the frame from $OLD_USER in $OLD_DIR to $SERVICE_USER in $INSTALL_DIR"

    local unit file images old_images real old_real
    SYSTEM_FILES=()
    for unit in kiosk-backend picture-frame-rollback $(display_units "$DISPLAY_BACKEND"); do
        SYSTEM_FILES+=("$UNIT_DIR/$unit.service")
    done
    for file in $POLKIT_RULES; do SYSTEM_FILES+=("$POLKIT_DIR/$file.rules"); done
    for unit in kiosk-backend $(display_units "$DISPLAY_BACKEND"); do
        if systemctl is-active --quiet "$unit"; then
            RUNNING_UNITS="$RUNNING_UNITS $unit"
        else
            warn "$unit isn't running, so whether it works afterwards isn't checked"
        fi
    done

    local -a state=()
    for file in config.toml runtime-overrides.toml screen-state schedule-state .skip-auto; do
        if as_old_user test -f "$OLD_DIR/$file"; then state+=("$file"); fi
    done
    old_images="$(configured_images_dir)"
    old_images="${old_images:-images}"
    case "$old_images" in
        *[\"\'\\]*) err "can't handle the characters in images_dir: $old_images" ;;
        /*) images="$old_images" ;;
        *)  images="$OLD_DIR/$old_images" ;;
    esac
    real="$(as_old_user realpath -m -- "$images")"
    old_real="$(as_old_user realpath -m -- "$OLD_DIR")"

    create_service_user
    case "$real" in
        "$old_real") err "images_dir is the install folder itself; use a folder inside it" ;;
        "$old_real"/*)
            images="${real#"$old_real"/}"
            if as_old_user test -d "$real"; then state+=("$images"); fi
            ;;
        *)
            images="$real"
            check_photo_access "$real"
            log "the photos stay in $real"
            ;;
    esac
    check_free_space "${state[@]}"

    prepare_payload
    require_plane_kiosk
    [ -f "$PAYLOAD_DIR/picture-frame" ] || err "$PAYLOAD_DIR has no picture-frame program"
    [ -n "$WORKDIR" ] || WORKDIR="$(mktemp -d -p /var/tmp)"
    back_up_system_files
    install_programs

    log "stopping the frame and copying settings and photos"
    FRAME_STOPPED=1
    stop_frame
    # Read as the one user and written as the other, so that neither gets more than its due.
    as_old_user tar -C "$OLD_DIR" -cf - -- "${state[@]}" | as_user tar -C "$INSTALL_DIR" -xpf - --no-same-owner
    if [ "$images" != "$old_images" ]; then set_config_key slideshow images_dir "\"$images\""; fi
    sync -f "$INSTALL_DIR"

    install_polkit
    install_units
    install_labwc
    systemctl daemon-reload
    enable_units
    log "starting the frame, and checking that it stays up (up to two minutes)"
    start_frame || true
    frame_works || err "the frame didn't come up as $SERVICE_USER"

    MIGRATE_USER=0 # nothing to undo any more
    printf '\n'
    log "done, the frame now runs as $SERVICE_USER. Its settings and photos are in $INSTALL_DIR"
    log "$OLD_DIR was kept. It still has your settings, passwords and photos, so once you are happy with the frame, and have taken out anything else you keep there, remove it: sudo rm -rf $(printf '%q' "$OLD_DIR")"
}

boot_settings() {
    local file
    for file in config.txt cmdline.txt; do
        file="$(find_boot_file "$file")"
        [ -z "$file" ] || cat "$file"
    done
}

enable_and_finish() {
    log "enabling services"
    run_cmd systemctl daemon-reload
    enable_units
    printf '\n'
    log "done, reachable at ${HOSTNAME:-<device>}.local after reboot"
    if [ "$NON_INTERACTIVE" -eq 1 ] || [ "$DRY_RUN" -eq 1 ]; then
        log "reboot to apply: sudo reboot"
        suggest_migration
        return
    fi
    suggest_migration
    local ans; prompt "Reboot now? [y/N] " ans
    case "$ans" in [Yy]*) run_cmd reboot ;; *) log "reboot later with: sudo reboot" ;; esac
}

uninstall() {
    log "uninstalling picture-frame"
    local svc
    for svc in labwc kiosk-browser kiosk-browser-drm plane-kiosk kiosk-backend picture-frame-rollback; do
        remove_unit "$svc"
    done
    run_cmd systemctl daemon-reload
    run_cmd nmcli connection delete hotspot 2>/dev/null || true
    run_cmd rm -f /etc/NetworkManager/dnsmasq-shared.d/captive-portal.conf
    local rule f
    for rule in $POLKIT_RULES; do run_cmd rm -f "$POLKIT_DIR/$rule.rules"; done
    for f in /boot/firmware/cmdline.txt /boot/cmdline.txt /boot/firmware/config.txt /boot/config.txt; do
        if [ -f "$f.pictureframe.bak" ]; then
            run_cmd cp "$f.pictureframe.bak" "$f"
            run_cmd rm -f "$f.pictureframe.bak"
            log "restored $f"
        fi
    done
    log "left install dir, config, and images in place: $INSTALL_DIR (and their owner, the account $SERVICE_USER)"
    log "hostname not changed (set manually: sudo hostnamectl set-hostname <name>)"
}

main() {
    parse_args "$@"
    require_root
    resolve_user_and_dir
    if [ "$DO_UNINSTALL" -eq 1 ]; then uninstall; exit 0; fi
    if [ "$SWITCH_DISPLAY" -eq 1 ]; then switch_display; exit 0; fi
    if [ "$MIGRATE_USER" -eq 1 ]; then migrate_user; exit 0; fi
    require_tty
    detect_arch
    choose_display_backend
    gather_input
    log "installer: user=$SERVICE_USER dir=$INSTALL_DIR backend=$DISPLAY_BACKEND arch=$ARCH"

    apt_install minisign curl ca-certificates   # bootstrap-verify deps
    fetch_and_verify
    find_bundle
    SRC_DIR="${SRC_DIR:-$PAYLOAD_DIR/deploy}"
    require_plane_kiosk
    create_service_user
    install_programs

    install_runtime_deps
    enable_bluetooth
    check_networkmanager
    set_hostname
    install_polkit
    install_units
    install_labwc
    detect_display_connector
    configure_display
    seed_config
    configure_ap
    # Last: pulls in unattended-upgrades, whose apt-daily timer can otherwise
    # contend with the install's own apt work.
    configure_unattended_upgrades
    enable_and_finish
}

main "$@"
