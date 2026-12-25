#!/usr/bin/env bash
# Fetch, verify, and provision the picture-frame on a Raspberry Pi. See --help.
set -euo pipefail

REPO="birdhimself/picture-frame"
# Trust anchor; must match deploy/minisign.pub and the updater's embedded key.
MINISIGN_PUBKEY="RWTcX4PUE0prKzxRvYDayxtzeT6E7UoPgw2AtBDQvH4e3lM5dDHLfim6"
# Records which release's payload sits in INSTALL_DIR (binary + deploy/ templates).
PAYLOAD_MARKER=".release"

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
SRC_DIR=""
APT_UPDATED=0
RELEASE_TAG=""
RELEASE_JSON=""
TARBALL=""
WORKDIR=""

log()  { printf '==> %s\n' "$*"; }
warn() { printf 'WARN: %s\n' "$*" >&2; }
err()  { printf 'ERROR: %s\n' "$*" >&2; exit 1; }

# return 0 so an empty WORKDIR (dry-run) doesn't make the trap's status exit 1.
cleanup() { [ -n "${WORKDIR:-}" ] && rm -rf "$WORKDIR"; return 0; }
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

# apt-get update runs once per invocation.
apt_install() {
    if [ "$APT_UPDATED" -eq 0 ]; then
        run_cmd apt-get update
        APT_UPDATED=1
    fi
    run_cmd apt-get install -y "$@"
}

remove_unit() {
    local name="$1" path="/etc/systemd/system/$1.service"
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
    pf_val="$value" awk -v section="$section" -v key="$key" '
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
    ' "$file" > "$tmp"
    write_file "$file" < "$tmp"
    rm -f "$tmp"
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
  --install-dir <path>        Install location (default: ~<user>/picture-frame).
  --user <name>               Service user (default: the invoking sudo user).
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

resolve_user_and_dir() {
    [ -n "$SERVICE_USER" ] || SERVICE_USER="${SUDO_USER:-$(id -un)}"
    if [ -z "$INSTALL_DIR" ]; then
        local home
        home="$(getent passwd "$SERVICE_USER" | cut -d: -f6)"
        INSTALL_DIR="${home:-/home/$SERVICE_USER}/picture-frame"
    fi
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
    WORKDIR="$(mktemp -d)"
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
    log "installing to $INSTALL_DIR"
    run_cmd mkdir -p "$INSTALL_DIR"
    # Unwrapped: unreachable under --dry-run (fetch_and_verify returns early).
    tar -xzf "$WORKDIR/$TARBALL" -C "$INSTALL_DIR"
    printf '%s\n' "$RELEASE_TAG" > "$INSTALL_DIR/$PAYLOAD_MARKER"
    run_cmd chown -R "$SERVICE_USER:$SERVICE_USER" "$INSTALL_DIR"
}

# Marker, not binary version: the self-updater swaps the binary without refreshing deploy/,
# whose templates this script then reads.
payload_is_current() {
    [ -x "$INSTALL_DIR/picture-frame" ] || return 1
    [ "$(cat "$INSTALL_DIR/$PAYLOAD_MARKER" 2>/dev/null || true)" = "$RELEASE_TAG" ]
}

fetch_and_verify() {
    if [ "$DRY_RUN" -eq 1 ]; then
        log "[dry-run] would resolve/download/verify/extract release '$VERSION' for $ARCH"
        return
    fi
    resolve_release
    if payload_is_current; then
        log "$RELEASE_TAG already extracted at $INSTALL_DIR, skipping download"
        return
    fi
    download_release
    verify_release
    extract_release
}

# deploy/ templates: beside this script when run as a file, else the extracted tree.
determine_src_dir() {
    local self="${BASH_SOURCE[0]:-}"
    if [ -n "$self" ] && [ -f "$self" ]; then
        local d; d="$(cd "$(dirname "$self")" && pwd)"
        if [ -d "$d/systemd" ]; then SRC_DIR="$d"; return; fi
    fi
    SRC_DIR="$INSTALL_DIR/deploy"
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
    local rule dst
    for rule in 50-pictureframe-networkmanager 50-pictureframe-power; do
        dst="/etc/polkit-1/rules.d/$rule.rules"
        sed "s/@@USER@@/$SERVICE_USER/g" "$SRC_DIR/polkit/$rule.rules" | write_file "$dst"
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
    [ "$DRY_RUN" -eq 1 ] || [ -x "$INSTALL_DIR/plane-kiosk" ] \
        || err "$INSTALL_DIR/plane-kiosk is missing. Releases have it for 32-bit systems only; use --display-backend wlopm."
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
        dst="/etc/systemd/system/${svc}.service"
        sed -e "s|@@USER@@|$SERVICE_USER|g" -e "s|@@INSTALL_DIR@@|$INSTALL_DIR|g" "$src" | write_file "$dst"
        run_cmd chmod 644 "$dst"
    done
    if [ "$DISPLAY_BACKEND" = "wlopm" ]; then
        log "installing kiosk launch script"
        run_cmd install -m 0755 "$SRC_DIR/kiosk-browser-launch.sh" "$INSTALL_DIR/kiosk-browser-launch.sh"
    fi
}

install_labwc() {
    [ "$DISPLAY_BACKEND" = "wlopm" ] || return 0
    log "installing labwc config"
    run_cmd mkdir -p "$INSTALL_DIR/labwc"
    if [ -d "$SRC_DIR/labwc" ]; then
        run_cmd cp -r "$SRC_DIR/labwc/." "$INSTALL_DIR/labwc/"
        run_cmd chown -R "$SERVICE_USER:$SERVICE_USER" "$INSTALL_DIR/labwc"
    fi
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
        run_cmd cp "$INSTALL_DIR/config.example.toml" "$cfg"
        run_cmd chown "$SERVICE_USER:$SERVICE_USER" "$cfg"
        run_cmd chmod 600 "$cfg"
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
        hash="$(printf '%s' "$APP_PASSWORD" | "$INSTALL_DIR/picture-frame" -hash-password)" \
            || err "failed to hash the admin password"
        set_toml_key "$cfg" auth password_hash "\"$hash\""
    fi
}

# Settings saved from the web UI are in the overrides file, which wins.
set_display_backend() {
    local file
    for file in "$INSTALL_DIR/config.toml" "$INSTALL_DIR/runtime-overrides.toml"; do
        if [ "$file" = "$INSTALL_DIR/config.toml" ] || grep -q '^\[display\]' "$file" 2>/dev/null; then
            log "setting display.backend = $DISPLAY_BACKEND in $file"
            [ "$DRY_RUN" -eq 1 ] || set_toml_key "$file" display backend "\"$DISPLAY_BACKEND\""
        fi
    done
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

# Installs the programs that come with this script, as in dist/pi-bundle.
install_bundled_programs() {
    local program
    for program in picture-frame plane-kiosk; do
        [ -f "$SRC_DIR/../$program" ] || continue
        [ "$SRC_DIR/../$program" -ef "$INSTALL_DIR/$program" ] && continue
        log "installing $program"
        # Replaced, not overwritten: a running program's file can't be written to.
        run_cmd install -o "$SERVICE_USER" -g "$SERVICE_USER" -m 0755 "$SRC_DIR/../$program" "$INSTALL_DIR/$program.new"
        run_cmd mv -f "$INSTALL_DIR/$program.new" "$INSTALL_DIR/$program"
    done
}

switch_display() {
    [ "$DRY_RUN" -eq 1 ] || [ -f "$INSTALL_DIR/config.toml" ] \
        || err "no installed frame at $INSTALL_DIR (try --user or --install-dir)"
    determine_src_dir
    install_bundled_programs
    require_plane_kiosk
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
        return
    fi
    log "restarting services"
    # shellcheck disable=SC2046 # intentional word-splitting of the unit list
    run_cmd systemctl restart kiosk-backend $(display_units "$DISPLAY_BACKEND")
    log "done, now using $DISPLAY_BACKEND"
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
        return
    fi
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
    run_cmd rm -f /etc/polkit-1/rules.d/50-pictureframe-networkmanager.rules
    run_cmd rm -f /etc/polkit-1/rules.d/50-pictureframe-power.rules
    local f
    for f in /boot/firmware/cmdline.txt /boot/cmdline.txt /boot/firmware/config.txt /boot/config.txt; do
        if [ -f "$f.pictureframe.bak" ]; then
            run_cmd cp "$f.pictureframe.bak" "$f"
            run_cmd rm -f "$f.pictureframe.bak"
            log "restored $f"
        fi
    done
    log "left install dir, config, and images in place: $INSTALL_DIR"
    log "hostname not changed (set manually: sudo hostnamectl set-hostname <name>)"
}

main() {
    parse_args "$@"
    require_root
    resolve_user_and_dir
    if [ "$DO_UNINSTALL" -eq 1 ]; then uninstall; exit 0; fi
    if [ "$SWITCH_DISPLAY" -eq 1 ]; then switch_display; exit 0; fi
    require_tty
    detect_arch
    choose_display_backend
    gather_input
    log "installer: user=$SERVICE_USER dir=$INSTALL_DIR backend=$DISPLAY_BACKEND arch=$ARCH"

    apt_install minisign curl ca-certificates   # bootstrap-verify deps
    fetch_and_verify
    determine_src_dir
    require_plane_kiosk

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
