// e2e_test.go — full loopback verification with real pion peers:
// client peer <-> Go relay <-> fake CPA peer over 127.0.0.1 ICE.
// Verifies Opus RTP payload forwarded intact in both directions and
// bidirectional event translation on the "oai-events" channels.
package main

import (
	"bytes"
	"encoding/json"
	"strings"
	"testing"
	"time"

	"github.com/pion/rtp"
	"github.com/pion/webrtc/v4"
)

func waitForState(t *testing.T, name string, pc *webrtc.PeerConnection, want webrtc.PeerConnectionState, timeout time.Duration) {
	t.Helper()
	deadline := time.Now().Add(timeout)
	for time.Now().Before(deadline) {
		if pc.ConnectionState() == want {
			return
		}
		time.Sleep(50 * time.Millisecond)
	}
	t.Fatalf("%s: timeout waiting for %v (got %v)", name, want, pc.ConnectionState())
}

func collectRTP(t *testing.T, pc *webrtc.PeerConnection) <-chan *rtp.Packet {
	out := make(chan *rtp.Packet, 128)
	pc.OnTrack(func(track *webrtc.TrackRemote, _ *webrtc.RTPReceiver) {
		if !strings.EqualFold(track.Codec().MimeType, webrtc.MimeTypeOpus) {
			return
		}
		go func() {
			for {
				packet, _, err := track.ReadRTP()
				if err != nil {
					return
				}
				out <- packet
			}
		}()
	})
	return out
}

func writeOpusBurst(t *testing.T, track *webrtc.TrackLocalStaticRTP, payloads [][]byte, ts0 uint32) []rtp.Packet {
	t.Helper()
	sent := make([]rtp.Packet, 0, len(payloads))
	for i, payload := range payloads {
		packet := rtp.Packet{
			Header: rtp.Header{
				Version:        2,
				PayloadType:    111,
				SequenceNumber: uint16(1000 + i), // real senders increment; SRTP replay window needs it
				Timestamp:      ts0 + uint32(i)*960,
			},
			Payload: payload,
		}
		if err := track.WriteRTP(&packet); err != nil {
			t.Fatalf("write rtp %d: %v", i, err)
		}
		sent = append(sent, packet)
		if i < len(payloads)-1 {
			time.Sleep(20 * time.Millisecond) // real Opus cadence: 20ms frames
		}
	}
	return sent
}

func assertIntact(t *testing.T, direction string, sent []rtp.Packet, received <-chan *rtp.Packet) {
	t.Helper()
	for i, want := range sent {
		select {
		case got := <-received:
			if got.Header.PayloadType != 111 {
				t.Fatalf("%s packet %d: payload type %d, want 111", direction, i, got.Header.PayloadType)
			}
			if got.Timestamp != want.Timestamp {
				t.Fatalf("%s packet %d: timestamp %d, want %d", direction, i, got.Timestamp, want.Timestamp)
			}
			if !bytes.Equal(got.Payload, want.Payload) {
				t.Fatalf("%s packet %d: payload changed (%d bytes vs %d bytes)",
					direction, i, len(got.Payload), len(want.Payload))
			}
		case <-time.After(10 * time.Second):
			t.Fatalf("%s packet %d: not received in time", direction, i)
		}
	}
}

func TestLoopbackRTPPassthroughAndEvents(t *testing.T) {
	api, err := newAPI()
	if err != nil {
		t.Fatal(err)
	}
	relay := NewRelay(api, 0, "")

	// --- fake CPA upstream peer ---
	upstream, err := api.NewPeerConnection(webrtc.Configuration{})
	if err != nil {
		t.Fatal(err)
	}
	upstreamTrack, err := webrtc.NewTrackLocalStaticRTP(opusCodec, "audio", "cpa-test")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := upstream.AddTrack(upstreamTrack); err != nil {
		t.Fatal(err)
	}
	upstreamReceived := collectRTP(t, upstream)
	upstreamEvents := make(chan Event, 32)
	upstreamDCReady := make(chan *webrtc.DataChannel, 1)
	upstreamDCClosed := make(chan struct{}, 1)
	upstream.OnDataChannel(func(channel *webrtc.DataChannel) {
		if channel.Label() != dataChannelLabel {
			return
		}
		channel.OnClose(func() { upstreamDCClosed <- struct{}{} })
		upstreamDCReady <- channel
		channel.OnMessage(func(message webrtc.DataChannelMessage) {
			if !message.IsString {
				t.Error("CPA-bound event did not use a WebRTC text frame")
			}
			var event Event
			if json.Unmarshal(message.Data, &event) == nil {
				upstreamEvents <- event
			}
		})
	})

	// --- client peer ---
	client, err := api.NewPeerConnection(webrtc.Configuration{})
	if err != nil {
		t.Fatal(err)
	}
	clientTrack, err := webrtc.NewTrackLocalStaticRTP(opusCodec, "audio", "client-test")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := client.AddTrack(clientTrack); err != nil {
		t.Fatal(err)
	}
	clientDC, err := client.CreateDataChannel(dataChannelLabel, nil)
	if err != nil {
		t.Fatal(err)
	}
	clientReceived := collectRTP(t, client)
	clientEvents := make(chan Event, 32)
	clientDCReady := make(chan struct{}, 1)
	clientDCClosed := make(chan struct{}, 1)
	clientDC.OnOpen(func() { clientDCReady <- struct{}{} })
	clientDC.OnClose(func() { clientDCClosed <- struct{}{} })
	clientDC.OnMessage(func(message webrtc.DataChannelMessage) {
		var event Event
		if json.Unmarshal(message.Data, &event) == nil {
			clientEvents <- event
		}
	})

	gatherComplete := webrtc.GatheringCompletePromise(client)
	offer, err := client.CreateOffer(nil)
	if err != nil {
		t.Fatal(err)
	}
	if err := client.SetLocalDescription(offer); err != nil {
		t.Fatal(err)
	}
	<-gatherComplete

	// --- signaling through the relay: client offer -> relay -> fake CPA -> answer ---
	exchange := func(localOffer string) (string, string, error) {
		if err := upstream.SetRemoteDescription(webrtc.SessionDescription{Type: webrtc.SDPTypeOffer, SDP: localOffer}); err != nil {
			return "", "", err
		}
		answer, err := upstream.CreateAnswer(nil)
		if err != nil {
			return "", "", err
		}
		if err := upstream.SetLocalDescription(answer); err != nil {
			return "", "", err
		}
		return answer.SDP, "calls-e2e-1", nil
	}
	answerSDP, sessionID, err := relay.Open(client.LocalDescription().SDP, exchange)
	if err != nil {
		t.Fatal(err)
	}
	if sessionID != "calls-e2e-1" {
		t.Fatalf("session id: %q", sessionID)
	}
	if !strings.HasPrefix(answerSDP, "v=0") {
		t.Fatalf("bad answer SDP")
	}
	if err := client.SetRemoteDescription(webrtc.SessionDescription{Type: webrtc.SDPTypeAnswer, SDP: answerSDP}); err != nil {
		t.Fatal(err)
	}

	waitForState(t, "client", client, webrtc.PeerConnectionStateConnected, 20*time.Second)
	waitForState(t, "upstream", upstream, webrtc.PeerConnectionStateConnected, 20*time.Second)
	time.Sleep(250 * time.Millisecond) // let track handlers settle on both legs

	// --- RTP client -> upstream, payload intact ---
	payloads := [][]byte{
		{0xF8, 0xFF, 0xFE}, // RFC 6716 Opus silence
		append([]byte{0xF8}, bytes.Repeat([]byte{0x5A}, 159)...),
		{0x78, 0x01, 0x02, 0x03},
		bytes.Repeat([]byte{0xC1}, 240),
		{0xF8, 0xFF, 0xFE},
	}
	sentClient := writeOpusBurst(t, clientTrack, payloads, 480000)
	assertIntact(t, "client->upstream", sentClient, upstreamReceived)

	// --- RTP upstream -> client, payload intact ---
	sentUpstream := writeOpusBurst(t, upstreamTrack, [][]byte{
		{0xF8, 0xFF, 0xFE},
		bytes.Repeat([]byte{0x33}, 120),
		{0x9C, 0xDE, 0x01},
	}, 960000)
	assertIntact(t, "upstream->client", sentUpstream, clientReceived)

	// --- data channels ---
	select {
	case <-clientDCReady:
	case <-time.After(15 * time.Second):
		t.Fatal("client data channel never opened")
	}
	var upstreamDC *webrtc.DataChannel
	select {
	case upstreamDC = <-upstreamDCReady:
	case <-time.After(15 * time.Second):
		t.Fatal("upstream data channel never arrived")
	}
	for {
		if upstreamDC.ReadyState() == webrtc.DataChannelStateOpen {
			break
		}
		select {
		case <-time.After(15 * time.Second):
			t.Fatal("upstream data channel never opened")
		case <-time.After(100 * time.Millisecond):
		}
	}

	waitEvent := func(ch chan Event, timeout time.Duration) Event {
		t.Helper()
		select {
		case event := <-ch:
			return event
		case <-time.After(timeout):
			t.Fatal("timed out waiting for event")
			return nil
		}
	}

	// client -> CPA: mute rename
	if err := clientDC.Send([]byte(`{"type":"session.input_audio.mute"}`)); err != nil {
		t.Fatal(err)
	}
	if event := waitEvent(upstreamEvents, 10*time.Second); event["type"] != "input_audio.pause" {
		t.Fatalf("mute translation: %v", event)
	}

	// client -> CPA: chunked commentary with delegation + event ids
	chunked := `{"type":"session.commentary.append","delegation_id":"d9","event_id":"ev7","content":"` +
		strings.Repeat("聲", 400) + `"}`
	if err := clientDC.Send([]byte(chunked)); err != nil {
		t.Fatal(err)
	}
	ids := []string{}
	totalBytes := 0
	for i := 0; i < 3; i++ { // 1200 bytes => 498/498/204, as relay.py chunks
		event := waitEvent(upstreamEvents, 10*time.Second)
		if event["type"] != "delegation.context.append" || event["delegation_item_id"] != "d9" {
			t.Fatalf("commentary translation: %v", event)
		}
		content, _ := event["content"].([]any)
		if len(content) != 1 {
			t.Fatalf("bad content: %v", event["content"])
		}
		item, _ := content[0].(map[string]any) // JSON-decoded, not Event
		text, _ := item["text"].(string)
		id, _ := event["event_id"].(string)
		ids = append(ids, id)
		totalBytes += len([]byte(text))
		if len([]byte(text)) > 500 {
			t.Fatalf("chunk exceeds 500 bytes: %d", len([]byte(text)))
		}
	}
	if ids[0] != "ev7" || ids[1] != "ev7_1" || ids[2] != "ev7_2" {
		t.Fatalf("event ids: %v", ids)
	}
	if totalBytes != 1200 {
		t.Fatalf("total bytes: %d", totalBytes)
	}

	// CPA -> client: transcript delta translation
	if err := upstreamDC.Send([]byte(`{"type":"output_transcript.added","item":{"text":"你好"},"start_ms":10,"end_ms":20}`)); err != nil {
		t.Fatal(err)
	}
	event := waitEvent(clientEvents, 10*time.Second)
	if event["type"] != "session.output_transcript.delta" || event["delta"] != "你好" ||
		event["start_ms"] != float64(10) || event["end_ms"] != float64(20) {
		t.Fatalf("transcript translation: %v", event)
	}

	// CPA -> client: delegation creation
	if err := upstreamDC.Send([]byte(`{"type":"delegation.created","item":{"id":"d9","type":"delegation","target":"client"}}`)); err != nil {
		t.Fatal(err)
	}
	event = waitEvent(clientEvents, 10*time.Second)
	if event["type"] != "session.delegation.created" {
		t.Fatalf("delegation translation: %v", event)
	}
	del, _ := event["delegation"].(map[string]any)
	if del["id"] != "d9" {
		t.Fatalf("delegation id: %v", event)
	}

	// client sends session.close => relay tears both legs down; both data
	// channels must observe closure (peers themselves go disconnected, as
	// with the aiortc relay — the app owns final teardown).
	if err := clientDC.Send([]byte(`{"type":"session.close"}`)); err != nil {
		t.Fatal(err)
	}
	deadline := time.After(10 * time.Second)
	for _, closed := range []chan struct{}{clientDCClosed, upstreamDCClosed} {
		select {
		case <-closed:
		case <-deadline:
			t.Fatal("data channel did not close after session.close")
		}
	}
}

func TestFilterICECandidates(t *testing.T) {
	sdp := "v=0\r\n" +
		"a=candidate:1 1 udp 2122260223 100.64.0.1 40000 typ host\r\n" +
		"a=candidate:2 1 udp 2122260223 192.168.1.5 40001 typ host\r\n" +
		"a=end-of-candidates\r\n"
	filtered, err := filterICECandidates(sdp, "100.64.0.1")
	if err != nil {
		t.Fatal(err)
	}
	if strings.Contains(filtered, "192.168.1.5") || !strings.Contains(filtered, "100.64.0.1") {
		t.Fatalf("filter kept wrong candidates:\n%s", filtered)
	}
	if _, err := filterICECandidates(sdp, "10.0.0.9"); err == nil {
		t.Fatal("expected missing-candidate error")
	}
}
