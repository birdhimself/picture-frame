package adapter

import (
	"log/slog"
	"os"
	"path/filepath"
	"testing"
)

func TestPlanesReadsThePanelAndLeavesPowerToTheKiosk(t *testing.T) {
	dir := t.TempDir()
	dpms := filepath.Join(dir, "card1-HDMI-A-1", "dpms")
	if err := os.MkdirAll(filepath.Dir(dpms), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(dpms, []byte("Off\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	p := NewPlanes("HDMI-A-1", slog.New(slog.DiscardHandler))
	p.panel.sysfsBase = dir

	if err := p.On(t.Context()); err != nil {
		t.Fatalf("On: %v", err)
	}
	// Still off until the kiosk acts on the event.
	if on, err := p.State(t.Context()); err != nil || on {
		t.Errorf("State = %v, %v; want off", on, err)
	}
	if err := os.WriteFile(dpms, []byte("On\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if on, err := p.State(t.Context()); err != nil || !on {
		t.Errorf("State = %v, %v; want on", on, err)
	}
}
