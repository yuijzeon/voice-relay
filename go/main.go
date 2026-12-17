// main.go — standalone entrypoint. Reads the same secret files as
// bridge.py (VOICE_SECRET_DIR/bridge_key, cpa_key) and serves the same
// HTTP API. Defaults to a loopback port that does not collide with the
// production 8338/8340/8341 mappings.
package main

import (
	"crypto/rand"
	"encoding/json"
	"io"
	"log"
	"net/http"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"
)

func randomReader() io.Reader { return rand.Reader }

func jsonEqual(a, b any) bool {
	ab, err1 := json.Marshal(a)
	bb, err2 := json.Marshal(b)
	return err1 == nil && err2 == nil && string(ab) == string(bb)
}

func envOr(key, fallback string) string {
	if value := strings.TrimSpace(os.Getenv(key)); value != "" {
		return value
	}
	return fallback
}

func readSecret(dir, name string) string {
	data, err := os.ReadFile(filepath.Join(dir, name))
	if err != nil {
		log.Fatalf("voice-relay: cannot read %s: %v", name, err)
	}
	return strings.TrimSpace(string(data))
}

func main() {
	secretDir := envOr("VOICE_SECRET_DIR", "/run/voice-secrets")
	bridgeKey := readSecret(secretDir, "bridge_key")
	cpaKey := readSecret(secretDir, "cpa_key")
	if len(bridgeKey) < 32 || cpaKey == "" || bridgeKey == cpaKey {
		log.Fatal("voice-relay: invalid bridge or CPA credential configuration")
	}

	api, err := newAPI()
	if err != nil {
		log.Fatalf("voice-relay: %v", err)
	}
	// VOICE_CAPTION_DELAY is a float number of seconds, as in relay.py.
	captionDelay, _ := strconv.ParseFloat(envOr("VOICE_CAPTION_DELAY", "0"), 64)
	relay := NewRelay(api, time.Duration(captionDelay*float64(time.Second)), os.Getenv("VOICE_CLIENT_ICE_IP"))
	server := NewServer(bridgeKey, cpaKey, envOr("CPA_ORIGIN", "http://127.0.0.1:8317"), relay.Open)

	host := envOr("VOICE_HOST", "127.0.0.1")
	port := envOr("VOICE_PORT", "8342")
	log.Printf("voice-relay: listening on %s:%s (protocol live)", host, port)
	if err := http.ListenAndServe(host+":"+port, server); err != nil {
		log.Fatal(err)
	}
}
