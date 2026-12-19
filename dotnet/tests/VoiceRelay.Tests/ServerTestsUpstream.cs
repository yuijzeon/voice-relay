// server_test parity (upstream behaviours) — frameless mode against a fake
// CPA and upstream refusal mapping.
using System.Net;
using System.Text.Json;
using Microsoft.AspNetCore.Builder;
using Microsoft.AspNetCore.Http;
using Microsoft.AspNetCore.Hosting.Server;
using Microsoft.AspNetCore.Hosting.Server.Features;
using Microsoft.Extensions.DependencyInjection;
using Xunit;
using VoiceRelay;

namespace VoiceRelay.Tests;

public sealed class ServerTestsUpstream
{
    [Fact]
    public async Task Frameless_mode_forwards_session_fields_and_drops_invalid_voices()
    {
        await using var cpa = new FakeCpa();
        await cpa.StartAsync();
        cpa.Location = "/v1/realtime/calls/call-xyz/";
        var server = new SignalingServer(TestConstants.TestBridgeKey, TestConstants.TestCpaKey, cpa.Url, null);
        var (app, client, _) = await TestServer.StartAsync(server);
        await using var appLifetime = app;

        var offer = "{\"transport\":{\"type\":\"webrtc\",\"sdp\":\"v=0" + TestConstants.Crlf + "o=- 1 2 IN IP4 127.0.0.1" + TestConstants.Crlf + "\"}," +
                    "\"session\":{\"instructions\":\"be brief\",\"input\":[{\"role\":\"user\"}]," +
                    "\"audio\":{\"output\":{\"voice\":\"vale\"}}}}";
        var response = await client.SendAsync(TestServer.SessionRequest(TestConstants.TestBridgeKey, offer));
        Assert.Equal(HttpStatusCode.OK, response.StatusCode);
        using var doc = JsonDocument.Parse(await response.Content.ReadAsStringAsync());
        Assert.Equal("frameless_bidi", doc.RootElement.GetProperty("protocol").GetString());
        Assert.Equal("call-xyz", doc.RootElement.GetProperty("session").GetProperty("id").GetString());

        Assert.Equal("Bearer " + TestConstants.TestCpaKey, cpa.LastAuth);
        Assert.Equal("quicksilver=v2", cpa.LastAlpha);
        Assert.False(string.IsNullOrEmpty(cpa.LastSessionId));
        Assert.Equal("/v1/realtime/calls", cpa.LastPath);
        using var sent = JsonDocument.Parse(cpa.LastBody!);
        var session = sent.RootElement.GetProperty("session");
        Assert.Equal("gpt-live-1.1-codex", session.GetProperty("model").GetString());
        Assert.Equal("be brief", session.GetProperty("instructions").GetString());
        Assert.Equal("vale", session.GetProperty("audio").GetProperty("output").GetProperty("voice").GetString());

        cpa.LastBody = null;
        var badVoice = "{\"transport\":{\"type\":\"webrtc\",\"sdp\":\"v=0" + TestConstants.Crlf + "\"}," +
                       "\"session\":{\"audio\":{\"output\":{\"voice\":\"not-a-voice\"}}}}";
        response = await client.SendAsync(TestServer.SessionRequest(TestConstants.TestBridgeKey, badVoice));
        Assert.Equal(HttpStatusCode.OK, response.StatusCode);
        using var sent2 = JsonDocument.Parse(cpa.LastBody!);
        Assert.False(sent2.RootElement.GetProperty("session").TryGetProperty("audio", out _));
    }

    [Fact]
    public async Task Upstream_deadline_cancels_a_stalled_response_body()
    {
        var bodyStarted = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        var releaseBody = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        await using var cpa = WebApplication.CreateBuilder().Build();
        cpa.Urls.Add("http://127.0.0.1:0");
        cpa.Run(async ctx =>
        {
            await ctx.Request.Body.CopyToAsync(Stream.Null, ctx.RequestAborted);
            await ctx.Response.WriteAsync("v=0", ctx.RequestAborted);
            await ctx.Response.Body.FlushAsync(ctx.RequestAborted);
            bodyStarted.SetResult();
            await releaseBody.Task;
        });
        await cpa.StartAsync();
        var url = cpa.Services.GetRequiredService<IServer>().Features.Get<IServerAddressesFeature>()!.Addresses.Single();
        var server = new SignalingServer(TestConstants.TestBridgeKey, TestConstants.TestCpaKey, url, null);
        var (app, client, _) = await TestServer.StartAsync(server);
        await using var appLifetime = app;
        using var clientLifetime = client;
        using var request = TestServer.SessionRequest(TestConstants.TestBridgeKey, TestConstants.ValidOffer);

        try
        {
            var pending = client.SendAsync(request);
            await bodyStarted.Task.WaitAsync(TimeSpan.FromSeconds(5));
            using var response = await pending.WaitAsync(TimeSpan.FromSeconds(27));
            Assert.Equal(HttpStatusCode.BadGateway, response.StatusCode);
            using var doc = JsonDocument.Parse(await response.Content.ReadAsStringAsync());
            Assert.Equal("WebRTC relay setup failed", doc.RootElement.GetProperty("error").GetString());
        }
        finally
        {
            releaseBody.SetResult();
        }
    }

    [Fact]
    public async Task Upstream_refusals_map_to_forwarded_status_and_relay_failures_to_502()
    {
        await using var cpa = new FakeCpa();
        await cpa.StartAsync();
        cpa.Status = 429;
        cpa.Body = "{\"error\":\"rate limited\"}";
        var server = new SignalingServer(TestConstants.TestBridgeKey, TestConstants.TestCpaKey, cpa.Url, null);
        var (app, client, _) = await TestServer.StartAsync(server);
        await using var appLifetime = app;

        var response = await client.SendAsync(TestServer.SessionRequest(TestConstants.TestBridgeKey, TestConstants.ValidOffer));
        Assert.Equal((HttpStatusCode)429, response.StatusCode);
        using var doc = JsonDocument.Parse(await response.Content.ReadAsStringAsync());
        Assert.Equal("CPA refused session", doc.RootElement.GetProperty("error").GetString());

        cpa.Status = 401;
        response = await client.SendAsync(TestServer.SessionRequest(TestConstants.TestBridgeKey, TestConstants.ValidOffer));
        Assert.Equal(HttpStatusCode.Unauthorized, response.StatusCode);

        cpa.Status = 200;
        cpa.Body = "not-an-sdp";
        response = await client.SendAsync(TestServer.SessionRequest(TestConstants.TestBridgeKey, TestConstants.ValidOffer));
        Assert.Equal(HttpStatusCode.BadGateway, response.StatusCode);
        using var doc2 = JsonDocument.Parse(await response.Content.ReadAsStringAsync());
        Assert.Equal("WebRTC relay setup failed", doc2.RootElement.GetProperty("error").GetString());

        var failing = new FakeRelay { Failure = new InvalidOperationException("boom") };
        var server2 = new SignalingServer(TestConstants.TestBridgeKey, TestConstants.TestCpaKey, cpa.Url, failing);
        var (app2, client2, _) = await TestServer.StartAsync(server2);
        await using var appLifetime2 = app2;
        response = await client2.SendAsync(TestServer.SessionRequest(TestConstants.TestBridgeKey, TestConstants.ValidOffer));
        Assert.Equal(HttpStatusCode.BadGateway, response.StatusCode);
        using var doc3 = JsonDocument.Parse(await response.Content.ReadAsStringAsync());
        Assert.Equal("WebRTC relay setup failed", doc3.RootElement.GetProperty("error").GetString());
    }
}
