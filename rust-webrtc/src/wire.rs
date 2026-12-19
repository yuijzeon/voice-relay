use serde_json::{Value, json};

use crate::session::Leg;

pub(crate) fn translate(from: Leg, mut event: Value, original: &str) -> Vec<String> {
    let kind = event["type"].as_str().unwrap_or_default();
    match (from, kind) {
        (Leg::Phone, "session.input_audio.mute" | "session.input_audio.unmute") => {
            let target = if kind.ends_with("unmute") {
                "input_audio.resume"
            } else {
                "input_audio.pause"
            };
            event["type"] = json!(target);
            vec![event.to_string()]
        }
        (
            Leg::Phone,
            "session.commentary.append" | "session.instructions.append" | "session.thinking.append",
        ) => {
            let channel = if kind == "session.commentary.append" {
                "speakable"
            } else {
                "commentary"
            };
            append_context(&event, channel)
        }
        (Leg::Cpa, "delegation.created") => {
            let item = &event["item"];
            let output = match item["id"].as_str() {
                Some(id) if item["type"] == "delegation" && item["target"] == "client" => json!({
                    "type":"session.delegation.created",
                    "delegation":{"id":id,"target":"client","type":"delegation"},
                }),
                _ => json!({"type":"delegation.ignored"}),
            };
            vec![output.to_string()]
        }
        (Leg::Cpa, "input_transcript.added" | "output_transcript.added") => vec![
            json!({
                "type": format!("session.{}.delta", kind.trim_end_matches(".added")),
                "delta": event["item"]["text"].as_str(),
                "start_ms": event["start_ms"],
                "end_ms": event["end_ms"],
            })
            .to_string(),
        ],
        _ => vec![original.to_owned()],
    }
}

fn append_context(event: &Value, channel: &str) -> Vec<String> {
    let Some(mut text) = event["content"].as_str() else {
        return Vec::new();
    };
    let mut result = Vec::new();
    while !text.is_empty() {
        let (chunk, rest) = text.split_at(text.floor_char_boundary(500));
        text = rest;
        let mut output = json!({
            "type":"session.context.append", "channel":channel,
            "content":[{"type":"input_text", "text":chunk}],
        });
        if let Some(id) = event["delegation_id"].as_str().filter(|id| !id.is_empty()) {
            output["type"] = json!("delegation.context.append");
            output["delegation_item_id"] = json!(id);
        }
        if let Some(id) = event["event_id"].as_str() {
            output["event_id"] = if result.is_empty() {
                json!(id)
            } else {
                json!(format!("{id}_{}", result.len()))
            };
        }
        result.push(output.to_string());
    }
    result
}
