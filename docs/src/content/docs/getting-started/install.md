---
title: Install
description: Install and provision the frame on a Raspberry Pi with a single command.
---

One command installs the frame on a fresh Raspberry Pi and provisions the whole device. Make
sure your Pi meets the [requirements](/getting-started/overview/) first. In short: Raspberry Pi OS Trixie
**Lite**, on the network, reachable over SSH.

## Run the installer

On the Pi (over SSH or at the console):

```sh
curl -fsSL https://github.com/MateEke/picture-frame/releases/latest/download/install.sh | sudo bash
```

That's the whole thing. The installer:

- detects the CPU architecture and downloads the matching release, verifying it with a
  [minisign](https://jedisct1.github.io/minisign/) signature and a SHA-256 checksum
- installs the system packages and sets up the kiosk: the compositor, the browser, the
  background service, the hostname, and the display output
- creates an account for the frame to run as, `pictureframe`, without a login or `sudo` rights
- seeds a `config.toml` with sensible defaults
- optionally configures a Wi-Fi recovery hotspot and an admin password

It's safe to re-run: it re-applies the system setup but never overwrites an existing
`config.toml`. A re-run also brings the installed release up to date, so the system setup it
applies always matches the version it just installed.

## Frames installed by an older version

Older versions ran the frame as your own login account, from `~/picture-frame`. That keeps working,
but if someone ever broke into the frame's web server, they could get at everything your account
can, often including `sudo`. To move such a frame to an account of its own, run the installer
once more, with this at the end instead of `| sudo bash`:

```sh
| sudo bash -s -- --migrate-user
```

It copies the settings and photos to `/var/lib/picture-frame`, changes the services over, and checks
that the frame comes up. If it doesn't, everything is put back as it was. The screen is off
meanwhile, for a minute or so, longer with many photos. Wi-Fi, hostname and password stay the same.

- Your old folder is kept. It still has your photos and saved passwords, so delete it once you are
  happy with the frame. The installer shows the command.
- If `images_dir` points to a folder elsewhere, such as a USB drive, the photos stay there. The
  installer stops before changing anything if the new account can't use them, and says what to do.
- Scripts of your own that use `~/picture-frame` need the new path, and `sudo`.

## What it asks

Unless you pass everything as flags, the installer prompts for three things. Each has a safe
default, so you can press Enter through all of them.

1. **A Wi-Fi recovery hotspot.** If you enable it, the frame raises its own access point when it
   can't reach your network, so you can reconnect it from your phone if you move it or change
   your Wi-Fi, without digging out a keyboard. You choose the network name and an optional
   password.
2. **An admin password.** Protects the web interface. Leave it blank to run unprotected on your
   home network, or set one and you'll sign in on first visit. You can change this any time from
   the admin interface.
3. **Automatic OS security updates.** On by default. It enables Debian's security updates only,
   and never reboots on its own.

When it finishes, it offers to reboot. It changes display boot settings, which need a reboot:

```sh
sudo reboot
```

## First look

After the reboot, the frame starts on its own. It has no photos yet, so the screen shows just
the clock and date until you add some.

To add photos and finish setting up, open the admin interface. Browse to your Pi's hostname
from any device on the network. The installer sets a unique hostname derived from the Pi's
Wi-Fi MAC, shown at the end of the install:

```
http://pictureframe-XXXX.local
```

If you set an admin password, you'll be asked to sign in:

![The sign-in screen for the admin interface](../../../assets/screenshots/login.png)

From there you can add photos, configure sensors, connect Home Assistant, and adjust how the
frame looks. The [User Manual](/manual/dashboard/) walks through each part, and the
[configuration basics](/getting-started/configuration/) cover where settings live and how they're applied.

:::note[Can't reach the `.local` address?]
`.local` discovery (mDNS) works on most networks but not all. If the hostname doesn't resolve,
use the Pi's IP address instead. Your router's device list will show it, or run `hostname -I`
on the Pi.
:::

## Options

The installer takes flags for unattended or customized setups. A few of the common ones:

| Flag                                               | Purpose                                                                                                                                                     |
| -------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `--display-backend wlopm\|vcgencmd`                | Screen-power backend. `wlopm` (default) is recommended, but `vcgencmd` is a lighter legacy fallback. See [Slideshow & display](/manual/slideshow-display/). |
| `--switch-display <name>`                          | On an installed frame, change only the display backend.                                                                                                     |
| `--ssid <name>` / `--ap-password <pw>` / `--no-ap` | Configure or disable the Wi-Fi recovery hotspot.                                                                                                            |
| `--app-password <pw>`                              | Set the admin password non-interactively.                                                                                                                   |
| `--migrate-user`                                   | Only move a frame from your login account to an account of its own.                                                                                         |
| `--no-unattended-upgrades`                         | Skip enabling automatic OS security updates.                                                                                                                |
| `--version <tag>`                                  | Install a specific release instead of the latest.                                                                                                           |
| `--non-interactive`, `--yes`                       | Never prompt. Use flags and defaults only.                                                                                                                  |
| `--dry-run`                                        | Print every action without making changes.                                                                                                                  |
| `--uninstall`                                      | Reverse an install, leaving `config.toml` and photos in place.                                                                                              |

A fully unattended install looks like:

```sh
curl -fsSL https://github.com/MateEke/picture-frame/releases/latest/download/install.sh \
  | sudo bash -s -- --yes --app-password 'choose-something' --ssid 'Frame-Setup'
```

Run `install.sh --help` for the complete list.
