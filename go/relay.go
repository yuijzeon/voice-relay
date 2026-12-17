// relay.go — pion WebRTC media relay with RTP passthrough and data-channel
// event translation. Structure mirrors relay.py (Relay.open) and the CPA
// reference internal/client/codex/live/media.go at commit 466d4c96b:
// Opus registered at payload type 111, NewTrackLocalStaticRTP tracks,
// ReadRTP -> WriteRTP pumps, "oai-events" data-channel bridge.
//
// Unlike relay.py there is no PCM decode/re-encode: RTP packets are
// forwarded intact (only RTP extensions are stripped, same as the CPA
// reference normalizeRTPPacket).
package main

import (
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/pion/interceptor"
	"github.com/pion/rtp"
	"github.com/pion/webrtc/v4"
)

const (
	dataChannelLabel = "oai-events"
	maxMessageSize   = 32768
	pendingQueueSize = 128
	maxSessions      = 4
	exchangeTimeout  = 29 * time.Second
)

var opusCodec = webrtc.RTPCodecCapability{
	MimeType:    webrtc.MimeTypeOpus,
	ClockRate:   48000,
	Channels:    2,
	SDPFmtpLine: "minptime=10;useinbandfec=1",
}

// newAPI builds a webrtc.API with an Opus-only media engine at payload
// type 111, mirroring the CPA reference newPionAPIWithOptions.
func newAPI() (*webrtc.API, error) {
	mediaEngine := &webrtc.MediaEngine{}
	if err := mediaEngine.RegisterCodec(webrtc.RTPCodecParameters{
		RTPCodecCapability: opusCodec,
		PayloadType:        111,
	}, webrtc.RTPCodecTypeAudio); err != nil {
		return nil, fmt.Errorf("register opus codec: %w", err)
	}
	interceptorRegistry := &interceptor.Registry{}
	if err := webrtc.RegisterDefaultInterceptors(mediaEngine, interceptorRegistry); err != nil {
		return nil, fmt.Errorf("register interceptors: %w", err)
	}
	return webrtc.NewAPI(
		webrtc.WithMediaEngine(mediaEngine),
		webrtc.WithInterceptorRegistry(interceptorRegistry),
	), nil
}

// Exchange swaps the upstream leg's local offer for the CPA SDP answer
// plus a session id. Mirrors relay.py's exchange callback.
type Exchange func(localOffer string) (answer string, sessionID string, err error)

// Relay holds the shared pion API and enforces the session cap.
type Relay struct {
	api          *webrtc.API
	active       int32
	captionDelay time.Duration
	iceIP        string
}

// NewRelay creates a relay. captionDelay mirrors VOICE_CAPTION_DELAY and
// iceIP mirrors VOICE_CLIENT_ICE_IP (empty disables both).
func NewRelay(api *webrtc.API, captionDelay time.Duration, iceIP string) *Relay {
	return &Relay{api: api, captionDelay: captionDelay, iceIP: iceIP}
}

// Open wires a new client session: it answers the client offer, relays the
// offer upstream via exchange, and returns the client answer SDP plus the
// upstream session id. Mirrors relay.py Relay.open().
func (r *Relay) Open(offer string, exchange Exchange) (string, string, error) {
	if atomic.AddInt32(&r.active, 1) > maxSessions {
		atomic.AddInt32(&r.active, -1)
		return "", "", errors.New("voice relay busy")
	}

	down, err := r.api.NewPeerConnection(webrtc.Configuration{})
	if err != nil {
		atomic.AddInt32(&r.active, -1)
		return "", "", fmt.Errorf("create downstream connection: %w", err)
	}
	up, err := r.api.NewPeerConnection(webrtc.Configuration{})
	if err != nil {
		_ = down.Close()
		atomic.AddInt32(&r.active, -1)
		return "", "", fmt.Errorf("create upstream connection: %w", err)
	}

	s := &Session{
		relay:    r,
		down:     down,
		up:       up,
		channels: map[bool]controlChannel{},
		queues:   map[bool][]string{},
		done:     make(chan struct{}),
	}

	fail := func(stage string, err error) (string, string, error) {
		log.Printf("voice setup stage failed: %s (%T)", stage, err)
		s.close()
		return "", "", fmt.Errorf("%s: %w", stage, err)
	}

	// Client leg handlers.
	down.OnTrack(func(track *webrtc.TrackRemote, _ *webrtc.RTPReceiver) {
		if !strings.EqualFold(track.Codec().MimeType, webrtc.MimeTypeOpus) {
			return
		}
		go s.relayRTP("downstream-to-upstream", track, s.toOpenAI)
	})
	down.OnDataChannel(func(channel *webrtc.DataChannel) {
		if channel.Label() != dataChannelLabel {
			_ = channel.Close()
			return
		}
		s.bind(channel, true)
	})

	// Upstream leg handlers.
	up.OnTrack(func(track *webrtc.TrackRemote, _ *webrtc.RTPReceiver) {
		if !strings.EqualFold(track.Codec().MimeType, webrtc.MimeTypeOpus) {
			return
		}
		go s.relayRTP("upstream-to-downstream", track, s.toDesktop)
	})

	for leg, peer := range map[string]*webrtc.PeerConnection{"phone": down, "cpa": up} {
		peer.OnICEConnectionStateChange(func(state webrtc.ICEConnectionState) {
			log.Printf("[voice-diag] leg=%s ice=%s", leg, state)
		})
		peer.OnConnectionStateChange(func(state webrtc.PeerConnectionState) {
			log.Printf("[voice-diag] leg=%s peer=%s", leg, state)
			if state == webrtc.PeerConnectionStateFailed || state == webrtc.PeerConnectionStateClosed {
				s.close()
			}
		})
	}

	if err := down.SetRemoteDescription(webrtc.SessionDescription{Type: webrtc.SDPTypeOffer, SDP: offer}); err != nil {
		return fail("set downstream offer", err)
	}

	// Local tracks, mirroring the CPA reference: toDesktop is sent to the
	// client (upstream audio), toOpenAI is sent upstream (client audio).
	s.toDesktop, err = webrtc.NewTrackLocalStaticRTP(opusCodec, "audio", "codex-live")
	if err != nil {
		return fail("create downstream audio track", err)
	}
	if sender, err := down.AddTrack(s.toDesktop); err != nil {
		return fail("add downstream audio track", err)
	} else {
		go drainRTCP("downstream", sender, s.done)
	}
	s.toOpenAI, err = webrtc.NewTrackLocalStaticRTP(opusCodec, "audio", "codex-live")
	if err != nil {
		return fail("create upstream audio track", err)
	}
	if sender, err := up.AddTrack(s.toOpenAI); err != nil {
		return fail("add upstream audio track", err)
	} else {
		go drainRTCP("upstream", sender, s.done)
	}

	upChannel, err := up.CreateDataChannel(dataChannelLabel, nil)
	if err != nil {
		return fail("create upstream data channel", err)
	}
	s.bind(upChannel, false)

	gatherComplete := webrtc.GatheringCompletePromise(up)
	upOffer, err := up.CreateOffer(nil)
	if err != nil {
		return fail("create upstream offer", err)
	}
	if err := up.SetLocalDescription(upOffer); err != nil {
		return fail("set upstream local description", err)
	}
	<-gatherComplete // aiortc's setLocalDescription already waits for gathering

	type exchangeResult struct {
		answer    string
		sessionID string
		err       error
	}
	results := make(chan exchangeResult, 1)
	go func() {
		answer, id, err := exchange(up.LocalDescription().SDP)
		results <- exchangeResult{answer, id, err}
	}()
	var res exchangeResult
	select {
	case res = <-results:
	case <-time.After(exchangeTimeout):
		return fail("upstream exchange", errors.New("timeout"))
	}
	if res.err != nil {
		return fail("upstream exchange", res.err)
	}
	if !strings.HasPrefix(res.answer, "v=0") || len(res.answer) > 512*1024 {
		return fail("upstream exchange", errors.New("invalid upstream SDP"))
	}
	if err := up.SetRemoteDescription(webrtc.SessionDescription{Type: webrtc.SDPTypeAnswer, SDP: res.answer}); err != nil {
		return fail("set upstream answer", err)
	}

	downGatherComplete := webrtc.GatheringCompletePromise(down)
	downAnswer, err := down.CreateAnswer(nil)
	if err != nil {
		return fail("create downstream answer", err)
	}
	if err := down.SetLocalDescription(downAnswer); err != nil {
		return fail("set downstream answer", err)
	}

	select {
	case <-downGatherComplete:
	case <-time.After(4 * time.Second):
		return fail("gather downstream ICE", errors.New("timeout"))
	}
	sdp := down.LocalDescription().SDP
	if r.iceIP != "" {
		if sdp, err = filterICECandidates(sdp, r.iceIP); err != nil {
			return fail("ICE candidate filter", err)
		}
	}

	// Watchdog and lifetime cap, mirroring relay.py.
	s.addTimer(time.AfterFunc(30*time.Second, func() {
		if down.ConnectionState() != webrtc.PeerConnectionStateConnected ||
			up.ConnectionState() != webrtc.PeerConnectionStateConnected {
			s.close()
		}
	}))
	s.addTimer(time.AfterFunc(7200*time.Second, s.close))

	return sdp, res.sessionID, nil
}

// Session is one relayed client<->CPA pair.
type controlChannel interface {
	ReadyState() webrtc.DataChannelState
	SendText(string) error
}

type Session struct {
	relay     *Relay
	down      *webrtc.PeerConnection
	up        *webrtc.PeerConnection
	toDesktop *webrtc.TrackLocalStaticRTP
	toOpenAI  *webrtc.TrackLocalStaticRTP

	mu       sync.Mutex
	channels map[bool]controlChannel // true = client leg, false = upstream leg
	queues   map[bool][]string
	closed   bool
	timers   []*time.Timer
	stats    [2]int // [0] translated client events, [1] translated server events
	done     chan struct{}
	rtpPhone atomic.Uint64
	rtpCPA   atomic.Uint64
	// sendMu holds one mutex per direction (see directionIndex). flush
	// locks it across pop+send so concurrent flushers cannot interleave
	// two in-flight SendText calls and invert the queue order.
	sendMu [2]sync.Mutex
}

// directionIndex maps a destination to its sendMu slot:
// 0 = upstream (CPA-bound), 1 = downstream (client-bound).
func directionIndex(destination bool) int {
	if destination {
		return 1
	}
	return 0
}

func (s *Session) addTimer(t *time.Timer) {
	s.mu.Lock()
	s.timers = append(s.timers, t)
	s.mu.Unlock()
}

// relayRTP forwards RTP packets intact: ReadRTP -> WriteRTP, mirroring the
// CPA reference relayRTP plus normalizeRTPPacket (extensions stripped).
func (s *Session) relayRTP(name string, source *webrtc.TrackRemote, destination *webrtc.TrackLocalStaticRTP) {
	codec := source.Codec()
	log.Printf("[voice-diag] route=%s codec=%s rate=%d channels=%d pt=%d fmtp=%q", name, codec.MimeType, codec.ClockRate, codec.Channels, codec.PayloadType, codec.SDPFmtpLine)
	var lastTS uint32
	var lastSeq uint16
	var lastAt time.Time
	for n := 0; ; n++ {
		packet, _, errRead := source.ReadRTP()
		if errRead != nil {
			if !s.isClosedMediaError(errRead) {
				log.Printf("voice-relay: %s RTP read stopped: %v", name, errRead)
			}
			return
		}
		if n < 10 {
			now := time.Now()
			if n > 0 {
				log.Printf("[voice-diag] route=%s seq_step=%d ts_step=%d arrival_ms=%d bytes=%d", name, uint16(packet.SequenceNumber-lastSeq), uint32(packet.Timestamp-lastTS), now.Sub(lastAt).Milliseconds(), len(packet.Payload))
			}
			lastSeq, lastTS, lastAt = packet.SequenceNumber, packet.Timestamp, now
		}
		if destination == s.toOpenAI {
			s.rtpPhone.Add(1)
		} else {
			s.rtpCPA.Add(1)
		}
		normalizeRTPPacket(packet)
		if errWrite := destination.WriteRTP(packet); errWrite != nil {
			if !s.isClosedMediaError(errWrite) {
				log.Printf("voice-relay: %s RTP write stopped: %v", name, errWrite)
			}
			return
		}
	}
}

func normalizeRTPPacket(packet *rtp.Packet) {
	if packet == nil {
		return
	}
	packet.Extension = false
	packet.ExtensionProfile = 0
	packet.Extensions = nil
}

func (s *Session) isClosedMediaError(err error) bool {
	select {
	case <-s.done:
		return true
	default:
	}
	return errors.Is(err, io.EOF) || errors.Is(err, net.ErrClosed)
}

func drainRTCP(name string, sender *webrtc.RTPSender, done <-chan struct{}) {
	for {
		if _, _, err := sender.ReadRTCP(); err != nil {
			select {
			case <-done:
				return
			default:
			}
			log.Printf("voice-relay: %s RTCP reader stopped: %v", name, err)
			return
		}
	}
}

// bind attaches a data channel to the session. downstream=true is the
// client leg (events encoded towards CPA), false is the upstream leg
// (events decoded towards the client). Mirrors relay.py bind().
func (s *Session) bind(channel *webrtc.DataChannel, downstream bool) {
	s.mu.Lock()
	s.channels[downstream] = channel
	s.mu.Unlock()
	channel.OnOpen(func() {
		log.Printf("[voice-diag] data=open phone=%t", downstream)
		s.flush(downstream)
	})
	channel.OnError(func(err error) {
		log.Printf("[voice-diag] data=error phone=%t type=%T eof=%t short_buffer=%t", downstream, err, errors.Is(err, io.EOF), errors.Is(err, io.ErrShortBuffer))
	})
	channel.OnClose(func() {
		log.Printf("[voice-diag] data=closed phone=%t rtp_from_phone=%d rtp_from_cpa=%d", downstream, s.rtpPhone.Load(), s.rtpCPA.Load())
		s.close()
	})
	channel.OnMessage(func(message webrtc.DataChannelMessage) {
		s.handleMessage(downstream, message)
	})
}

func (s *Session) handleMessage(downstream bool, message webrtc.DataChannelMessage) {
	if len(message.Data) > maxMessageSize {
		return
	}
	var event Event
	if err := json.Unmarshal(message.Data, &event); err != nil {
		return
	}
	kind, _ := event["type"].(string)
	if !downstream {
		switch kind {
		case "error", "session.started", "session.closed", "input_audio.resumed", "input_audio.paused":
			log.Printf("[voice-diag] cpa event=%s", kind)
		}
	}
	var events []Event
	changed := false
	if downstream {
		events, changed = Encode(event)
	} else {
		decoded := Decode(event)
		events = []Event{decoded}
		changed = !jsonEqual(decoded, event)
	}
	if changed {
		// stats is read by close() under s.mu; keep the increments on the
		// same lock so the counters stay race-free.
		s.mu.Lock()
		if downstream {
			s.stats[0]++
		} else {
			s.stats[1]++
		}
		s.mu.Unlock()
		leg := "server"
		if downstream {
			leg = "client"
		}
		log.Printf("voice-relay: translated %s event: %s", leg, kind)
	}
	destination := !downstream
	for _, item := range events {
		payload, err := json.Marshal(item)
		if err != nil {
			continue
		}
		text := string(payload)
		itemType, _ := item["type"].(string)
		if !downstream && itemType == "session.output_transcript.delta" && s.relay.captionDelay > 0 {
			delay := s.relay.captionDelay
			s.enqueueAfter(destination, text, delay)
		} else {
			s.enqueue(destination, text)
		}
	}
	if downstream && kind == "session.close" {
		time.AfterFunc(500*time.Millisecond, s.close)
	}
}

func (s *Session) enqueueAfter(destination bool, payload string, delay time.Duration) {
	time.AfterFunc(delay, func() { s.enqueue(destination, payload) })
}

// enqueue appends to the destination queue (drop-oldest at 128, mirroring
// deque(maxlen=128)) and flushes when the channel is open.
func (s *Session) enqueue(destination bool, payload string) {
	s.mu.Lock()
	if s.closed {
		s.mu.Unlock()
		return
	}
	queue := s.queues[destination]
	if len(queue) >= pendingQueueSize {
		queue = queue[1:]
	}
	s.queues[destination] = append(queue, payload)
	channel := s.channels[destination]
	open := channel != nil && channel.ReadyState() == webrtc.DataChannelStateOpen
	s.mu.Unlock()
	if open {
		s.flush(destination)
	}
}

// flush sends queued payloads for one destination in queue order. The
// per-direction send mutex is held across pop+send so concurrent flushers
// (channel OnOpen, the receiving read loop, caption-delay timers) cannot
// interleave two in-flight SendText calls and invert their order. Each
// direction has its own mutex, so a slow send on one leg never stalls the
// other; queued payloads simply wait their turn (drop-oldest still caps
// the queue at pendingQueueSize).
func (s *Session) flush(destination bool) {
	send := &s.sendMu[directionIndex(destination)]
	send.Lock()
	defer send.Unlock()
	for {
		s.mu.Lock()
		if s.closed {
			s.mu.Unlock()
			return
		}
		channel := s.channels[destination]
		if channel == nil || channel.ReadyState() != webrtc.DataChannelStateOpen || len(s.queues[destination]) == 0 {
			s.mu.Unlock()
			return
		}
		payload := s.queues[destination][0]
		s.queues[destination] = s.queues[destination][1:]
		s.mu.Unlock()
		if err := channel.SendText(payload); err != nil {
			return
		}
	}
}

func (s *Session) close() {
	s.mu.Lock()
	if s.closed {
		s.mu.Unlock()
		return
	}
	s.closed = true
	timers := s.timers
	stats := s.stats
	s.mu.Unlock()
	for _, t := range timers {
		t.Stop()
	}
	close(s.done)
	_ = s.down.Close()
	_ = s.up.Close()
	atomic.AddInt32(&s.relay.active, -1)
	log.Printf("voice-relay: session ended: translated client=%d server=%d", stats[0], stats[1])
}

// filterICECandidates keeps only host candidates for ip, mirroring
// relay.py's VOICE_CLIENT_ICE_IP handling.
func filterICECandidates(sdp, ip string) (string, error) {
	lines := strings.Split(sdp, "\r\n")
	found := false
	kept := make([]string, 0, len(lines))
	for _, line := range lines {
		if strings.HasPrefix(line, "a=candidate:") {
			fields := strings.Fields(line)
			if len(fields) > 4 && fields[4] == ip {
				found = true
				kept = append(kept, line)
			}
			continue
		}
		kept = append(kept, line)
	}
	if !found {
		return "", errors.New("private ICE candidate not found")
	}
	return strings.Join(kept, "\r\n"), nil
}
