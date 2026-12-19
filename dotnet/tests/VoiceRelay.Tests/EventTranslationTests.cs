// wire_test parity — mirrors go/wire_test.go.
using System.Text;
using System.Text.Json.Nodes;
using Xunit;
using VoiceRelay;

namespace VoiceRelay.Tests;

public sealed class EventTranslationTests
{
    [Theory]
    [InlineData("mute", "pause")]
    [InlineData("unmute", "resume")]
    public void MuteAndResume_are_renamed(string oldName, string newName)
    {
        var (events, changed) = EventTranslator.EncodeWithChanged(JsonNode.Parse("""{"type":"session.input_audio.MUTE"}""".Replace("MUTE", oldName))!);
        Assert.True(changed);
        Assert.Single(events);
        Assert.Equal("input_audio." + newName, events[0]["type"]!.GetValue<string>());
    }

    [Fact]
    public void Delegation_round_trip_chunks_CJK_without_splitting_a_rune()
    {
        var decoded = EventTranslator.Decode(JsonNode.Parse("""
            {"type":"delegation.created","item":{"id":"d1","type":"delegation","target":"client"}}
            """)!);
        Assert.Equal("session.delegation.created", decoded["type"]!.GetValue<string>());
        Assert.Equal("d1", decoded["delegation"]!["id"]!.GetValue<string>());

        string text = new string('\u8072', 400); // 400 x 3-byte runes = 1200 bytes
        var input = new JsonObject { ["type"] = "session.commentary.append", ["delegation_id"] = "d1", ["content"] = text };
        var (events, changed) = EventTranslator.EncodeWithChanged(input);
        Assert.True(changed);
        var joined = new StringBuilder();
        foreach (var e in events)
        {
            Assert.Equal("delegation.context.append", e["type"]!.GetValue<string>());
            Assert.Equal("d1", e["delegation_item_id"]!.GetValue<string>());
            var content = (JsonArray)e["content"]!;
            Assert.Single(content);
            Assert.Equal("input_text", content[0]!["type"]!.GetValue<string>());
            var piece = content[0]!["text"]!.GetValue<string>();
            Assert.True(Encoding.UTF8.GetByteCount(piece) <= 500);
            joined.Append(piece);
        }
        Assert.Equal(text, joined.ToString());
        Assert.Equal(3, events.Count); // 1200 bytes flushes at 498/498/204
    }

    [Fact]
    public void Transcript_decode_preserves_delta_and_timestamps()
    {
        var decoded = EventTranslator.Decode(JsonNode.Parse("""
            {"type":"input_transcript.added","item":{"text":"\u4f60\u597d"},"start_ms":10,"end_ms":20}
            """)!);
        Assert.Equal("session.input_transcript.delta", decoded["type"]!.GetValue<string>());
        Assert.Equal("\u4f60\u597d", decoded["delta"]!.GetValue<string>());
        Assert.Equal(10, decoded["start_ms"]!.GetValue<int>());
        Assert.Equal(20, decoded["end_ms"]!.GetValue<int>());

        var output = EventTranslator.Decode(JsonNode.Parse("""{"type":"output_transcript.added","item":{"text":"x"}}""")!);
        Assert.Equal("session.output_transcript.delta", output["type"]!.GetValue<string>());
        Assert.True(output.ContainsKey("start_ms"));
        Assert.True(output.ContainsKey("end_ms"));
    }

    [Fact]
    public void Delegation_not_for_client_is_ignored()
    {
        foreach (var item in new[]
        {
            """{"id":"d1","type":"other","target":"client"}""",
            """{"id":"d1","type":"delegation","target":"server"}""",
            """{"type":"delegation","target":"client"}""",
        })
        {
            var got = EventTranslator.Decode(JsonNode.Parse("""{"type":"delegation.created","item":""" + item + """}""")!);
            Assert.Equal("delegation.ignored", got["type"]!.GetValue<string>());
        }
    }

    [Fact]
    public void Unknown_events_pass_through_in_both_directions()
    {
        var input = JsonNode.Parse("""{"type":"session.update","session":{"x":1}}""")!;
        var (events, changed) = EventTranslator.EncodeWithChanged(input);
        Assert.False(changed);
        Assert.Single(events);
        var decoded = EventTranslator.Decode(input);
        Assert.Equal("session.update", decoded["type"]!.GetValue<string>());

        // Non-string content drops the event (changed, nothing sent).
        var (dropped, droppedChanged) = EventTranslator.EncodeWithChanged(
            new JsonObject { ["type"] = "session.commentary.append", ["content"] = 42 });
        Assert.True(droppedChanged);
        Assert.Empty(dropped);
    }

    [Fact]
    public void Event_ids_get_numeric_suffixes_across_chunks()
    {
        var input = new JsonObject
        {
            ["type"] = "session.instructions.append",
            ["content"] = new string('a', 1200),
            ["event_id"] = "ev9",
        };
        var (events, _) = EventTranslator.EncodeWithChanged(input);
        string[] want = { "ev9", "ev9_1", "ev9_2" };
        Assert.Equal(want.Length, events.Count);
        for (var i = 0; i < events.Count; i++)
        {
            Assert.Equal(want[i], events[i]["event_id"]!.GetValue<string>());
            Assert.Equal("commentary", events[i]["channel"]!.GetValue<string>());
        }
    }

    [Fact]
    public void Exact_500_byte_content_is_a_single_chunk()
    {
        var input = new JsonObject { ["type"] = "session.commentary.append", ["content"] = new string('a', 500) };
        var (events, _) = EventTranslator.EncodeWithChanged(input);
        Assert.Single(events);
    }
}
