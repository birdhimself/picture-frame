package icloud

import (
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"strings"
	"testing"
	"testing/synctest"
	"time"

	"github.com/MateEke/picture-frame/internal/library"
)

const (
	testGUID     = "0testAlbumGUID"
	assetA       = "AAAAAAAA-0000-4000-8000-000000000001"
	assetB       = "BBBBBBBB-0000-4000-8000-000000000002"
	resolvedJSON = `{"results":[{"zoneID":{"zoneName":"SharedCollection-1"},
		"anonymousPublicAccess":{"token":"s3cret","databasePartition":"https://p1.example.com:443"}}]}`
)

// fakeApple serves canned responses in place of the network.
type fakeApple struct {
	resolve   string
	pages     []string // successive query responses; the last one repeats
	status    int      // non-zero fails every query
	resolves  int
	queries   []queryRequest
	downloads []string
}

func (f *fakeApple) RoundTrip(req *http.Request) (*http.Response, error) {
	reply := func(status int, body string) (*http.Response, error) {
		return &http.Response{StatusCode: status, Body: io.NopCloser(strings.NewReader(body)), Header: http.Header{}, Request: req}, nil
	}
	switch {
	case strings.HasSuffix(req.URL.Path, "/records/resolve"):
		f.resolves++
		return reply(http.StatusOK, f.resolve)
	case strings.HasSuffix(req.URL.Path, "/records/query"):
		if f.status != 0 {
			return reply(f.status, "")
		}
		if got := req.URL.Query().Get("publicAccessAuthToken"); got != "s3cret" {
			return reply(http.StatusUnauthorized, "")
		}
		var q queryRequest
		if err := json.NewDecoder(req.Body).Decode(&q); err != nil {
			return nil, err
		}
		f.queries = append(f.queries, q)
		return reply(http.StatusOK, f.pages[min(len(f.queries), len(f.pages))-1])
	default:
		f.downloads = append(f.downloads, req.URL.String())
		return reply(http.StatusOK, "jpeg")
	}
}

func newClient(f *fakeApple) *Client {
	if f.resolve == "" {
		f.resolve = resolvedJSON
	}
	return New(Config{AlbumGUID: testGUID, HTTP: &http.Client{Transport: f}})
}

func res(name string) string {
	return fmt.Sprintf(`{"value":{"fileChecksum":%q,"downloadURL":"https://cdn.example.com/%s/${f}?e=1"}}`, name, name)
}

func master(name, itemType, extra string) string {
	return fmt.Sprintf(`{"recordType":"CPLMaster","recordName":%q,"fields":{"itemType":{"value":%q}%s}}`, name, itemType, extra)
}

func asset(name, masterName, extra string) string {
	return fmt.Sprintf(`{"recordType":"CPLAsset","recordName":%q,"fields":{"masterRef":{"value":{"recordName":%q}}%s}}`, name, masterName, extra)
}

func page(marker string, records ...string) string {
	return fmt.Sprintf(`{"records":[%s],"continuationMarker":%q}`, strings.Join(records, ","), marker)
}

func TestListPagesAndFetches(t *testing.T) {
	f := &fakeApple{pages: []string{
		// The second asset's master arrives a page ahead of it.
		page("next", master("m1", "public.heic", `,"resJPEGMedRes":`+res("one")), master("m2", "public.heic", `,"resJPEGMedRes":`+res("two")), asset(assetA, "m1", "")),
		page("", asset(assetB, "m2", "")),
	}}
	c := newClient(f)
	got, err := c.List(t.Context())
	if err != nil {
		t.Fatalf("List: %v", err)
	}
	if len(got) != 2 || got[0].ID != strings.ToLower(assetA) || got[1].ID != strings.ToLower(assetB) {
		t.Fatalf("assets = %+v", got)
	}
	for _, a := range got {
		if !library.IsSyncedName(library.SyncedFilename(a)) {
			t.Errorf("%q would not be recognised by the syncer", library.SyncedFilename(a))
		}
	}
	if len(f.queries) != 2 || f.queries[0].Continuation != "" || f.queries[1].Continuation != "next" {
		t.Errorf("queries = %+v", f.queries)
	}

	body, err := c.Fetch(t.Context(), got[1].ID)
	if err != nil {
		t.Fatalf("Fetch: %v", err)
	}
	defer body.Close()
	if data, _ := io.ReadAll(body); string(data) != "jpeg" {
		t.Errorf("body = %q", data)
	}
	if want := "https://cdn.example.com/two/photo.jpg?e=1"; f.downloads[0] != want {
		t.Errorf("downloaded %q, want %q", f.downloads[0], want)
	}
	if _, err := c.Fetch(t.Context(), "unknown"); err == nil {
		t.Error("Fetch of an unknown asset should fail")
	}
}

func TestListSelectsRendition(t *testing.T) {
	med, full, orig, thumb := `,"resJPEGMedRes":`, `,"resJPEGFullRes":`, `,"resOriginalRes":`, `,"resJPEGThumbRes":`
	cases := []struct {
		name          string
		master, asset string
		want          string // empty: not listed
		wantErr       bool
	}{
		{"medium", master("m", "public.heic", med+res("med")+full+res("full")), asset(assetA, "m", ""), "med", false},
		{"edit wins", master("m", "public.heic", med+res("med")), asset(assetA, "m", full+res("edit")), "edit", false},
		{"jpeg original", master("m", "public.jpeg", orig+res("orig")), asset(assetA, "m", ""), "orig", false},
		{"rotated original", master("m", "public.jpeg", orig+res("orig")+`,"originalOrientation":{"value":6}`), asset(assetA, "m", ""), "", true},
		{"png original", master("m", "public.png", orig+res("orig")+thumb+res("thumb")), asset(assetA, "m", ""), "orig", false},
		{"heic thumbnail", master("m", "public.heic", orig+res("orig")+thumb+res("thumb")), asset(assetA, "m", ""), "thumb", false},
		{"rotated original has a thumbnail", master("m", "public.jpeg", orig+res("orig")+thumb+res("thumb")+`,"originalOrientation":{"value":6}`), asset(assetA, "m", ""), "thumb", false},
		{"edited thumbnail beats unedited photo", master("m", "public.heic", med+res("med")), asset(assetA, "m", thumb+res("edit")), "edit", false},
		{"heic original only", master("m", "public.heic", orig+res("orig")), asset(assetA, "m", ""), "", true},
		{"unsafe ID", master("m", "public.heic", med+res("med")), asset("../../etc/passwd", "m", ""), "", true},
		{"video by type", master("m", "com.apple.quicktime-movie", med+res("poster")), asset(assetA, "m", ""), "", false},
		{"video by duration", master("m", "", med+res("poster")), asset(assetA, "m", `,"duration":{"value":12}`), "", false},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			c := newClient(&fakeApple{pages: []string{page("", tc.master, tc.asset)}})
			got, err := c.List(t.Context())
			if (err != nil) != tc.wantErr {
				t.Fatalf("err = %v, wantErr %v", err, tc.wantErr)
			}
			if tc.want == "" {
				if len(got) != 0 {
					t.Errorf("assets = %+v, want none", got)
				}
				return
			}
			if len(got) != 1 || got[0].Version != versionToken(tc.want) {
				t.Errorf("assets = %+v, want version of %q", got, tc.want)
			}
		})
	}
}

func TestListErrors(t *testing.T) {
	cases := []struct {
		name string
		fake fakeApple
		want string
	}{
		{"not found", fakeApple{resolve: `{"results":[{"serverErrorCode":"NOT_FOUND"}]}`}, "album not found"},
		{"other code", fakeApple{resolve: `{"results":[{"serverErrorCode":"THROTTLED"}]}`}, "THROTTLED"},
		{"not public", fakeApple{resolve: `{"results":[{"zoneID":{}}]}`}, "not public"},
		{"no results", fakeApple{resolve: `{}`}, "empty response"},
		{"query status", fakeApple{status: 503}, "status 503"},
		{"no records key", fakeApple{pages: []string{`{}`}}, "unexpected response"},
		{"endless paging", fakeApple{pages: []string{page("again")}}, "pages"},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			_, err := newClient(&tc.fake).List(t.Context())
			if err == nil || !strings.Contains(err.Error(), tc.want) {
				t.Errorf("err = %v, want substring %q", err, tc.want)
			}
		})
	}
}

func TestListEmptyAlbum(t *testing.T) {
	got, err := newClient(&fakeApple{pages: []string{page("")}}).List(t.Context())
	if err != nil || len(got) != 0 {
		t.Errorf("got %+v, %v; want an empty list", got, err)
	}
}

func TestFetchRefreshesExpiringLinks(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		f := &fakeApple{pages: []string{page("", master("m", "public.heic", `,"resJPEGMedRes":`+res("one")), asset(assetA, "m", ""))}}
		c := newClient(f)
		got, err := c.List(t.Context())
		if err != nil {
			t.Fatalf("List: %v", err)
		}
		for _, step := range []struct {
			wait     time.Duration
			resolves int
		}{{linkLifetime, 1}, {time.Second, 2}, {time.Second, 2}} {
			time.Sleep(step.wait)
			body, err := c.Fetch(t.Context(), got[0].ID)
			if err != nil {
				t.Fatalf("Fetch: %v", err)
			}
			_ = body.Close()
			if f.resolves != step.resolves {
				t.Errorf("resolves = %d, want %d", f.resolves, step.resolves)
			}
		}
	})
}

type failingTransport struct{}

func (failingTransport) RoundTrip(*http.Request) (*http.Response, error) {
	return nil, errors.New("connection refused")
}

func TestErrorsOmitURL(t *testing.T) {
	c := New(Config{AlbumGUID: testGUID, HTTP: &http.Client{Transport: failingTransport{}}})
	c.links, c.linkedAt = map[string]string{"a": "https://cdn.example.com/x?k=s3cret"}, time.Now()
	_, err := c.Fetch(t.Context(), "a")
	if err == nil || strings.Contains(err.Error(), "s3cret") {
		t.Errorf("err = %v, want one without the signed URL", err)
	}
}

func TestDefaultClientAllowsSlowHandshake(t *testing.T) {
	transport, ok := New(Config{AlbumGUID: testGUID}).http.Transport.(*http.Transport)
	if !ok || transport.TLSHandshakeTimeout != handshakeTimeout {
		t.Errorf("transport = %+v, want a %v TLS handshake timeout", transport, handshakeTimeout)
	}
}
