package httpapi_test

import (
	"io"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"

	"github.com/MateEke/picture-frame/internal/config"
	"github.com/MateEke/picture-frame/internal/httpapi"
	"github.com/MateEke/picture-frame/internal/state"
	"github.com/MateEke/picture-frame/internal/testutil"
	"github.com/MateEke/picture-frame/internal/wifi"
)

const frameHost = "pictureframe.local"

// newRequest is httptest.NewRequest addressed to the frame. The default,
// example.com, is what a DNS-rebinding request looks like.
func newRequest(method, target string, body io.Reader) *http.Request {
	req := httptest.NewRequest(method, target, body)
	req.Host = frameHost
	return req
}

func originServer(t *testing.T, cfg config.Config, mgr httpapi.WiFiManager) (http.Handler, *config.Store) {
	t.Helper()
	store := config.NewStore(cfg, filepath.Join(t.TempDir(), "overrides.toml"))
	return httpapi.NewServer(httpapi.Config{
		Log:           testutil.NopLogger(),
		Screen:        &mockScreen{},
		Bus:           state.NewBus(),
		KioskBeater:   &fakeBeater{},
		Store:         store,
		RunningConfig: cfg,
		WiFi:          mgr,
	}), store
}

func TestCrossOriginRequests(t *testing.T) {
	proxied := config.Config{AllowedHosts: []string{"frame.example.com"}}
	cases := []struct {
		name    string
		cfg     config.Config
		host    string
		headers map[string]string
		want    int
	}{
		{"other site", config.Config{}, frameHost, map[string]string{"Sec-Fetch-Site": "cross-site", "Origin": "https://evil.example"}, http.StatusForbidden},
		// Browsers leave out Sec-Fetch-Site over plain HTTP.
		{"other site, origin only", config.Config{}, frameHost, map[string]string{"Origin": "https://evil.example"}, http.StatusForbidden},
		{"sandboxed page", config.Config{}, frameHost, map[string]string{"Origin": "null"}, http.StatusForbidden},
		{"own page", config.Config{}, frameHost, map[string]string{"Origin": "http://" + frameHost}, http.StatusNoContent},
		{"own page, with port", config.Config{}, "192.168.1.20:8080", map[string]string{"Origin": "http://192.168.1.20:8080"}, http.StatusNoContent},
		{"not a browser", config.Config{}, frameHost, nil, http.StatusNoContent},
		{"proxy that keeps Host", proxied, "frame.example.com", map[string]string{"Origin": "https://frame.example.com"}, http.StatusNoContent},
		{"proxy that rewrites Host", proxied, "192.168.1.20", map[string]string{"Origin": "http://frame.example.com"}, http.StatusNoContent},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			srv, store := originServer(t, tc.cfg, nil)
			// No content type: a page can send this without a CORS preflight.
			req := httptest.NewRequest(http.MethodPost, "/api/auth/password", strings.NewReader(`{"new":"secret"}`))
			req.Host = tc.host
			for k, v := range tc.headers {
				req.Header.Set(k, v)
			}
			rec := httptest.NewRecorder()
			srv.ServeHTTP(rec, req)
			if rec.Code != tc.want {
				t.Errorf("got %d, want %d; body: %s", rec.Code, tc.want, rec.Body)
			}
			if changed := store.PasswordHash() != ""; changed != (tc.want == http.StatusNoContent) {
				t.Errorf("password changed = %v with status %d", changed, rec.Code)
			}
		})
	}
}

func TestCrossOriginBlockedWithPassword(t *testing.T) {
	hash := hashFor(t, "pw")
	srv, _ := originServer(t, config.Config{Auth: config.AuthConfig{PasswordHash: hash}}, nil)
	req := newRequest(http.MethodPost, "/api/screen", strings.NewReader(`{"state":"off"}`))
	req.Header.Set("Origin", "https://evil.example")
	addSession(req, validToken(hash))
	rec := httptest.NewRecorder()
	srv.ServeHTTP(rec, req)
	if rec.Code != http.StatusForbidden {
		t.Errorf("got %d, want 403", rec.Code)
	}
}

func TestForeignHosts(t *testing.T) {
	cases := []struct {
		host string
		want int
	}{
		{"evil.example", http.StatusForbidden},
		{"evil.example:80", http.StatusForbidden},
		{"192.168.1.20.evil.example", http.StatusForbidden},
		{"pictureframe.local.evil.example", http.StatusForbidden},
		{"notlocal", http.StatusOK}, // single label: only resolvable on the own network
		{"evil-local.example", http.StatusForbidden},
		{"localhost", http.StatusOK},
		{"localhost:80", http.StatusOK},
		{"192.168.1.20", http.StatusOK},
		{"192.168.1.20:8080", http.StatusOK},
		{"[fe80::1]", http.StatusOK},
		{"[fe80::1]:8080", http.StatusOK},
		{"pictureframe", http.StatusOK},
		{"PictureFrame.Local", http.StatusOK},
		{"pictureframe.local.", http.StatusOK},
		{"pictureframe.fritz.box", http.StatusOK},
		{"pictureframe.home.arpa", http.StatusOK},
		{"frame.example.com", http.StatusOK},
		{"frame.example.com:8443", http.StatusOK},
	}
	srv, _ := originServer(t, config.Config{AllowedHosts: []string{"frame.example.com"}}, nil)
	for _, tc := range cases {
		t.Run(tc.host, func(t *testing.T) {
			req := httptest.NewRequest(http.MethodGet, "/api/config", nil)
			req.Host = tc.host
			rec := httptest.NewRecorder()
			srv.ServeHTTP(rec, req)
			if rec.Code != tc.want {
				t.Errorf("got %d, want %d", rec.Code, tc.want)
			}
		})
	}
}

// With a password set, a rebinding page has no session, so any name may be used.
func TestForeignHostWithPassword(t *testing.T) {
	hash := hashFor(t, "pw")
	srv, _ := originServer(t, config.Config{Auth: config.AuthConfig{PasswordHash: hash}}, nil)
	for token, want := range map[string]int{"": http.StatusUnauthorized, validToken(hash): http.StatusOK} {
		req := httptest.NewRequest(http.MethodGet, "/api/config", nil)
		req.Host = "frame.example.com"
		addSession(req, token)
		rec := httptest.NewRecorder()
		srv.ServeHTTP(rec, req)
		if rec.Code != want {
			t.Errorf("token %q: got %d, want %d", token, rec.Code, want)
		}
	}
}

// The hotspot answers every DNS name, so the setup page opens under whatever
// name the visitor's device probed.
func TestForeignHostOnHotspot(t *testing.T) {
	for mode, want := range map[wifi.Mode]int{wifi.ModeAP: http.StatusOK, wifi.ModeConnected: http.StatusForbidden} {
		srv, _ := originServer(t, config.Config{}, &fakeWiFiMgr{wifiState: wifi.WiFiState{Mode: mode}})
		req := httptest.NewRequest(http.MethodGet, "/api/wifi/status", nil)
		req.Host = "captive.apple.com"
		rec := httptest.NewRecorder()
		srv.ServeHTTP(rec, req)
		if rec.Code != want {
			t.Errorf("mode %v: got %d, want %d", mode, rec.Code, want)
		}
	}
}
