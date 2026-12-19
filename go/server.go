// server.go — HTTP signaling mirroring bridge.py: the same JSON contract,
// so the Go binary is a drop-in replacement (or can be A/B-tested by
// repointing the existing private HTTPS mapping at its loopback port).
package main

import (
	"bytes"
	"crypto/hmac"
	"encoding/json"
	"fmt"
	"io"
	"log"
	"net/http"
	"regexp"
	"strings"
	"time"
)

const maxBody = 512 * 1024

var codexVoices = map[string]bool{
	"sol": true, "arbor": true, "breeze": true, "cove": true,
	"ember": true, "maple": true, "spruce": true, "vale": true,
}

var sessionIDPattern = regexp.MustCompile(`^[A-Za-z0-9_-]{1,128}$`)

// RelayFunc swaps a client offer for an answer, mirroring relay.py's
// Relay.__call__(offer, exchange) contract.
type RelayFunc func(clientOffer string, exchange Exchange) (answer string, sessionID string, err error)

type sessionRequest struct {
	Transport struct {
		Type string `json:"type"`
		SDP  string `json:"sdp"`
	} `json:"transport"`
	Session struct {
		Instructions *string       `json:"instructions"`
		Input        []any         `json:"input"`
		Audio        *audioSection `json:"audio"`
	} `json:"session"`
}

type audioSection struct {
	Output *struct {
		Voice string `json:"voice"`
	} `json:"output"`
}

type Server struct {
	bridgeKey []byte
	cpaKey    []byte
	target    string
	client    *http.Client
	relay     RelayFunc // nil => frameless_bidi pass-through mode
}

// NewServer builds the signaling handler. cpaOrigin is the CLIProxyAPI
// base URL (e.g. http://127.0.0.1:8317). relay may be nil.
func NewServer(bridgeKey, cpaKey, cpaOrigin string, relay RelayFunc) *Server {
	return &Server{
		bridgeKey: []byte("Bearer " + bridgeKey),
		cpaKey:    []byte("Bearer " + cpaKey),
		target:    strings.TrimRight(cpaOrigin, "/") + "/v1/realtime/calls",
		client: &http.Client{
			Timeout: 22 * time.Second,
			Transport: &http.Transport{
				Proxy: nil, // mirror build_opener(ProxyHandler({}))
			},
			CheckRedirect: func(*http.Request, []*http.Request) error {
				return http.ErrUseLastResponse // mirror NoRedirect
			},
		},
		relay: relay,
	}
}

func (s *Server) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	switch {
	case r.Method == http.MethodGet && r.URL.Path == "/healthz":
		writeJSON(w, http.StatusOK, map[string]any{"status": "ok", "upstream_checked": false})
	case r.Method == http.MethodPost && r.URL.Path == "/v1/live/sessions":
		s.handleSession(w, r)
	default:
		writeJSON(w, http.StatusNotFound, map[string]any{"error": "not found"})
	}
}

func writeJSON(w http.ResponseWriter, status int, payload any) {
	data, err := json.Marshal(payload)
	if err != nil {
		data = []byte(`{"error":"encode failure"}`)
		status = http.StatusInternalServerError
	}
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	w.Header().Set("Content-Length", fmt.Sprint(len(data)))
	w.WriteHeader(status)
	_, _ = w.Write(data)
}

func (s *Server) handleSession(w http.ResponseWriter, r *http.Request) {
	if !hmac.Equal([]byte(r.Header.Get("Authorization")), s.bridgeKey) {
		writeJSON(w, http.StatusUnauthorized, map[string]any{"error": "invalid bridge credential"})
		return
	}
	if r.TransferEncoding != nil {
		writeJSON(w, http.StatusBadRequest, map[string]any{"error": "invalid body size"})
		return
	}
	size := r.ContentLength
	if size <= 0 || size > maxBody {
		status := http.StatusBadRequest
		if size > maxBody {
			status = http.StatusRequestEntityTooLarge
		}
		writeJSON(w, status, map[string]any{"error": "invalid body size"})
		return
	}
	body, err := io.ReadAll(io.LimitReader(r.Body, maxBody+1))
	if err != nil || len(body) > maxBody {
		writeJSON(w, http.StatusBadRequest, map[string]any{"error": "invalid body size"})
		return
	}
	var request sessionRequest
	if err := json.Unmarshal(body, &request); err != nil {
		writeJSON(w, http.StatusBadRequest, map[string]any{"error": "invalid WebRTC session offer"})
		return
	}
	if request.Transport.Type != "webrtc" || !strings.HasPrefix(request.Transport.SDP, "v=0") {
		writeJSON(w, http.StatusBadRequest, map[string]any{"error": "invalid WebRTC session offer"})
		return
	}

	callID := newUUID()
	protocol := "frameless_bidi"
	var answer, sessionID string
	if s.relay != nil {
		protocol = "live"
		answer, sessionID, err = s.relay(request.Transport.SDP, func(localOffer string) (string, string, error) {
			return s.exchangeUpstream(localOffer, callID, &request)
		})
	} else {
		answer, sessionID, err = s.exchangeUpstream(request.Transport.SDP, callID, &request)
	}
	if err != nil {
		var upErr *upstreamError
		if ok := asUpstreamError(err, &upErr); ok {
			status := upErr.status
			if status < 400 || status >= 600 {
				status = http.StatusBadGateway
			}
			writeJSON(w, status, map[string]any{"error": "CPA refused session"})
			return
		}
		log.Printf("voice setup failed: %T", err)
		writeJSON(w, http.StatusBadGateway, map[string]any{"error": "WebRTC relay setup failed"})
		return
	}
	if !strings.HasPrefix(answer, "v=0") || len(answer) > maxBody {
		writeJSON(w, http.StatusBadGateway, map[string]any{"error": "CPA returned no valid SDP answer"})
		return
	}
	if !sessionIDPattern.MatchString(sessionID) {
		sessionID = callID
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"session":   map[string]any{"id": sessionID},
		"transport": map[string]any{"type": "webrtc", "sdp": answer},
		"protocol":  protocol,
	})
}

// upstreamError marks failures that should forward the upstream status.
type upstreamError struct{ status int }

func (e *upstreamError) Error() string { return fmt.Sprintf("upstream status %d", e.status) }

func asUpstreamError(err error, target **upstreamError) bool {
	upErr, ok := err.(*upstreamError)
	if ok {
		*target = upErr
	}
	return ok
}

// exchangeUpstream performs the CPA POST /v1/realtime/calls swap.
func (s *Server) exchangeUpstream(localOffer, callID string, request *sessionRequest) (string, string, error) {
	upstreamSession := map[string]any{
		"model":      "gpt-live-1.1-codex",
		"delegation": map[string]string{"type": "client"},
	}
	if request.Session.Instructions != nil {
		upstreamSession["instructions"] = *request.Session.Instructions
	}
	if len(request.Session.Input) > 0 {
		upstreamSession["initial_items"] = request.Session.Input
	}
	if request.Session.Audio != nil && request.Session.Audio.Output != nil {
		if voice := request.Session.Audio.Output.Voice; codexVoices[voice] {
			upstreamSession["audio"] = map[string]any{
				"output": map[string]string{"voice": voice},
			}
		}
	}
	payload, err := json.Marshal(map[string]any{
		"sdp":     localOffer,
		"session": upstreamSession,
	})
	if err != nil {
		return "", "", err
	}
	req, err := http.NewRequest(http.MethodPost, s.target, bytes.NewReader(payload))
	if err != nil {
		return "", "", err
	}
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("OpenAI-Alpha", "quicksilver=v2")
	req.Header.Set("session-id", callID)
	req.Header.Set("thread-id", callID)
	req.Header.Set("x-session-id", callID)
	req.Header.Set("Authorization", string(s.cpaKey))
	res, err := s.client.Do(req)
	if err != nil {
		return "", "", err // transport failure => 502 CPA unavailable
	}
	defer res.Body.Close()
	data, err := io.ReadAll(io.LimitReader(res.Body, maxBody+1))
	if err != nil {
		return "", "", err
	}
	if res.StatusCode < 200 || res.StatusCode >= 300 {
		return "", "", &upstreamError{status: res.StatusCode}
	}
	answer := string(data)
	if len(answer) > maxBody {
		return "", "", &upstreamError{status: res.StatusCode}
	}
	id := ""
	if location := res.Header.Get("Location"); location != "" {
		parts := strings.Split(strings.TrimRight(location, "/"), "/")
		id = parts[len(parts)-1]
	}
	if !strings.HasPrefix(answer, "v=0") {
		return "", "", fmt.Errorf("invalid upstream SDP")
	}
	return answer, id, nil
}

func newUUID() string {
	var b [16]byte
	if _, err := io.ReadFull(randomReader(), b[:]); err != nil {
		return fmt.Sprintf("%d", time.Now().UnixNano())
	}
	b[6] = (b[6] & 0x0f) | 0x40
	b[8] = (b[8] & 0x3f) | 0x80
	return fmt.Sprintf("%x-%x-%x-%x-%x", b[0:4], b[4:6], b[6:8], b[8:10], b[10:16])
}
