// Package icloud implements library.RemoteAlbum against a public iCloud shared
// album. Apple documents no API for these, so this speaks the CloudKit web
// protocol the photos.icloud.com viewer uses, which may change without notice.
package icloud

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"hash/fnv"
	"io"
	"log/slog"
	"net/http"
	"net/url"
	"strings"
	"time"

	"github.com/MateEke/picture-frame/internal/library"
	"github.com/MateEke/picture-frame/internal/redact"
)

const (
	// A Pi Zero still busy booting can need well over Go's default 10s for a TLS
	// handshake, so allow more and leave the request itself time on top.
	handshakeTimeout = 30 * time.Second
	requestTimeout   = time.Minute

	databasePath = "/database/1/com.apple.photos.cloud/production"
	resolveURL   = "https://ckdatabasews.icloud.com" + databasePath + "/public/records/resolve"
	queryPath    = databasePath + "/shared/records/query"
	photoIndex   = "CPLAssetAndMasterByAssetDateWithoutHiddenOrDeleted"

	// Counts records, and each photo is two: a CPLAsset and its CPLMaster.
	pageSize = 200
	// Stops a server that never ends its paging from looping us forever.
	maxPages = 500
	// Apple signs download links for 15 minutes, less than a first sync of a
	// large album can take. Refresh them with some margin.
	linkLifetime = 10 * time.Minute
)

// Client lists and downloads a public shared album; it needs no Apple account.
// Fields are mutated only from the syncer goroutine.
type Client struct {
	guid string
	http *http.Client
	log  *slog.Logger

	links    map[string]string // asset ID → signed download URL
	linkedAt time.Time
}

// Config configures the client.
type Config struct {
	AlbumGUID string       // see config.ICloudLibraryConfig.AlbumGUID
	HTTP      *http.Client // optional override (defaults to one patient enough for a Pi Zero)
	Logger    *slog.Logger // optional; defaults to a discard logger
}

func New(cfg Config) *Client {
	c := &Client{guid: cfg.AlbumGUID, http: cfg.HTTP, log: cfg.Logger}
	if c.http == nil {
		c.http = defaultHTTPClient()
	}
	if c.log == nil {
		c.log = slog.New(slog.DiscardHandler)
	}
	return c
}

func defaultHTTPClient() *http.Client {
	client := &http.Client{Timeout: requestTimeout}
	if base, ok := http.DefaultTransport.(*http.Transport); ok {
		transport := base.Clone()
		transport.TLSHandshakeTimeout = handshakeTimeout
		client.Transport = transport
	}
	return client
}

// List returns the album's photos, skipping videos.
func (c *Client) List(ctx context.Context) ([]library.Asset, error) {
	s, err := c.resolve(ctx)
	if err != nil {
		return nil, err
	}
	linkedAt := time.Now()
	records, err := c.queryAll(ctx, s)
	if err != nil {
		return nil, err
	}
	photos, skipped := joinPhotos(records)
	if len(photos) == 0 && skipped > 0 {
		// Reporting an empty album here would wipe the local copy.
		return nil, errors.New("icloud: album has photos, but none in a usable format")
	}
	if skipped > 0 {
		c.log.Warn("icloud: photos without a usable image skipped", "count", skipped)
	}
	assets := make([]library.Asset, 0, len(photos))
	links := make(map[string]string, len(photos))
	for _, p := range photos {
		assets = append(assets, p.asset)
		links[p.asset.ID] = p.link
	}
	c.links, c.linkedAt = links, linkedAt
	c.log.Debug("icloud: listed album", "assets", len(assets))
	return assets, nil
}

// Fetch returns the JPEG stream for assetID.
func (c *Client) Fetch(ctx context.Context, assetID string) (io.ReadCloser, error) {
	if time.Since(c.linkedAt) > linkLifetime {
		if _, err := c.List(ctx); err != nil {
			return nil, fmt.Errorf("icloud: refresh links: %w", err)
		}
	}
	link, ok := c.links[assetID]
	if !ok {
		return nil, fmt.Errorf("icloud: %s is not in the album", assetID)
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, link, nil)
	if err != nil {
		return nil, fmt.Errorf("icloud: fetch %s: %w", assetID, redact.URL(err))
	}
	body, err := c.do(req)
	if err != nil {
		return nil, fmt.Errorf("icloud: fetch %s: %w", assetID, err)
	}
	return body, nil
}

// share is a resolved album: where its records live and the token to read them.
type share struct {
	zoneID    json.RawMessage
	partition string
	token     string
}

func (c *Client) resolve(ctx context.Context) (share, error) {
	type guid struct {
		Value string `json:"value"`
	}
	body := struct {
		ShortGUIDs []guid `json:"shortGUIDs"`
	}{[]guid{{c.guid}}}
	var resp struct {
		Results []struct {
			ErrorCode string          `json:"serverErrorCode"`
			ZoneID    json.RawMessage `json:"zoneID"`
			Access    struct {
				Token     string `json:"token"`
				Partition string `json:"databasePartition"`
			} `json:"anonymousPublicAccess"`
		} `json:"results"`
	}
	if err := c.postJSON(ctx, resolveURL, body, &resp); err != nil {
		return share{}, fmt.Errorf("icloud: open album: %w", err)
	}
	if len(resp.Results) == 0 {
		return share{}, errors.New("icloud: open album: empty response")
	}
	r := resp.Results[0]
	switch {
	case r.ErrorCode == "NOT_FOUND":
		return share{}, errors.New("icloud: album not found; check that the link is still shared")
	case r.ErrorCode != "":
		return share{}, fmt.Errorf("icloud: open album: %s", r.ErrorCode)
	case r.Access.Token == "" || r.Access.Partition == "":
		return share{}, errors.New("icloud: album is not public; allow anyone with the link to view it")
	}
	return share{zoneID: r.ZoneID, partition: r.Access.Partition, token: r.Access.Token}, nil
}

type filter struct {
	FieldName  string     `json:"fieldName"`
	Comparator string     `json:"comparator"`
	FieldValue fieldValue `json:"fieldValue"`
}

type fieldValue struct {
	Value any    `json:"value"`
	Type  string `json:"type"`
}

type query struct {
	RecordType string   `json:"recordType"`
	FilterBy   []filter `json:"filterBy"`
}

type queryRequest struct {
	Query        query           `json:"query"`
	ZoneID       json.RawMessage `json:"zoneID"`
	ResultsLimit int             `json:"resultsLimit"`
	DesiredKeys  []string        `json:"desiredKeys"`
	Continuation string          `json:"continuationMarker,omitempty"`
}

func (c *Client) queryAll(ctx context.Context, s share) ([]record, error) {
	u := s.partition + queryPath + "?" + url.Values{
		"remapEnums":            {"true"},
		"sharing_url_key":       {c.guid},
		"publicAccessAuthToken": {s.token},
	}.Encode()
	req := queryRequest{
		Query: query{RecordType: photoIndex, FilterBy: []filter{
			{FieldName: "direction", Comparator: "EQUALS", FieldValue: fieldValue{Value: "ASCENDING", Type: "STRING"}},
			{FieldName: "startRank", Comparator: "EQUALS", FieldValue: fieldValue{Value: 0, Type: "INT64"}},
		}},
		ZoneID:       s.zoneID,
		ResultsLimit: pageSize,
		DesiredKeys: []string{
			"masterRef", "duration", "itemType", "originalOrientation",
			"resJPEGMedRes", "resJPEGFullRes", "resOriginalRes", "resJPEGThumbRes",
		},
	}
	var out []record
	for range maxPages {
		var page struct {
			Records      *[]record `json:"records"`
			Continuation string    `json:"continuationMarker"`
		}
		if err := c.postJSON(ctx, u, req, &page); err != nil {
			return nil, fmt.Errorf("icloud: list photos: %w", err)
		}
		if page.Records == nil {
			// Not the same as an empty album, which would wipe the local copy.
			return nil, errors.New("icloud: list photos: unexpected response")
		}
		out = append(out, *page.Records...)
		if page.Continuation == "" {
			return out, nil
		}
		req.Continuation = page.Continuation
	}
	return nil, fmt.Errorf("icloud: list photos: more than %d pages", maxPages)
}

func (c *Client) postJSON(ctx context.Context, u string, body, dst any) error {
	payload, err := json.Marshal(body)
	if err != nil {
		return err
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, u, bytes.NewReader(payload))
	if err != nil {
		return redact.URL(err)
	}
	req.Header.Set("Content-Type", "text/plain") // what the web viewer sends
	resp, err := c.do(req)
	if err != nil {
		return err
	}
	defer resp.Close()
	return json.NewDecoder(resp).Decode(dst)
}

func (c *Client) do(req *http.Request) (io.ReadCloser, error) {
	resp, err := c.http.Do(req)
	if err != nil {
		return nil, redact.URL(err)
	}
	if resp.StatusCode != http.StatusOK {
		_ = resp.Body.Close()
		return nil, fmt.Errorf("status %d", resp.StatusCode)
	}
	return resp.Body, nil
}

type field[T any] struct {
	Value T `json:"value"`
}

type resource struct {
	Checksum    string `json:"fileChecksum"`
	DownloadURL string `json:"downloadURL"`
}

func (r resource) usable() bool { return r.Checksum != "" && r.DownloadURL != "" }

// record is a CPLMaster (the imported file) or a CPLAsset (a photo in the
// album, which points at its master and carries its own renditions once edited).
type record struct {
	Name   string `json:"recordName"`
	Type   string `json:"recordType"`
	Fields struct {
		MasterRef field[struct {
			Name string `json:"recordName"`
		}] `json:"masterRef"`
		Duration    field[float64]  `json:"duration"`
		ItemType    field[string]   `json:"itemType"`
		Orientation field[int]      `json:"originalOrientation"`
		Medium      field[resource] `json:"resJPEGMedRes"`
		Full        field[resource] `json:"resJPEGFullRes"`
		Original    field[resource] `json:"resOriginalRes"`
		Thumb       field[resource] `json:"resJPEGThumbRes"`
	} `json:"fields"`
}

type photo struct {
	asset library.Asset
	link  string
}

// joinPhotos pairs assets with their masters. skipped counts the photos that
// have no image we can show; videos are dropped without counting.
func joinPhotos(records []record) (photos []photo, skipped int) {
	masters := make(map[string]record)
	for _, r := range records {
		if r.Type == "CPLMaster" {
			masters[r.Name] = r
		}
	}
	for _, r := range records {
		if r.Type != "CPLAsset" {
			continue
		}
		master := masters[r.Fields.MasterRef.Value.Name]
		if r.Fields.Duration.Value > 0 || isVideo(master.Fields.ItemType.Value) {
			continue
		}
		id := strings.ToLower(r.Name)
		res, ok := pickImage(r, master)
		// The ID becomes a filename, so it must be the UUID the syncer expects.
		if !ok || !library.IsSyncedName(id+"-0.jpg") {
			skipped++
			continue
		}
		photos = append(photos, photo{
			asset: library.Asset{ID: id, Version: versionToken(res.Checksum)},
			link:  strings.ReplaceAll(res.DownloadURL, "${f}", "photo.jpg"),
		})
	}
	return photos, skipped
}

// pickImage prefers the 2048px medium size, which is plenty for a frame and light
// on a Pi Zero. Everything on the asset comes before its master: that's where an
// edit is, and showing the unedited photo could undo a deliberate crop.
func pickImage(asset, master record) (resource, bool) {
	candidates := []resource{
		asset.Fields.Medium.Value, asset.Fields.Full.Value, asset.Fields.Thumb.Value,
		master.Fields.Medium.Value, master.Fields.Full.Value,
	}
	// Apple makes no medium size for photos that are hardly larger, such as
	// screenshots. Renditions have their rotation baked in; an original is only
	// safe to measure and show as is when it isn't rotated.
	showable := master.Fields.ItemType.Value == "public.jpeg" || master.Fields.ItemType.Value == "public.png"
	if showable && master.Fields.Orientation.Value <= 1 {
		candidates = append(candidates, master.Fields.Original.Value)
	}
	// All that's left for a small HEIC. Blurry, but Apple's viewer has no better.
	candidates = append(candidates, master.Fields.Thumb.Value)
	for _, r := range candidates {
		if r.usable() {
			return r, true
		}
	}
	return resource{}, false
}

func isVideo(itemType string) bool {
	for _, kind := range []string{"movie", "video", "mpeg"} {
		if strings.Contains(itemType, kind) {
			return true
		}
	}
	return false
}

// versionToken turns a base64 checksum into the hex the syncer's filenames need.
func versionToken(checksum string) string {
	h := fnv.New64a()
	_, _ = h.Write([]byte(checksum))
	return fmt.Sprintf("%016x", h.Sum64())
}
