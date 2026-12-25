package updater

import (
	"archive/tar"
	"compress/gzip"
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"

	"github.com/MateEke/picture-frame/internal/redact"
)

// Downloader fetches a URL to a local file.
type Downloader interface {
	Download(ctx context.Context, url, dest string) error
}

// PreflightRunner runs `<binPath> --health-check` to prove a downloaded binary runs here
// before the swap.
type PreflightRunner interface {
	Check(binPath string) error
}

const maxBinaryBytes int64 = 64 << 20 // extraction cap; the binary is ~15MB

// applyTarget runs the full update: download, verify, pre-flight, swap, restart. On
// success the process re-execs into the new binary and never returns here; on any
// failure the running binary is left untouched and a UI-safe reason is recorded.
func (u *Updater) applyTarget(ctx context.Context, t *target) {
	if err := u.doApply(ctx, t); err != nil {
		u.log.Warn("updater: apply failed", "version", t.version, "err", err)
		u.setLastResult("failed: " + redact.Path(err.Error()))
	}
	u.setPhase(PhaseIdle)
}

func (u *Updater) doApply(ctx context.Context, t *target) error {
	// Work + staging live under installDir so the final rename is same-filesystem (atomic).
	work, err := os.MkdirTemp(u.installDir, ".update-*")
	if err != nil {
		return fmt.Errorf("temp dir: %w", err)
	}
	defer os.RemoveAll(work)

	u.setPhase(PhaseDownloading)
	// Name the tarball after its asset so Verify's basename lookup matches checksums.txt.
	tarball := filepath.Join(work, assetName(t.version, u.platform))
	checksums := filepath.Join(work, checksumsAsset)
	sig := filepath.Join(work, sigAsset)
	for _, d := range []struct{ url, dest string }{
		{t.url, tarball}, {t.checksumsURL, checksums}, {t.sigURL, sig},
	} {
		if err := u.downloader.Download(ctx, d.url, d.dest); err != nil {
			return fmt.Errorf("download: %w", err)
		}
	}

	u.setPhase(PhaseVerifying)
	if err := Verify(tarball, checksums, sig, u.pubKey); err != nil {
		return fmt.Errorf("verify: %w", err)
	}

	u.setPhase(PhaseApplying)
	programs, err := u.stage(tarball, work)
	if err != nil {
		return err
	}
	for _, p := range programs {
		if err := p.backUp(); err != nil {
			return fmt.Errorf("backup: %w", err)
		}
	}
	if err := writeMarker(u.installDir, t.version); err != nil {
		_ = commitUpdate(u.installDir)
		return fmt.Errorf("marker: %w", err)
	}
	for i, p := range programs {
		if err := os.Rename(p.staged, p.live); err != nil {
			for _, swapped := range programs[:i] {
				swapped.restore()
			}
			// Disarm (.bak + marker) so a later unrelated crash can't roll back the unchanged binary.
			_ = commitUpdate(u.installDir)
			return fmt.Errorf("swap: %w", err)
		}
	}
	u.log.Info("updater: applied; restarting into new version", "version", t.version)
	return u.restart() // re-exec into the new binary; the kiosk reloads on the version change
}

func (u *Updater) setLastResult(msg string) {
	u.mu.Lock()
	u.status.LastResult = msg
	u.status.LastResultSeq++
	u.mu.Unlock()
}

// program is one executable being replaced.
type program struct{ staged, live, bak string }

// stage extracts the release's programs into work and checks that they run here.
// The main binary comes last, so that it's the last to be swapped. plane-kiosk
// notices the new version once the backend is back, and restarts into its own.
func (u *Updater) stage(tarball, work string) ([]program, error) {
	var programs []program
	for _, p := range []struct{ name, bak string }{{kioskName, kioskBakName}, {binaryName, bakName}} {
		staged := filepath.Join(work, p.name)
		err := extractFile(tarball, p.name, staged)
		if errors.Is(err, errNotInArchive) && p.name == kioskName {
			continue // not built for this platform
		}
		if err != nil {
			return nil, fmt.Errorf("extract: %w", err)
		}
		if err := os.Chmod(staged, 0o755); err != nil {
			return nil, fmt.Errorf("chmod: %w", err)
		}
		if err := u.preflight.Check(staged); err != nil {
			return nil, fmt.Errorf("preflight %s: %w", p.name, err)
		}
		programs = append(programs, program{
			staged: staged, live: filepath.Join(u.installDir, p.name), bak: filepath.Join(u.installDir, p.bak),
		})
	}
	return programs, nil
}

func (p program) backUp() error {
	err := copyFile(p.live, p.bak)
	if errors.Is(err, os.ErrNotExist) && filepath.Base(p.live) == kioskName {
		return nil // new in this release
	}
	return err
}

func (p program) restore() {
	if err := os.Rename(p.bak, p.live); errors.Is(err, os.ErrNotExist) {
		_ = os.Remove(p.live)
	}
}

var errNotInArchive = errors.New("not found in archive")

// extractFile writes the file called name from a .tar.gz to dest.
func extractFile(tarball, name, dest string) error {
	f, err := os.Open(tarball)
	if err != nil {
		return err
	}
	defer f.Close()
	gz, err := gzip.NewReader(f)
	if err != nil {
		return err
	}
	defer gz.Close()
	tr := tar.NewReader(gz)
	for {
		hdr, err := tr.Next()
		if errors.Is(err, io.EOF) {
			return fmt.Errorf("%q %w", name, errNotInArchive)
		}
		if err != nil {
			return err
		}
		if hdr.Typeflag != tar.TypeReg || filepath.Base(hdr.Name) != name {
			continue
		}
		out, err := os.OpenFile(dest, os.O_CREATE|os.O_TRUNC|os.O_WRONLY, 0o755)
		if err != nil {
			return err
		}
		if _, err := io.Copy(out, io.LimitReader(tr, maxBinaryBytes)); err != nil {
			out.Close()
			return err
		}
		return out.Close()
	}
}
