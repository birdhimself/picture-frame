# Plane kiosk (prototype)

Shows what the browser shows at `/kiosk`, without a browser, compositor or GPU: photos, fades,
side-by-side pairs, clock, weather and sensor readings.

The display hardware of a Raspberry Pi can blend several pictures ("planes") on their way to the
screen. This program gives it three: two photos and the overlay. A fade only changes one photo's
opacity for every frame, which costs next to nothing even on a Pi 1. Photos are decoded, and text is
drawn, on the processor, once.

It follows the backend's `/events` stream and needs no changes to the backend. To drop the
experiment, delete this directory.

## Build for a Pi 1 or Zero W (ARMv6)

```sh
podman build -t pf-armv6 .
podman run --rm --userns=keep-id -v "$PWD:/work:z" pf-armv6 \
    cargo build --release --target arm-unknown-linux-gnueabihf
```

## Try it on a frame

Copy `target/arm-unknown-linux-gnueabihf/release/plane-kiosk` and `try-on-pi.sh` into one directory
on the Pi, and run `sudo ./try-on-pi.sh`. It measures the browser, then this program, and brings the
browser back at the end.

## Develop on a desktop

`--preview` writes what would be on screen to a file:

```sh
cargo run -- --server localhost:8080 --preview 1920x1080 screen.png
```

## Known gaps

- No screen rotation and no touch. The backend's own screen control goes through labwc, which this
  replaces; the program does follow the backend's screen on/off events.
- Text needs a character in the bundled font, which covers Latin scripts only.
- Colour profiles and EXIF rotation in photos are ignored.
- The first connected screen is used, in its preferred mode.

## Licences

The font (SIL OFL 1.1) and the weather icons ([Meteocons](https://github.com/basmilius/meteocons),
MIT) keep their own licences.
