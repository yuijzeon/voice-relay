using Microsoft.AspNetCore.Builder;
using VoiceRelay;

if (args is ["--offer"] or ["--channel"])
{
    Gst.Run(args is ["--channel"]);
    return;
}
var builder = WebApplication.CreateBuilder(args);
var config = builder.Configuration;
string? Get(string name) => Environment.GetEnvironmentVariable(name) ?? config[name];

string? secretDir = Get("VOICE_SECRET_DIR");
string ReadCredential(string variable, string filename)
{
    string value = Get(variable) ?? "";
    if (value.Length != 0 || string.IsNullOrEmpty(secretDir)) return value;
    string path = Path.Combine(secretDir, filename);
    return File.Exists(path) ? File.ReadAllText(path).Trim() : "";
}

string bridgeKey = ReadCredential("VOICE_BRIDGE_KEY", "bridge_key");
string cpaKey = ReadCredential("VOICE_CPA_KEY", "cpa_key");
string? credentialError = null;
if (bridgeKey.Length < 32)
    credentialError = "Configure bridge_key or VOICE_BRIDGE_KEY (at least 32 characters).";
else if (cpaKey.Length == 0)
    credentialError = "Configure cpa_key or VOICE_CPA_KEY.";
else if (bridgeKey == cpaKey)
    credentialError = "The bridge and CPA credentials must differ.";
if (credentialError is not null)
{
    Console.Error.WriteLine("voice-relay: " + credentialError + " For secret files, set VOICE_SECRET_DIR. Start this service from a terminal to see diagnostics.");
    Environment.ExitCode = 2;
    return;
}

string host = Get("VOICE_HOST") ?? "127.0.0.1";
int port = int.TryParse(Get("VOICE_PORT"), out int configuredPort) ? configuredPort : 8346;
string cpaOrigin = Get("CPA_ORIGIN") ?? "http://127.0.0.1:8317";
string iceIP = Get("VOICE_CLIENT_ICE_IP") ?? "";
string mode = Get("VOICE_MODE") ?? "live";
IRelay? relay = mode == "live" ? new GStreamerRelay(iceIP) : null;
var server = new SignalingServer(bridgeKey, cpaKey, cpaOrigin, relay);
var app = server.Build(builder);
app.Urls.Add("http://" + host + ":" + port);
Log.Info("voice-relay: listening on " + host + ":" + port + " (protocol " + (relay is null ? "frameless_bidi" : "live") + ")");
await app.RunAsync();

public partial class Program { }
