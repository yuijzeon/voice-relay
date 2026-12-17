// server_test.go — HTTP signaling parity with bridge.py.
package main

import (
	"bytes"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

const testBridgeKey = "test-bridge-key-0123456789abcdefghij" // 40 chars
const testCPAKey = "test-cpa-key-xyz"

func postSession(t *testing.T, url, auth string, body any) (*http.Response, map[string]any) {
	t.Helper()
	var reader io.Reader
	switch v := body.(type) {
	case string:
		reader = strings.NewReader(v)
	default:
		data, err := json.Marshal(body)
		if err != nil {
			t.Fatal(err)
		}
		reader = bytes.NewReader(data)
	}
	req, err := http.NewRequest(http.MethodPost, url, reader)
	if err != nil {
		t.Fatal(err)
	}
	if auth != "" {
		req.Header.Set("Authorization", auth)
	}
	req.Header.Set("Content-Type", "application/json")
	res, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	defer res.Body.Close()
	data, _ := io.ReadAll(res.Body)
	var payload map[string]any
	_ = json.Unmarshal(data, &payload)
	return res, payload
}

func validOffer() map[string]any {
	return map[string]any{
		"transport": map[string]any{"type": "webrtc", "sdp": "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\n"},
		"session":   map[string]any{},
	}
}

func TestSignalingRelayMode(t *testing.T) {
	relay := RelayFunc(func(offer string, _ Exchange) (string, string, error) {
		if !strings.HasPrefix(offer, "v=0") {
			t.Errorf("relay got bad offer")
		}
		return "v=0\r\nanswer-from-cpa\r\n", "calls-abc123", nil
	})
	server := httptest.NewServer(NewServer(testBridgeKey, testCPAKey, "http://127.0.0.1:1", relay))
	defer server.Close()

	res, payload := postSession(t, server.URL+"/v1/live/sessions", "Bearer "+testBridgeKey, validOffer())
	if res.StatusCode != 200 || payload["protocol"] != "live" {
		t.Fatalf("status=%d payload=%v", res.StatusCode, payload)
	}
	session := payload["session"].(map[string]any)
	if session["id"] != "calls-abc123" {
		t.Fatalf("bad session id: %v", session)
	}
	transport := payload["transport"].(map[string]any)
	if transport["type"] != "webrtc" || transport["sdp"] != "v=0\r\nanswer-from-cpa\r\n" {
		t.Fatalf("bad transport: %v", transport)
	}

	// Health check.
	health, err := http.Get(server.URL + "/healthz")
	if err != nil {
		t.Fatal(err)
	}
	defer health.Body.Close()
	if health.StatusCode != 200 {
		t.Fatalf("healthz status %d", health.StatusCode)
	}
}

func TestSignalingAuthAndValidation(t *testing.T) {
	relay := RelayFunc(func(string, Exchange) (string, string, error) { return "v=0\r\nx\r\n", "s1", nil })
	server := httptest.NewServer(NewServer(testBridgeKey, testCPAKey, "http://127.0.0.1:1", relay))
	defer server.Close()
	url := server.URL + "/v1/live/sessions"

	res, _ := postSession(t, url, "", validOffer())
	if res.StatusCode != 401 {
		t.Fatalf("missing auth: %d", res.StatusCode)
	}
	res, _ = postSession(t, url, "Bearer wrong", validOffer())
	if res.StatusCode != 401 {
		t.Fatalf("wrong auth: %d", res.StatusCode)
	}
	bad := validOffer()
	bad["transport"].(map[string]any)["sdp"] = "not-sdp"
	res, _ = postSession(t, url, "Bearer "+testBridgeKey, bad)
	if res.StatusCode != 400 {
		t.Fatalf("bad sdp: %d", res.StatusCode)
	}
	res, payload := postSession(t, url, "Bearer "+testBridgeKey, `{"transport":{"type":"webrtc","sdp":"v=0"},"session":{}`)
	if res.StatusCode != 400 || payload["error"] == nil {
		t.Fatalf("truncated json: %d %v", res.StatusCode, payload)
	}
	health, _ := http.Get(server.URL + "/nope")
	if health.StatusCode != 404 {
		t.Fatalf("unknown path: %d", health.StatusCode)
	}
}

func TestSignalingFramelessModeAndUpstreamErrors(t *testing.T) {
	var gotAuth, gotAlpha, gotSessionID string
	var gotBody map[string]any
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/v1/realtime/calls" {
			w.WriteHeader(404)
			return
		}
		gotAuth = r.Header.Get("Authorization")
		gotAlpha = r.Header.Get("OpenAI-Alpha")
		gotSessionID = r.Header.Get("session-id")
		data, _ := io.ReadAll(r.Body)
		_ = json.Unmarshal(data, &gotBody)
		w.Header().Set("Location", "/v1/realtime/calls/call-xyz/")
		_, _ = io.WriteString(w, "v=0\r\nupstream-answer\r\n")
	}))
	defer upstream.Close()

	server := httptest.NewServer(NewServer(testBridgeKey, testCPAKey, upstream.URL, nil))
	defer server.Close()

	offer := validOffer()
	offer["session"] = map[string]any{
		"instructions": "be brief",
		"input":        []any{map[string]any{"role": "user"}},
		"audio":        map[string]any{"output": map[string]any{"voice": "vale"}},
	}
	res, payload := postSession(t, server.URL+"/v1/live/sessions", "Bearer "+testBridgeKey, offer)
	if res.StatusCode != 200 || payload["protocol"] != "frameless_bidi" {
		t.Fatalf("status=%d payload=%v", res.StatusCode, payload)
	}
	if payload["session"].(map[string]any)["id"] != "call-xyz" {
		t.Fatalf("bad id from Location: %v", payload["session"])
	}
	if gotAuth != "Bearer "+testCPAKey || gotAlpha != "quicksilver=v2" || gotSessionID == "" {
		t.Fatalf("upstream headers: auth=%q alpha=%q sid=%q", gotAuth, gotAlpha, gotSessionID)
	}
	session := gotBody["session"].(map[string]any)
	if session["model"] != "gpt-live-1.1-codex" || session["instructions"] != "be brief" {
		t.Fatalf("bad upstream session: %v", session)
	}
	if session["audio"].(map[string]any)["output"].(map[string]any)["voice"] != "vale" {
		t.Fatalf("voice not forwarded: %v", session["audio"])
	}

	// Invalid voice must be dropped, upstream 429 forwarded.
	offer["session"] = map[string]any{"audio": map[string]any{"output": map[string]any{"voice": "not-a-voice"}}}
	upstreamClose := upstream
	_ = upstreamClose
	gotBody = nil
	res, _ = postSession(t, server.URL+"/v1/live/sessions", "Bearer "+testBridgeKey, offer)
	if res.StatusCode != 200 {
		t.Fatalf("voice validation: %d", res.StatusCode)
	}
	if _, ok := gotBody["session"].(map[string]any)["audio"]; ok {
		t.Fatalf("invalid voice leaked upstream: %v", gotBody["session"])
	}
}

func TestSignalingUpstreamRefusal(t *testing.T) {
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.WriteHeader(http.StatusTooManyRequests)
		_, _ = io.WriteString(w, `{"error":"rate limited"}`)
	}))
	defer upstream.Close()
	server := httptest.NewServer(NewServer(testBridgeKey, testCPAKey, upstream.URL, nil))
	defer server.Close()

	res, payload := postSession(t, server.URL+"/v1/live/sessions", "Bearer "+testBridgeKey, validOffer())
	if res.StatusCode != 429 || payload["error"] != "CPA refused session" {
		t.Fatalf("status=%d payload=%v", res.StatusCode, payload)
	}

	// Relay failure maps to 502.
	server2 := httptest.NewServer(NewServer(testBridgeKey, testCPAKey, upstream.URL,
		RelayFunc(func(string, Exchange) (string, string, error) { return "", "", errors.New("boom") })))
	defer server2.Close()
	res, payload = postSession(t, server2.URL+"/v1/live/sessions", "Bearer "+testBridgeKey, validOffer())
	if res.StatusCode != 502 || payload["error"] != "WebRTC relay setup failed" {
		t.Fatalf("relay failure: %d %v", res.StatusCode, payload)
	}
}
