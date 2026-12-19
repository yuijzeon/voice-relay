using System.Text.Json.Serialization;

[JsonSourceGenerationOptions(PropertyNamingPolicy = JsonKnownNamingPolicy.SnakeCaseLower)]
[JsonSerializable(typeof(HealthResponse))]
[JsonSerializable(typeof(ErrorResponse))]
[JsonSerializable(typeof(SessionResponse))]
[JsonSerializable(typeof(UpstreamRequest))]
internal partial class RelayJsonContext : JsonSerializerContext;

internal sealed record HealthResponse(string Status, bool UpstreamChecked);
internal sealed record ErrorResponse(string Error);
internal sealed record SessionResponse(SessionInfo Session, TransportInfo Transport, string Protocol);
internal sealed record SessionInfo(string Id);
internal sealed record TransportInfo(string Type, string Sdp);
internal sealed record UpstreamRequest(string Sdp, Dictionary<string, object?> Session);
