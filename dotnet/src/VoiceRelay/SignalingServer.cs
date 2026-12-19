// server.cs — HTTP signaling server (mirrors server.go exactly: same JSON
// contract, same status mapping, same protocol names).
using System.Net;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;
using Microsoft.AspNetCore.Builder;
using Microsoft.AspNetCore.Hosting;
using Microsoft.Extensions.Configuration;
using Microsoft.AspNetCore.Http;

namespace VoiceRelay;

public sealed class SignalingServer
{
    public const int MaxBody = 512 * 1024;
    static readonly HashSet<string> CodexVoices = new(StringComparer.Ordinal)
        { "sol", "arbor", "breeze", "cove", "ember", "maple", "spruce", "vale" };

    readonly byte[] _bridgeKey;
    readonly byte[] _cpaKey;
    readonly string _target;
    readonly HttpClient _client;
    readonly IRelay? _relay;
    public SignalingServer(string bridgeKey, string cpaKey, string cpaOrigin, IRelay? relay)
    {
        _bridgeKey = Encoding.UTF8.GetBytes("Bearer " + bridgeKey);
        _cpaKey = Encoding.UTF8.GetBytes("Bearer " + cpaKey);
        _target = cpaOrigin.TrimEnd('/') + "/v1/realtime/calls";
        var handler = new SocketsHttpHandler { UseProxy = false, AllowAutoRedirect = false };
        _client = new HttpClient(handler) { Timeout = Timeout.InfiniteTimeSpan };
        _relay = relay;
    }

    public WebApplication Build(WebApplicationBuilder builder)
    {
        builder.Logging.ClearProviders();
        var app = builder.Build();
        if (_relay is GStreamerRelay gst) app.Lifetime.ApplicationStopping.Register(gst.Dispose);
        app.Run(async ctx =>
        {
            string method = ctx.Request.Method;
            string path = ctx.Request.Path.Value ?? "";
            if (method == "GET" && path == "/healthz")
                await WriteJson(ctx, 200, """{"status":"ok","upstream_checked":false}""");
            else if (method == "POST" && path == "/v1/live/sessions")
                await HandleSession(ctx);
            else
                await WriteJson(ctx, 404, """{"error":"not found"}""");
        });
        return app;
    }

    static async Task WriteJson(HttpContext ctx, int status, string json)
    {
        ctx.Response.StatusCode = status;
        ctx.Response.ContentType = "application/json";
        ctx.Response.Headers["Cache-Control"] = "no-store";
        await ctx.Response.WriteAsync(json);
    }

    async Task HandleSession(HttpContext ctx)
    {
        // Authorization (mirrors hmac.Equal against "Bearer "+bridgeKey).
        string? auth = ctx.Request.Headers["Authorization"];
        if (auth is null || !FixedTimeEquals(auth, _bridgeKey))
        {
            await WriteJson(ctx, 401, """{"error":"invalid bridge credential"}""");
            return;
        }

        // Body size checks (mirrors server.go: Transfer-Encoding, then
        // Content-Length; >maxBody is 413, unreadable/oversize read is 400).
        string? te = ctx.Request.Headers["Transfer-Encoding"];
        long size = ctx.Request.ContentLength ?? -1;
        if ((te is not null && te.ToString().Length > 0) || size <= 0)
        {
            await WriteJson(ctx, 400, """{"error":"invalid body size"}""");
            return;
        }
        if (size > MaxBody)
        {
            await WriteJson(ctx, 413, """{"error":"invalid body size"}""");
            return;
        }

        byte[] body = new byte[MaxBody + 1];
        int total = 0;
        while (total <= MaxBody)
        {
            int read = await ctx.Request.Body.ReadAsync(body.AsMemory(total), ctx.RequestAborted);
            if (read == 0) break;
            total += read;
        }
        if (total > MaxBody)
        {
            await WriteJson(ctx, 400, """{"error":"invalid body size"}""");
            return;
        }

        JsonDocument doc;
        try { doc = JsonDocument.Parse(Encoding.UTF8.GetString(body, 0, total)); }
        catch (JsonException)
        {
            await WriteJson(ctx, 400, """{"error":"invalid WebRTC session offer"}""");
            return;
        }
        using (doc)
        {
            JsonElement root = doc.RootElement;
            string type = TryGetProperty(root, "transport", "type") is { } t && t.ValueKind == JsonValueKind.String ? t.GetString() ?? "" : "";
            string sdp = TryGetProperty(root, "transport", "sdp") is { } s && s.ValueKind == JsonValueKind.String ? s.GetString() ?? "" : "";
            if (type != "webrtc" || !sdp.StartsWith("v=0"))
            {
                await WriteJson(ctx, 400, """{"error":"invalid WebRTC session offer"}""");
                return;
            }

            string callID = Guid.NewGuid().ToString();
            string protocol = _relay is not null ? "live" : "frameless_bidi";
            string answer;
            string sessionID;
            try
            {
                if (_relay is not null)
                {
                    (answer, sessionID) = await _relay.Open(sdp, (localOffer, ct) => ExchangeUpstream(localOffer, callID, root, ct), ctx.RequestAborted);
                }
                else
                {
                    var result = await ExchangeUpstream(sdp, callID, root, ctx.RequestAborted);
                    answer = result.Answer;
                    sessionID = result.SessionID;
                }
            }
            catch (UpstreamException upstream)
            {
                int status = upstream.Status;
                if (status < 400 || status >= 600) status = 502;
                await WriteJson(ctx, status, """{"error":"CPA refused session"}""");
                return;
            }
            catch (Exception)
            {
                await WriteJson(ctx, 502, """{"error":"WebRTC relay setup failed"}""");
                return;
            }
            if (!answer.StartsWith("v=0") || Encoding.UTF8.GetByteCount(answer) > MaxBody)
            {
                await WriteJson(ctx, 502, """{"error":"CPA returned no valid SDP answer"}""");
                return;
            }
            if (!RelaySupport.SessionIDPattern.IsMatch(sessionID)) sessionID = callID;

            var response = new JsonObject
            {
                ["session"] = new JsonObject { ["id"] = sessionID },
                ["transport"] = new JsonObject { ["type"] = "webrtc", ["sdp"] = answer },
                ["protocol"] = protocol,
            };
            await WriteJson(ctx, 200, response.ToJsonString());
        }
    }

    static JsonElement? TryGetProperty(JsonElement element, string name, string child = "")
    {
        if (element.ValueKind != JsonValueKind.Object || !element.TryGetProperty(name, out JsonElement value)) return null;
        if (child.Length > 0)
        {
            if (value.ValueKind != JsonValueKind.Object || !value.TryGetProperty(child, out value)) return null;
        }
        return value;
    }

    static bool FixedTimeEquals(string left, byte[] right)
    {
        byte[] leftBytes = Encoding.UTF8.GetBytes(left);
        return CryptographicOperations.FixedTimeEquals(leftBytes, right);
    }

    // ExchangeUpstream mirrors server.go's exchangeUpstream: build the CPA
    // session request, POST it, parse the answer SDP and Location header.
    async Task<UpstreamResult> ExchangeUpstream(string localOffer, string callID, JsonElement root, CancellationToken ct)
    {
        var upstreamSession = new JsonObject
        {
            ["model"] = "gpt-live-1.1-codex",
            ["delegation"] = new JsonObject { ["type"] = "client" },
        };
        if (TryGetProperty(root, "session", "instructions") is { } instr && instr.ValueKind == JsonValueKind.String)
            upstreamSession["instructions"] = instr.GetString();
        if (TryGetProperty(root, "session", "input") is { } input && input.ValueKind == JsonValueKind.Array &&
            input.GetArrayLength() > 0)
            upstreamSession["initial_items"] = JsonNode.Parse(input.GetRawText());
        if (TryGetProperty(TryGetProperty(root, "session") is { } sess && sess.ValueKind == JsonValueKind.Object ? sess : default, "audio", "output") is { } outp &&
            outp.ValueKind == JsonValueKind.Object && TryGetProperty(outp, "voice") is { } voiceEl && voiceEl.ValueKind == JsonValueKind.String)
        {
            string voice = voiceEl.GetString() ?? "";
            if (CodexVoices.Contains(voice))
                upstreamSession["audio"] = new JsonObject { ["output"] = new JsonObject { ["voice"] = voice } };
        }
        var payload = new JsonObject { ["sdp"] = localOffer, ["session"] = upstreamSession };

        using var request = new HttpRequestMessage(HttpMethod.Post, _target)
        {
            Content = new StringContent(payload.ToJsonString(), Encoding.UTF8, "application/json"),
        };
        request.Headers.TryAddWithoutValidation("OpenAI-Alpha", "quicksilver=v2");
        request.Headers.TryAddWithoutValidation("session-id", callID);
        request.Headers.TryAddWithoutValidation("thread-id", callID);
        request.Headers.TryAddWithoutValidation("x-session-id", callID);
        request.Headers.TryAddWithoutValidation("Authorization", Encoding.UTF8.GetString(_cpaKey));

        // ResponseHeadersRead stops HttpClient's own timeout at the headers.
        using var deadline = CancellationTokenSource.CreateLinkedTokenSource(ct);
        deadline.CancelAfter(TimeSpan.FromSeconds(22));
        using var response = await _client.SendAsync(request, HttpCompletionOption.ResponseHeadersRead, deadline.Token);
        int statusCode = (int)response.StatusCode;
        byte[] data;
        await using (var stream = await response.Content.ReadAsStreamAsync(deadline.Token))
        {
            using var ms = new MemoryStream();
            var buffer = new byte[8192];
            while (ms.Length <= MaxBody)
            {
                int read = await stream.ReadAsync(buffer, deadline.Token);
                if (read == 0) break;
                ms.Write(buffer, 0, read);
            }
            data = ms.ToArray();
        }
        if (statusCode < 200 || statusCode >= 300) throw new UpstreamException(statusCode);
        if (data.Length > MaxBody) throw new UpstreamException(statusCode);
        string answer = Encoding.UTF8.GetString(data);
        string id = "";
        if (response.Headers.Location is { } location)
        {
            string locationText = location.ToString();
            string[] parts = locationText.TrimEnd('/').Split('/');
            id = parts[parts.Length - 1];
        }
        if (!answer.StartsWith("v=0")) throw new InvalidOperationException("invalid upstream SDP");
        return new UpstreamResult(answer, id);
    }
}
