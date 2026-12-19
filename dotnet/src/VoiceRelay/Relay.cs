// relay.cs — shared relay contracts (mirrors the Go relay's public surface).
using System.Text.RegularExpressions;

namespace VoiceRelay;

public sealed class UpstreamException : Exception
{
    public int Status { get; }
    public UpstreamException(int status) : base("upstream returned status " + status) { Status = status; }
}

public sealed record UpstreamResult(string Answer, string SessionID);

public delegate Task<UpstreamResult> Exchange(string localOffer, CancellationToken ct);

public interface IRelay
{
    Task<(string Answer, string SessionID)> Open(string offer, Exchange exchange, CancellationToken ct);
}

public interface IControlChannel
{
    bool IsOpen { get; }
    void SendText(string payload);
}

public static partial class RelaySupport
{
    [GeneratedRegex("^[A-Za-z0-9_-]{1,128}$")]
    public static partial Regex SessionIDPattern { get; }

    // filterICECandidates keeps only candidates bound to the given IP
    // (mirrors relay.go). Throws when no candidate matches.
    public static string FilterIceCandidates(string sdp, string ip)
    {
        var lines = sdp.Split("\r\n");
        bool found = false;
        var kept = new List<string>(lines.Length);
        foreach (var line in lines)
        {
            if (line.StartsWith("a=candidate:", StringComparison.Ordinal))
            {
                var fields = line.Split(' ', StringSplitOptions.RemoveEmptyEntries);
                if (fields.Length > 4 && fields[4] == ip)
                {
                    found = true;
                    kept.Add(line);
                }
                continue;
            }
            kept.Add(line);
        }
        if (!found) throw new InvalidOperationException("private ICE candidate not found");
        return string.Join("\r\n", kept);
    }
}

public static class Log
{
    public static void Info(string message) =>
        Console.Error.WriteLine($"{DateTime.UtcNow:yyyy-MM-dd HH:mm:ss.fff} [voice-relay] {message}");
    public static void Warn(string message) =>
        Console.Error.WriteLine($"{DateTime.UtcNow:yyyy-MM-dd HH:mm:ss.fff} [voice-relay] WARN {message}");
}
