// wire_test.go — mirrors the production test_relay.py expectations.
package main

import (
	"strings"
	"testing"
)

func TestMuteAndResume(t *testing.T) {
	for old, new := range map[string]string{"mute": "pause", "unmute": "resume"} {
		events, changed := Encode(Event{"type": "session.input_audio." + old})
		if !changed || len(events) != 1 {
			t.Fatalf("expected one changed event for %s", old)
		}
		if events[0]["type"] != "input_audio."+new {
			t.Fatalf("got %v", events[0]["type"])
		}
	}
}

func TestDelegationRoundTrip(t *testing.T) {
	decoded := Decode(Event{
		"type": "delegation.created",
		"item": map[string]any{"id": "d1", "type": "delegation", "target": "client"},
	})
	del, _ := decoded["delegation"].(Event)
	if del["id"] != "d1" || decoded["type"] != "session.delegation.created" {
		t.Fatalf("bad decode: %v", decoded)
	}

	text := strings.Repeat("聲", 400)
	events, _ := Encode(Event{
		"type":          "session.commentary.append",
		"delegation_id": "d1",
		"content":       text,
	})
	joined := ""
	for _, e := range events {
		if e["type"] != "delegation.context.append" || e["delegation_item_id"] != "d1" {
			t.Fatalf("bad event type: %v", e["type"])
		}
		content, _ := e["content"].([]any)
		if len(content) != 1 {
			t.Fatalf("bad content: %v", content)
		}
		item, _ := content[0].(Event)
		if item["type"] != "input_text" {
			t.Fatalf("bad input_text: %v", item["type"])
		}
		piece, _ := item["text"].(string)
		if len([]byte(piece)) > 500 {
			t.Fatalf("chunk over 500 bytes: %d", len([]byte(piece)))
		}
		joined += piece
	}
	if joined != text {
		t.Fatalf("concatenation mismatch: %d runes", len([]rune(joined)))
	}
	// 400 × 3-byte runes = 1200 bytes; relay.py flushes at 498/498/204.
	if len(events) != 3 {
		t.Fatalf("expected 3 chunks for 1200 bytes, got %d", len(events))
	}
}

func TestTranscript(t *testing.T) {
	decoded := Decode(Event{
		"type":     "input_transcript.added",
		"item":     map[string]any{"text": "你好"},
		"start_ms": 10,
		"end_ms":   20,
	})
	if decoded["delta"] != "你好" || decoded["type"] != "session.input_transcript.delta" {
		t.Fatalf("bad decode: %v", decoded)
	}
	if decoded["start_ms"] != 10 || decoded["end_ms"] != 20 {
		t.Fatalf("timestamps lost: %v", decoded)
	}
	out := Decode(Event{"type": "output_transcript.added", "item": map[string]any{"text": "x"}})
	if out["type"] != "session.output_transcript.delta" {
		t.Fatalf("bad decode: %v", out)
	}
}

func TestDelegationIgnored(t *testing.T) {
	for _, item := range []map[string]any{
		{"id": "d1", "type": "other", "target": "client"},
		{"id": "d1", "type": "delegation", "target": "server"},
		{"type": "delegation", "target": "client"},
	} {
		if got := Decode(Event{"type": "delegation.created", "item": item}); got["type"] != "delegation.ignored" {
			t.Fatalf("expected ignored for %v, got %v", item, got)
		}
	}
}

func TestPassThroughUnchanged(t *testing.T) {
	event := Event{"type": "session.update", "session": map[string]any{"x": 1}}
	events, changed := Encode(event)
	if changed || len(events) != 1 || events[0] == nil {
		t.Fatalf("expected pass-through: %v %v", events, changed)
	}
	if got := Decode(event); got == nil || got["type"] != "session.update" {
		t.Fatalf("expected pass-through decode: %v", got)
	}
	// Non-string content drops the event (relay.py returns [] => changed, nothing sent).
	events, changed = Encode(Event{"type": "session.commentary.append", "content": 42})
	if !changed || len(events) != 0 {
		t.Fatalf("expected drop: %v %v", events, changed)
	}
}

func TestEventIDSuffixes(t *testing.T) {
	events, _ := Encode(Event{
		"type":     "session.instructions.append",
		"content":  strings.Repeat("a", 1200),
		"event_id": "ev9",
	})
	want := []string{"ev9", "ev9_1", "ev9_2"}
	if len(events) != len(want) {
		t.Fatalf("expected %d chunks, got %d", len(want), len(events))
	}
	for i, e := range events {
		if e["event_id"] != want[i] || e["channel"] != "commentary" {
			t.Fatalf("chunk %d: %v", i, e)
		}
	}
}

func TestExactChunkBoundary(t *testing.T) {
	events, _ := Encode(Event{"type": "session.commentary.append", "content": strings.Repeat("a", 500)})
	if len(events) != 1 {
		t.Fatalf("500 bytes must be one chunk, got %d", len(events))
	}
}
