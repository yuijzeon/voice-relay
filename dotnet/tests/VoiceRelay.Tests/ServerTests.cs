using System.Net;
using System.Net.Http.Headers;
using System.Net.Sockets;
using System.Text;
using System.Text.Json;
using Microsoft.AspNetCore.Builder;
using Xunit;
using Microsoft.Extensions.DependencyInjection;
using VoiceRelay;

namespace VoiceRelay.Tests;

static class TestConstants
{
    public const string TestBridgeKey = "test-bridge-key-0123456789abcdefghij";
    public const string TestCpaKey = "test-cpa-key-xyz";
    public const string ValidAnswer = "v=0\r\nanswer\r\n";
    public const string Crlf = "\u005Cr\u005Cn";
    public const string ValidOffer = "{\"transport\":{\"type\":\"webrtc\",\"sdp\":\"v=0" + Crlf + "o=- 1 2 IN IP4 127.0.0.1" + Crlf + "\"},\"session\":{}}";
}

sealed class FakeRelay : IRelay
{
    public string? LastOffer;
    public Exception? Failure;
    public string Answer = "v=0\r\nanswer-from-cpa\r\n";
    public string SessionID = "calls-abc123";

    public Task<(string Answer, string SessionID)> Open(string offer, Exchange exchange, CancellationToken ct)
    {
        LastOffer = offer;
        if (Failure is not null) return Task.FromException<(string, string)>(Failure);
        return Task.FromResult((Answer, SessionID));
    }
}

static class TestServer
{
    public static async Task<(WebApplication App, HttpClient Client, string Url)> StartAsync(SignalingServer server)
    {
        var builder = WebApplication.CreateBuilder();
        var app = server.Build(builder);
        app.Urls.Add("http://127.0.0.1:0");
        await app.StartAsync();
        var url = app.Services.GetRequiredService<Microsoft.AspNetCore.Hosting.Server.IServer>().Features.Get<Microsoft.AspNetCore.Hosting.Server.Features.IServerAddressesFeature>()!.Addresses.First();
        return (app, new HttpClient { BaseAddress = new Uri(url) }, url);
    }

    public static HttpRequestMessage SessionRequest(string auth, string body)
    {
        var request = new HttpRequestMessage(HttpMethod.Post, "/v1/live/sessions")
        {
            Content = new StringContent(body, Encoding.UTF8, "application/json"),
        };
        if (auth.Length > 0) request.Headers.Authorization = new AuthenticationHeaderValue("Bearer", auth);
        return request;
    }
}

sealed class FakeCpa : IAsyncDisposable
{
    readonly HttpListener _listener = new();
    public string Url = "";
    public int Status = 200;
    public string Body = "v=0\r\nupstream-answer\r\n";
    public string? Location;
    public string? LastPath, LastAuth, LastAlpha, LastSessionId, LastBody;

    public async Task StartAsync()
    {
        int port;
        var probe = new TcpListener(IPAddress.Loopback, 0);
        probe.Start();
        port = ((IPEndPoint)probe.LocalEndpoint).Port;
        probe.Stop();
        _listener.Prefixes.Add("http://127.0.0.1:" + port + "/");
        _listener.Start();
        Url = "http://127.0.0.1:" + port;
        _ = Task.Run(async () =>
        {
            while (_listener.IsListening)
            {
                HttpListenerContext ctx;
                try { ctx = await _listener.GetContextAsync(); }
                catch { return; }
                Handle(ctx);
            }
        });
    }

    void Handle(HttpListenerContext ctx)
    {
        LastPath = ctx.Request.Url?.AbsolutePath;
        LastAuth = ctx.Request.Headers["Authorization"];
        LastAlpha = ctx.Request.Headers["OpenAI-Alpha"];
        LastSessionId = ctx.Request.Headers["session-id"];
        using var reader = new StreamReader(ctx.Request.InputStream, Encoding.UTF8);
        LastBody = reader.ReadToEnd();
        ctx.Response.StatusCode = Status;
        if (Location is not null) ctx.Response.AddHeader("Location", Location);
        byte[] bytes = Encoding.UTF8.GetBytes(Body);
        ctx.Response.OutputStream.Write(bytes, 0, bytes.Length);
        ctx.Response.Close();
    }

    public ValueTask DisposeAsync()
    {
        try { _listener.Close(); } catch { }
        return ValueTask.CompletedTask;
    }
}

public sealed class ServerTests
{
    [Fact]
    public async Task Relay_mode_returns_answer_and_session_id_from_the_relay()
    {
        var relay = new FakeRelay();
        var server = new SignalingServer(TestConstants.TestBridgeKey, TestConstants.TestCpaKey, "http://127.0.0.1:1", relay);
        var (app, client, _) = await TestServer.StartAsync(server);
        await using var _ = app;

        var response = await client.SendAsync(TestServer.SessionRequest(TestConstants.TestBridgeKey, TestConstants.ValidOffer));
        var bodyText = await response.Content.ReadAsStringAsync();
        Assert.True(response.StatusCode == HttpStatusCode.OK, "status=" + response.StatusCode + " body=" + bodyText);
        using var doc = JsonDocument.Parse(bodyText);
        Assert.Equal("live", doc.RootElement.GetProperty("protocol").GetString());
        Assert.Equal("calls-abc123", doc.RootElement.GetProperty("session").GetProperty("id").GetString());
        var transport = doc.RootElement.GetProperty("transport");
        Assert.Equal("webrtc", transport.GetProperty("type").GetString());
        Assert.Equal("v=0\r\nanswer-from-cpa\r\n", transport.GetProperty("sdp").GetString());
        Assert.StartsWith("v=0", relay.LastOffer);

        var health = await client.GetAsync("/healthz");
        Assert.Equal(HttpStatusCode.OK, health.StatusCode);
        using var healthDoc = JsonDocument.Parse(await health.Content.ReadAsStringAsync());
        Assert.Equal("ok", healthDoc.RootElement.GetProperty("status").GetString());
        Assert.False(healthDoc.RootElement.GetProperty("upstream_checked").GetBoolean());
    }

    [Fact]
    public async Task Auth_and_validation_errors_match_the_go_contract()
    {
        var relay = new FakeRelay();
        var server = new SignalingServer(TestConstants.TestBridgeKey, TestConstants.TestCpaKey, "http://127.0.0.1:1", relay);
        var (app, client, _) = await TestServer.StartAsync(server);
        await using var _ = app;

        var noAuth = await client.SendAsync(TestServer.SessionRequest("", TestConstants.ValidOffer));
        Assert.Equal(HttpStatusCode.Unauthorized, noAuth.StatusCode);
        using (var doc = JsonDocument.Parse(await noAuth.Content.ReadAsStringAsync()))
            Assert.Equal("invalid bridge credential", doc.RootElement.GetProperty("error").GetString());

        var wrongAuth = await client.SendAsync(TestServer.SessionRequest("wrong", TestConstants.ValidOffer));
        Assert.Equal(HttpStatusCode.Unauthorized, wrongAuth.StatusCode);

        var badSdp = await client.SendAsync(TestServer.SessionRequest(TestConstants.TestBridgeKey,
            "{\"transport\":{\"type\":\"webrtc\",\"sdp\":\"not-sdp\"},\"session\":{}}"));
        Assert.Equal(HttpStatusCode.BadRequest, badSdp.StatusCode);

        var truncated = await client.SendAsync(TestServer.SessionRequest(TestConstants.TestBridgeKey,
            "{\"transport\":{\"type\":\"webrtc\",\"sdp\":\"v=0"));
        Assert.Equal(HttpStatusCode.BadRequest, truncated.StatusCode);
        using (var doc = JsonDocument.Parse(await truncated.Content.ReadAsStringAsync()))
            Assert.Equal(JsonValueKind.String, doc.RootElement.GetProperty("error").ValueKind);

        var unknown = await client.GetAsync("/nope");
        Assert.Equal(HttpStatusCode.NotFound, unknown.StatusCode);

        var big = await client.SendAsync(TestServer.SessionRequest(TestConstants.TestBridgeKey,
            "{\"transport\":{\"type\":\"webrtc\",\"sdp\":\"v=0" + new string('x', 600 * 1024) + "\"},\"session\":{}}"));
        Assert.Equal(HttpStatusCode.RequestEntityTooLarge, big.StatusCode);

        using var chunkedRequest = new HttpRequestMessage(HttpMethod.Post, "/v1/live/sessions")
        {
            Content = new UnknownLengthContent(TestConstants.ValidOffer),
        };
        chunkedRequest.Headers.Authorization = new AuthenticationHeaderValue("Bearer", TestConstants.TestBridgeKey);
        var chunkedResponse = await client.SendAsync(chunkedRequest);
        Assert.Equal(HttpStatusCode.BadRequest, chunkedResponse.StatusCode);
    }

}

sealed class UnknownLengthContent(string text) : HttpContent
{
    protected override async Task SerializeToStreamAsync(Stream stream, TransportContext? context)
    {
        await stream.WriteAsync(Encoding.UTF8.GetBytes(text));
        await stream.FlushAsync();
    }
    protected override bool TryComputeLength(out long length) { length = -1; return false; }
}
