# Plane kiosk (prototype)

Shows what the browser shows at `/kiosk`, without a browser, compositor or GPU: photos, fades,
side-by-side pairs, clock, weather and sensor readings.

The display hardware of a Raspberry Pi can blend several pictures ("planes") on their way to the
screen. This program gives it three: two photos and the overlay. A fade only changes one photo's
opacity for every frame, which costs next to nothing even on a Pi 1. Photos are decoded, and text is
drawn, on the processor, once.

It follows the backend's `/events` stream, and powers the panel according to its screen events. The
backend's side of that is the `planes` display backend.

## Build for a Pi 1 or Zero W (ARMv6)

`make plane-kiosk` in the repository's root builds `dist/plane-kiosk/plane-kiosk`; it needs Podman.
`make pi-bundle` builds everything a frame needs into `dist/pi-bundle`.

## Use it on a frame

Copy `dist/pi-bundle` to a frame that is already installed, and switch:

```sh
sudo bash pi-bundle/deploy/install.sh --switch-display planes   # or wlopm, to go back
```

`try-on-pi.sh`, next to the program, only compares it with the browser for a minute.

## Develop on a desktop

`--preview` writes what would be on screen to a file:

```sh
cargo run -- --server localhost:8080 --preview 1920x1080 screen.png
```

## Known gaps

- No screen rotation and no touch.
- Releases don't include it, and the self-updater doesn't update it.
- Text needs a character in the bundled font, which covers Latin scripts only.
- Colour profiles and EXIF rotation in photos are ignored.
- The screen always runs in its preferred mode.

## Licences

The font (SIL OFL 1.1) and the weather icons ([Meteocons](https://github.com/basmilius/meteocons),
MIT) keep their own licences.
