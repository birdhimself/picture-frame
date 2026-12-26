# About this fork

The `bird` branch adds iCloud shared albums and `plane-kiosk`, a display without a browser for the
Pi 1 and Zero W, to [MateEke/picture-frame](https://github.com/MateEke/picture-frame). It has its own
releases, signed with its own key, and frames installed from it update themselves from it.

```sh
curl -fsSL https://github.com/birdhimself/picture-frame/releases/latest/download/install.sh | sudo bash
```

Frames installed before v1.5.2-bird.3 run as a login account. To move one to an account of its own:

```sh
curl -fsSL https://github.com/birdhimself/picture-frame/releases/latest/download/install.sh | sudo bash -s -- --migrate-user
```

## Releasing

Versions name the upstream version they are based on: `v1.5.2-bird.1` is the first release on top of
upstream 1.5.2, `v1.5.2-bird.2` the next. After merging upstream 1.6.0 comes `v1.6.0-bird.1`.

```sh
git switch bird
git tag v1.5.2-bird.2 && git push origin bird v1.5.2-bird.2
```

GitHub runs all checks, then builds, signs and publishes the release. Frames install it the next
night. An update that crosses a major version, such as 1.x to 2.x, has to be confirmed in the web
interface.

## Taking over upstream changes

```sh
git remote add upstream https://github.com/MateEke/picture-frame.git   # once
git fetch upstream --tags
git switch bird && git merge v1.6.0
```

Conflicts are likely in the files that make this fork a fork; keep our side of the signing key
(`deploy/minisign.pub`, `internal/updater/minisign.pub` and `MINISIGN_PUBKEY` in `deploy/install.sh`)
and of `REPO` in `deploy/install.sh`.

## The signing key

The private key is the repository secret `MINISIGN_SECRET_KEY`. GitHub never shows a secret again, so
keep a copy somewhere safe. If it is lost, make a new one with `minisign -G -E -W`; installed frames
then need the installer once more, because they only trust the old key.
