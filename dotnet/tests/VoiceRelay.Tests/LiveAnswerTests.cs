// The live-mode answer validity check: a relay that returns a non-SDP
// answer maps to 502 "CPA returned no valid SDP answer" (server.go).
using System.Net;
using System.Text.Json;
using Xunit;
using VoiceRelay;

namespace VoiceRelay.Tests;

public sealed class LiveAnswerTests
{
    [Fact]
    public async Task Invalid_relay_answer_maps_to_502_no_valid_sdp()
    {
        var relay = new FakeRelay { Answer = "not-an-sdp" };
        var server = new SignalingServer(TestConstants.TestBridgeKey, TestConstants.TestCpaKey, "http://127.0.0.1:1", relay);
        var (app, client, _) = await TestServer.StartAsync(server);
        await using var appLifetime = app;

        var response = await client.SendAsync(TestServer.SessionRequest(TestConstants.TestBridgeKey, TestConstants.ValidOffer));
        Assert.Equal(HttpStatusCode.BadGateway, response.StatusCode);
        using var doc = JsonDocument.Parse(await response.Content.ReadAsStringAsync());
        Assert.Equal("CPA returned no valid SDP answer", doc.RootElement.GetProperty("error").GetString());
    }
}
