// wire.go — Live API / Codex frameless event translation.
// Mirrors relay.py encode()/decode() exactly so the Go relay can replace
// the aiortc relay without changing the wire behaviour clients see.
package main

import (
	"strconv"
	"strings"
	"unicode/utf8"
)

// Event is a decoded JSON event object.
type Event map[string]any

var muteRenames = map[string]string{
	"session.input_audio.mute":   "input_audio.pause",
	"session.input_audio.unmute": "input_audio.resume",
}

var channelMap = map[string]string{
	"session.commentary.append":   "speakable",
	"session.instructions.append": "commentary",
	"session.thinking.append":     "commentary",
}

// Encode translates one client-leg event into CPA-leg (legacy) events.
// Mirrors relay.py encode(event, legacy=True). The bool reports whether the
// output differs from the input (used for the same translation stat).
func Encode(event Event) ([]Event, bool) {
	kind, _ := event["type"].(string)
	if renamed, ok := muteRenames[kind]; ok {
		out := make(Event, len(event)+1)
		for k, v := range event {
			out[k] = v
		}
		out["type"] = renamed
		return []Event{out}, true
	}
	channel, ok := channelMap[kind]
	if !ok {
		return []Event{event}, false
	}
	text, ok := event["content"].(string)
	if !ok {
		return nil, true
	}
	delegationID, _ := event["delegation_id"].(string)
	eventID, hasEventID := event["event_id"].(string)

	// Chunk at 500 UTF-8 bytes, matching relay.py's byte-accurate split.
	var pieces []string
	var piece strings.Builder
	size := 0
	for _, r := range text {
		length := utf8.RuneLen(r)
		if size+length > 500 {
			pieces = append(pieces, piece.String())
			piece.Reset()
			size = 0
		}
		piece.WriteRune(r)
		size += length
	}
	if piece.Len() > 0 {
		pieces = append(pieces, piece.String())
	}

	result := make([]Event, 0, len(pieces))
	for i, piece := range pieces {
		out := Event{
			"type":    "session.context.append",
			"channel": channel,
			"content": []any{Event{"type": "input_text", "text": piece}},
		}
		if delegationID != "" {
			out["type"] = "delegation.context.append"
			out["delegation_item_id"] = delegationID
		}
		if hasEventID {
			if i == 0 {
				out["event_id"] = eventID
			} else {
				out["event_id"] = eventID + "_" + strconv.Itoa(i)
			}
		}
		result = append(result, out)
	}
	return result, true
}

// Decode translates one CPA-leg event into the client-leg event.
// Mirrors relay.py decode(event).
func Decode(event Event) Event {
	kind, _ := event["type"].(string)
	item, _ := event["item"].(map[string]any)
	if kind == "delegation.created" {
		itype, _ := item["type"].(string)
		target, _ := item["target"].(string)
		id, okID := item["id"].(string)
		if itype != "delegation" || target != "client" || !okID {
			return Event{"type": "delegation.ignored"}
		}
		return Event{
			"type": "session.delegation.created",
			"delegation": Event{
				"id":     id,
				"target": "client",
				"type":   "delegation",
			},
		}
	}
	if kind == "input_transcript.added" || kind == "output_transcript.added" {
		deltaType := "session." + strings.TrimSuffix(kind, ".added") + ".delta"
		text, _ := item["text"].(string)
		return Event{
			"type":     deltaType,
			"delta":    text,
			"start_ms": event["start_ms"],
			"end_ms":   event["end_ms"],
		}
	}
	return event
}
