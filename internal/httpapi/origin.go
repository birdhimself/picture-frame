package httpapi

import (
	"net"
	"net/http"
	"strings"

	"github.com/MateEke/picture-frame/internal/wifi"
)

// localSuffixes are domains that home networks use and nobody can register, so a
// name under one can't belong to an attacker. fritz.box is the router vendor's.
var localSuffixes = []string{
	".local", ".localhost", ".localdomain", ".lan", ".home", ".home.arpa",
	".internal", ".intranet", ".private", ".corp", ".fritz.box",
}

// localHost reports whether a Host header is an address or a name that only
// means something on the own network.
func localHost(hostport string) bool {
	host := hostname(hostport)
	if net.ParseIP(host) != nil || !strings.Contains(host, ".") {
		return true
	}
	for _, suffix := range localSuffixes {
		if strings.HasSuffix(host, suffix) {
			return true
		}
	}
	return false
}

// hostname strips the port, IPv6 brackets and trailing dot from a Host header.
func hostname(hostport string) string {
	host, _, err := net.SplitHostPort(hostport)
	if err != nil {
		host = strings.Trim(hostport, "[]")
	}
	return strings.ToLower(strings.TrimSuffix(host, "."))
}

// rejectForeignHosts stops DNS rebinding: a website pointing its own domain at
// the frame, which makes the frame same-origin to its scripts. Only needed
// without a password, since such a page has no session cookie.
func (s *server) rejectForeignHosts(allowed []string) func(http.Handler) http.Handler {
	names := make(map[string]bool, len(allowed))
	for _, host := range allowed {
		names[hostname(host)] = true
	}
	return func(next http.Handler) http.Handler {
		return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			if s.store == nil || s.store.PasswordHash() != "" ||
				localHost(r.Host) || names[hostname(r.Host)] || s.hotspotActive() {
				next.ServeHTTP(w, r)
				return
			}
			http.Error(w, "This address isn't allowed while the frame has no password. Open the frame by its "+
				"IP address and set one, or add the address to allowed_hosts in config.toml.", http.StatusForbidden)
		})
	}
}

// hotspotActive: the hotspot's DNS answers every name with the frame's address,
// so any Host is legitimate there.
func (s *server) hotspotActive() bool {
	return s.wifiMgr != nil && s.wifiMgr.Status().Mode == wifi.ModeAP
}

// rejectCrossOrigin stops other websites from sending requests through a
// visitor's browser. Clients that aren't browsers send no origin and pass.
func (s *server) rejectCrossOrigin(allowed []string) func(http.Handler) http.Handler {
	protection := http.NewCrossOriginProtection()
	for _, host := range allowed {
		// A plain-HTTP proxy may rewrite Host, so that it no longer matches Origin.
		for _, scheme := range []string{"http://", "https://"} {
			if err := protection.AddTrustedOrigin(scheme + host); err != nil {
				s.log.Warn("ignoring invalid allowed_hosts entry", "host", host, "err", err)
			}
		}
	}
	return protection.Handler
}
