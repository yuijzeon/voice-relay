package main

import (
	"testing"
	"time"

	"github.com/pion/rtp"
	"github.com/pion/webrtc/v4"
)

// TestDirectPairBurst isolates pion engine behaviour: two peers, no relay.
func TestDirectPairBurst(t *testing.T) {
	api, err := newAPI()
	if err != nil {
		t.Fatal(err)
	}
	a, err := api.NewPeerConnection(webrtc.Configuration{})
	if err != nil {
		t.Fatal(err)
	}
	b, err := api.NewPeerConnection(webrtc.Configuration{})
	if err != nil {
		t.Fatal(err)
	}
	track, err := webrtc.NewTrackLocalStaticRTP(opusCodec, "audio", "dbg")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := a.AddTrack(track); err != nil {
		t.Fatal(err)
	}
	received := make(chan *rtp.Packet, 32)
	b.OnTrack(func(tk *webrtc.TrackRemote, _ *webrtc.RTPReceiver) {
		t.Logf("b got track ssrc=%d", tk.SSRC())
		go func() {
			for {
				pkt, _, err := tk.ReadRTP()
				if err != nil {
					t.Logf("b read end: %v", err)
					return
				}
				received <- pkt
			}
		}()
	})
	gather := webrtc.GatheringCompletePromise(a)
	offer, _ := a.CreateOffer(nil)
	_ = a.SetLocalDescription(offer)
	<-gather
	if err := b.SetRemoteDescription(*a.LocalDescription()); err != nil {
		t.Fatal(err)
	}
	answer, _ := b.CreateAnswer(nil)
	_ = b.SetLocalDescription(answer)
	if err := a.SetRemoteDescription(*b.LocalDescription()); err != nil {
		t.Fatal(err)
	}
	deadline := time.Now().Add(15 * time.Second)
	for a.ConnectionState() != webrtc.PeerConnectionStateConnected && time.Now().Before(deadline) {
		time.Sleep(50 * time.Millisecond)
	}
	t.Logf("a state=%v b state=%v", a.ConnectionState(), b.ConnectionState())
	time.Sleep(200 * time.Millisecond)

	for i := 0; i < 5; i++ {
		pkt := rtp.Packet{
			Header:  rtp.Header{Version: 2, PayloadType: 111, SequenceNumber: uint16(100 + i), Timestamp: uint32(480000 + i*960)},
			Payload: []byte{byte(0xF8), 0xFF, byte(i)},
		}
		if err := track.WriteRTP(&pkt); err != nil {
			t.Fatalf("write %d: %v", i, err)
		}
		time.Sleep(20 * time.Millisecond)
	}
	count := 0
	deadline = time.Now().Add(8 * time.Second)
	for time.Now().Before(deadline) {
		select {
		case pkt := <-received:
			t.Logf("b received ts=%d payload=%v", pkt.Timestamp, pkt.Payload)
			count++
		default:
			time.Sleep(100 * time.Millisecond)
		}
		if count >= 5 {
			break
		}
	}
	t.Logf("received %d/5", count)
	if count != 5 {
		t.Errorf("direct pair lost packets: %d/5", count)
	}
}
