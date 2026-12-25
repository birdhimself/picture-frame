package adapter

import (
	"context"
	"log/slog"
)

// Planes implements display.Controller for plane-kiosk, which owns the display
// hardware and powers the panel itself, following the bus's screen events. So
// there is nothing to do on a change; reads use sysfs, as Wlopm's do.
type Planes struct {
	panel *Wlopm
}

func NewPlanes(output string, log *slog.Logger) *Planes {
	return &Planes{panel: NewWlopm(output, log)}
}

func (p *Planes) On(context.Context) error  { return nil }
func (p *Planes) Off(context.Context) error { return nil }

func (p *Planes) State(ctx context.Context) (bool, error) { return p.panel.State(ctx) }
