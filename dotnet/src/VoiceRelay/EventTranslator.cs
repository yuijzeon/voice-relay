// wire.cs — Live API / Codex frameless event translation.
// Mirrors wire.go's Encode()/Decode() exactly so the .NET relay can replace
// the Go relay without changing the wire behaviour clients see.
using System.Text;
using System.Text.Json.Nodes;

namespace VoiceRelay;

public static class EventTranslator
{
    private static readonly IReadOnlyDictionary<string, string> MuteRenames = new Dictionary<string, string>
    {
        ["session.input_audio.mute"] = "input_audio.pause",
        ["session.input_audio.unmute"] = "input_audio.resume"
    };

    private static readonly IReadOnlyDictionary<string, string> Channels = new Dictionary<string, string>
    {
        ["session.commentary.append"] = "speakable",
        ["session.instructions.append"] = "commentary",
        ["session.thinking.append"] = "commentary"
    };

    public static string GetString(JsonObject obj, string key) =>
        obj[key] is JsonValue value && value.TryGetValue<string>(out var text) ? text : "";

    // Encode translates one client-leg event into CPA-leg (legacy) events.
    // The bool reports whether the output differs from the input.
    public static (List<JsonObject> Events, bool Changed) EncodeWithChanged(JsonNode input)
    {
        var e = (JsonObject)input;
        var type = GetString(e, "type");
        if (MuteRenames.TryGetValue(type, out var renamed))
        {
            var outEvent = (JsonObject)e.DeepClone();
            outEvent["type"] = renamed;
            return ([outEvent], true);
        }
        if (!Channels.TryGetValue(type, out var channel)) return ([(JsonObject)e], false);
        if (e["content"] is not JsonValue value || !value.TryGetValue<string>(out var text))
            return ([], true);
        var delegation = GetString(e, "delegation_id");
        var eventId = e["event_id"] is JsonValue ev && ev.TryGetValue<string>(out var eid) ? eid : null;
        var chunks = ChunkUtf8(text, 500);
        var result = new List<JsonObject>(chunks.Count);
        for (var i = 0; i < chunks.Count; i++)
        {
            var output = new JsonObject
            {
                ["type"] = delegation.Length == 0 ? "session.context.append" : "delegation.context.append",
                ["channel"] = channel,
                ["content"] = new JsonArray(new JsonObject { ["type"] = "input_text", ["text"] = chunks[i] })
            };
            if (delegation.Length > 0) output["delegation_item_id"] = delegation;
            if (eventId != null) output["event_id"] = i == 0 ? eventId : $"{eventId}_{i}";
            result.Add(output);
        }
        return (result, true);
    }

    public static List<JsonObject> Encode(JsonNode input) => EncodeWithChanged(input).Events;

    public static JsonObject Decode(JsonNode input) => DecodeWithChanged(input, out _);

    // Decode translates one CPA-leg event into the client-leg event.
    // The out flag reports whether the output differs from the input.
    public static JsonObject DecodeWithChanged(JsonNode input, out bool changed)
    {
        var e = (JsonObject)input;
        var type = GetString(e, "type");
        if (type == "delegation.created")
        {
            var item = e["item"] as JsonObject;
            var id = item != null && item["id"] is JsonValue idValue && idValue.TryGetValue<string>(out var idText) ? idText : null;
            if (id == null || GetString(item ?? new JsonObject(), "type") != "delegation" || GetString(item ?? new JsonObject(), "target") != "client")
            {
                changed = true;
                return new JsonObject { ["type"] = "delegation.ignored" };
            }
            changed = true;
            return new JsonObject
            {
                ["type"] = "session.delegation.created",
                ["delegation"] = new JsonObject { ["id"] = id, ["target"] = "client", ["type"] = "delegation" }
            };
        }
        if (type is "input_transcript.added" or "output_transcript.added")
        {
            var item = e["item"] as JsonObject;
            var text = item != null && item["text"] is JsonValue textValue && textValue.TryGetValue<string>(out var textStr)
                ? (JsonNode?)textStr
                : null;
            var result = new JsonObject
            {
                ["type"] = "session." + type[..^6] + ".delta",
                ["delta"] = text,
                ["start_ms"] = e["start_ms"]?.DeepClone(),
                ["end_ms"] = e["end_ms"]?.DeepClone()
            };
            changed = true;
            return result;
        }
        changed = false;
        return (JsonObject)e.DeepClone();
    }


    private static List<string> ChunkUtf8(string text, int maxBytes)
    {
        var result = new List<string>();
        var current = new StringBuilder();
        var bytes = 0;
        foreach (var rune in text.EnumerateRunes())
        {
            var length = rune.Utf8SequenceLength;
            if (bytes + length > maxBytes)
            {
                result.Add(current.ToString());
                current.Clear();
                bytes = 0;
            }
            current.Append(rune.ToString());
            bytes += length;
        }
        if (current.Length > 0) result.Add(current.ToString());
        return result;
    }
}
