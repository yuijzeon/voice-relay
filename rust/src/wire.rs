//! Wire protocol translation — faithful port of the Go reference `wire.go`.
//!
//! The relay sits between an OpenAI Realtime client and a CPA backend. It:
//!  * renames `session.input_audio.mute` / `.unmute` to
//!    `input_audio.pause` / `.resume` (CPA vocabulary),
//!  * splits `*.append` events into up to 500-byte `*.context.append`
//!    chunks on a named channel, re-keying `event_id` as `<id>_<n>`,
//!  * decodes delegation.created and transcript events back into
//!    client-side vocabulary.

use serde_json::{Map, Value};

pub type Event = Map<String, Value>;

pub const MAX_CHUNK_BYTES: usize = 500;

const MUTE_RENAMES: &[(&str, &str)] = &[
    ("session.input_audio.mute", "input_audio.pause"),
    ("session.input_audio.unmute", "input_audio.resume"),
];

const CHANNEL_MAP: &[(&str, &str)] = &[
    ("session.commentary.append", "speakable"),
    ("session.instructions.append", "commentary"),
    ("session.thinking.append", "commentary"),
];

fn as_str(v: Option<&Value>) -> Option<&str> {
    v.and_then(|x| x.as_str())
}

fn chunk_utf8(s: &str, max_bytes: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut size = 0usize;
    for ch in s.chars() {
        let len = ch.len_utf8();
        if size + len > max_bytes {
            out.push(std::mem::take(&mut cur));
            size = 0;
        }
        cur.push(ch);
        size += len;
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Client -> backend: translate one client event.
/// Returns the events to forward and whether the wire changed (stats signal).
pub fn encode(event: &Event) -> (Vec<Event>, bool) {
    let kind = match as_str(event.get("type")) {
        Some(k) => k.to_string(),
        None => return (vec![event.clone()], false),
    };

    // 1. mute / unmute rename.
    if let Some((_, renamed)) = MUTE_RENAMES.iter().find(|(from, _)| *from == kind) {
        let mut out = event.clone();
        out.insert("type".into(), Value::String(renamed.to_string()));
        return (vec![out], true);
    }

    // 2. channel mapping for *.append events.
    let channel = match CHANNEL_MAP.iter().find(|(from, _)| *from == kind) {
        Some((_, ch)) => ch.to_string(),
        None => return (vec![event.clone()], false),
    };

    // 3. chunk the content text into <=500 byte pieces.
    let text = match event.get("content").and_then(|c| c.as_str()) {
        Some(t) => t,
        None => return (vec![], true), // content missing -> nothing to send
    };
    let delegation_id = as_str(event.get("delegation_id")).unwrap_or("").to_string();
    let event_id = as_str(event.get("event_id")).map(|s| s.to_string());

    let pieces = chunk_utf8(text, MAX_CHUNK_BYTES);
    let mut out = Vec::with_capacity(pieces.len());
    for (i, piece) in pieces.iter().enumerate() {
        let typ = if delegation_id.is_empty() {
            "session.context.append"
        } else {
            "delegation.context.append"
        };
        let mut ev: Event = Map::new();
        ev.insert("type".into(), Value::String(typ.to_string()));
        ev.insert("channel".into(), Value::String(channel.clone()));
        ev.insert(
            "content".into(),
            serde_json::json!([{ "type": "input_text", "text": piece }]),
        );
        if !delegation_id.is_empty() {
            ev.insert(
                "delegation_item_id".into(),
                Value::String(delegation_id.clone()),
            );
        }
        if let Some(base) = &event_id {
            let id = if i == 0 {
                base.clone()
            } else {
                format!("{base}_{i}")
            };
            ev.insert("event_id".into(), Value::String(id));
        }
        out.push(ev);
    }
    (out, true)
}

/// Backend -> client: translate one backend event.
pub fn decode(event: &Event) -> Event {
    let kind = match as_str(event.get("type")) {
        Some(k) => k.to_string(),
        None => return event.clone(),
    };
    let item = event.get("item").and_then(|i| i.as_object());

    if kind == "delegation.created" {
        let ok = item.map_or(false, |it| {
            it.get("type").and_then(|t| t.as_str()) == Some("delegation")
                && it.get("target").and_then(|t| t.as_str()) == Some("client")
                && it.get("id").and_then(|t| t.as_str()).is_some()
        });
        if ok {
            let id = item
                .and_then(|it| it.get("id"))
                .cloned()
                .unwrap_or(Value::Null);
            return serde_json::json!({
                "type": "session.delegation.created",
                "delegation": { "id": id, "target": "client", "type": "delegation" }
            })
            .as_object()
            .cloned()
            .unwrap_or_default();
        }
        return serde_json::json!({ "type": "delegation.ignored" })
            .as_object()
            .cloned()
            .unwrap_or_default();
    }

    if kind == "input_transcript.added" || kind == "output_transcript.added" {
        let delta_type = format!(
            "session.{}.delta",
            kind.trim_end_matches(".added")
        );
        let text = item
            .and_then(|it| it.get("text"))
            .and_then(|t| t.as_str())
            .unwrap_or("")
            .to_string();
        let mut out: Event = Map::new();
        out.insert("type".into(), Value::String(delta_type));
        out.insert("delta".into(), Value::String(text));
        out.insert(
            "start_ms".into(),
            event.get("start_ms").cloned().unwrap_or(Value::Null),
        );
        out.insert(
            "end_ms".into(),
            event.get("end_ms").cloned().unwrap_or(Value::Null),
        );
        return out;
    }

    event.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mute_renames() {
        let ev: Event = serde_json::from_str(r#"{"type":"session.input_audio.mute"}"#).unwrap();
        let (out, changed) = encode(&ev);
        assert!(changed);
        assert_eq!(out[0]["type"], "input_audio.pause");
        let ev: Event = serde_json::from_str(r#"{"type":"session.input_audio.unmute"}"#).unwrap();
        let (out, _) = encode(&ev);
        assert_eq!(out[0]["type"], "input_audio.resume");
    }

    #[test]
    fn passthrough_untouched() {
        let ev: Event = serde_json::from_str(r#"{"type":"session.update","session":{}}"#).unwrap();
        let (out, changed) = encode(&ev);
        assert!(!changed);
        assert_eq!(out, vec![ev]);
    }

    #[test]
    fn append_single_chunk() {
        let ev: Event =
            serde_json::from_str(r#"{"type":"session.commentary.append","content":"hello"}"#)
                .unwrap();
        let (out, changed) = encode(&ev);
        assert!(changed);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["type"], "session.context.append");
        assert_eq!(out[0]["channel"], "speakable");
        assert_eq!(out[0]["content"][0]["text"], "hello");
        assert!(out[0].get("event_id").is_none());
    }

    #[test]
    fn append_multichunk_event_id_rekey() {
        // 600 ASCII bytes -> 2 chunks (500 + 100)
        let text = "x".repeat(600);
        let ev: Event = serde_json::from_str(&format!(
            r#"{{"type":"session.instructions.append","content":"{}","event_id":"ev1","delegation_id":"d42"}}"#,
            text
        ))
        .unwrap();
        let (out, _) = encode(&ev);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0]["channel"], "commentary");
        assert_eq!(out[0]["type"], "delegation.context.append");
        assert_eq!(out[0]["delegation_item_id"], "d42");
        assert_eq!(out[0]["event_id"], "ev1");
        assert_eq!(out[1]["event_id"], "ev1_1");
        assert_eq!(out[0]["content"][0]["text"].as_str().unwrap().len(), 500);
        assert_eq!(out[1]["content"][0]["text"].as_str().unwrap().len(), 100);
    }

    #[test]
    fn chunk_never_splits_utf8() {
        // 3-byte chars: 500 // 3 = 166 chars (498 bytes) then remainder
        let text = "你".repeat(200); // 600 bytes
        let ev: Event =
            serde_json::from_str(&format!(r#"{{"type":"session.thinking.append","content":"{text}"}}"#))
                .unwrap();
        let (out, _) = encode(&ev);
        for piece in &out {
            let t = piece["content"][0]["text"].as_str().unwrap();
            assert!(t.len() <= 500);
            assert!(t.len() % 3 == 0); // whole chars only
        }
        let joined: String = out
            .iter()
            .map(|p| p["content"][0]["text"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(joined, text);
    }

    #[test]
    fn decode_transcript_delta() {
        let ev: Event = serde_json::from_str(
            r#"{"type":"input_transcript.added","item":{"text":"你好"},"start_ms":10,"end_ms":20}"#,
        )
        .unwrap();
        let out = decode(&ev);
        assert_eq!(out["type"], "session.input_transcript.delta");
        assert_eq!(out["delta"], "你好");
        assert_eq!(out["start_ms"], 10);
        assert_eq!(out["end_ms"], 20);
    }

    #[test]
    fn decode_delegation_created() {
        let ev: Event = serde_json::from_str(
            r#"{"type":"delegation.created","item":{"id":"d1","type":"delegation","target":"client"}}"#,
        )
        .unwrap();
        let out = decode(&ev);
        assert_eq!(out["type"], "session.delegation.created");
        assert_eq!(out["delegation"]["id"], "d1");

        let ev: Event = serde_json::from_str(
            r#"{"type":"delegation.created","item":{"id":"d1","type":"delegation","target":"server"}}"#,
        )
        .unwrap();
        let out = decode(&ev);
        assert_eq!(out["type"], "delegation.ignored");
    }
}
