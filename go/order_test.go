package main

import (
	"sync"
	"testing"
	"time"

	"github.com/pion/webrtc/v4"
)

// orderChannel is a controlChannel fake that records the order in which
// SendText calls complete. The first send blocks until the test releases
// it, which exposes concurrent same-direction flushers: with a
// pop-then-send-outside-the-lock flush, the second sender's SendText runs
// and completes while the first is still in flight, inverting the wire
// order. With per-direction serialized flushes the second sender waits
// for the first send to complete before it can pop its payload.
type orderChannel struct {
	mu         sync.Mutex
	started    []string
	sent       []string
	first      chan struct{}
	once       sync.Once
	gate       chan struct{}
	blockFirst bool
}

func newOrderChannel(blockFirst bool) *orderChannel {
	return &orderChannel{first: make(chan struct{}), gate: make(chan struct{}), blockFirst: blockFirst}
}

func (c *orderChannel) ReadyState() webrtc.DataChannelState {
	return webrtc.DataChannelStateOpen
}

func (c *orderChannel) SendText(payload string) error {
	c.mu.Lock()
	c.started = append(c.started, payload)
	isFirst := len(c.started) == 1
	c.mu.Unlock()
	if isFirst && c.blockFirst {
		c.once.Do(func() { close(c.first) })
		select {
		case <-c.gate:
		case <-time.After(5 * time.Second):
		}
	}
	c.mu.Lock()
	c.sent = append(c.sent, payload)
	c.mu.Unlock()
	return nil
}

func (c *orderChannel) order() []string {
	c.mu.Lock()
	defer c.mu.Unlock()
	return append([]string(nil), c.sent...)
}

func waitForSent(t *testing.T, c *orderChannel, want int) {
	t.Helper()
	deadline := time.Now().Add(5 * time.Second)
	for time.Now().Before(deadline) {
		c.mu.Lock()
		n := len(c.sent)
		c.mu.Unlock()
		if n >= want {
			return
		}
		time.Sleep(5 * time.Millisecond)
	}
	t.Fatalf("timed out waiting for %d sends, got %v", want, c.order())
}

// TestControlChannelOrder reproduces the same-direction concurrent-send
// inversion (the production symptom: control messages leaving the relay
// out of order when several goroutines flush one direction) and checks
// that the opposite direction stays independent of a slow send.
func TestControlChannelOrder(t *testing.T) {
	down := newOrderChannel(true)
	up := newOrderChannel(false)
	session := &Session{
		relay:    &Relay{},
		channels: map[bool]controlChannel{true: down, false: up},
		queues:   map[bool][]string{true: nil, false: nil},
		done:     make(chan struct{}),
	}

	// First downstream send goes in flight and blocks inside SendText.
	go session.enqueue(true, "A")
	select {
	case <-down.first:
	case <-time.After(5 * time.Second):
		t.Fatal("first downstream send never started")
	}

	// A concurrent same-direction enqueue must not overtake A on the wire.
	go session.enqueue(true, "B")
	time.Sleep(250 * time.Millisecond)

	// The opposite direction must stay unblocked while A is in flight.
	upDone := make(chan struct{})
	go func() { session.enqueue(false, "C"); close(upDone) }()
	select {
	case <-upDone:
	case <-time.After(5 * time.Second):
		t.Fatal("upstream direction blocked by a slow downstream send")
	}

	close(down.gate) // release A
	waitForSent(t, down, 2)
	waitForSent(t, up, 1)

	got := down.order()
	if len(got) != 2 || got[0] != "A" || got[1] != "B" {
		t.Fatalf("downstream send order = %v, want [A B]", got)
	}
}
