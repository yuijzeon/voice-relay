using System.Runtime.InteropServices;
using System.Text;
using VoiceRelay;

sealed partial class GStreamerRelay : IRelay, IDisposable
{
    static readonly SemaphoreSlim Slots = new(4, 4);
    readonly string iceIP;
    readonly CancellationTokenSource stopping = new();
    public void Dispose() => stopping.Cancel();

    public GStreamerRelay(string iceIP)
    {
        this.iceIP = iceIP;
        vr_init();
        if (vr_ready() == 0) throw new InvalidOperationException("Required GStreamer WebRTC plugins are missing.");
    }

    public async Task<(string Answer, string SessionID)> Open(string offer, Exchange exchange, CancellationToken ct)
    {
        using var linked = CancellationTokenSource.CreateLinkedTokenSource(ct, stopping.Token);
        ct = linked.Token;
        int pt = OpusPayload(offer);
        if (!await Slots.WaitAsync(0, ct)) throw new InvalidOperationException("voice relay busy");
        nint relay = 0;
        bool handedOff = false;
        try
        {
            relay = vr_new(pt);
            if (relay == 0) throw new InvalidOperationException("Cannot start GStreamer relay.");
            Ensure(vr_remote(relay, 0, offer, 1), "phone offer");
            Ensure(vr_local(relay, 1, 1), "CPA offer");
            var upstream = await exchange(await Local(relay, 1, ct), ct);
            if (OpusPayload(upstream.Answer) != 111) throw new InvalidOperationException("Unexpected CPA Opus payload type.");
            Ensure(vr_remote(relay, 1, upstream.Answer, 0), "CPA answer");
            Ensure(vr_local(relay, 0, 0), "phone answer");
            var answer = await Local(relay, 0, ct);
            if (OpusPayload(answer) != pt) throw new InvalidOperationException("Unexpected phone Opus payload type.");
            if (iceIP.Length != 0) answer = RelaySupport.FilterIceCandidates(answer, iceIP);
            var active = relay;
            _ = Task.Factory.StartNew(() => Pump(active, stopping.Token), CancellationToken.None, TaskCreationOptions.LongRunning, TaskScheduler.Default);
            handedOff = true;
            return (answer, upstream.SessionID);
        }
        finally
        {
            if (!handedOff) { vr_free(relay); Slots.Release(); }
        }
    }

    static int OpusPayload(string sdp)
    {
        bool audio = false;
        foreach (var raw in sdp.Split('\n'))
        {
            var line = raw.TrimEnd('\r');
            if (line.StartsWith("m=", StringComparison.Ordinal)) audio = line.StartsWith("m=audio ", StringComparison.Ordinal);
            if (!audio || !line.StartsWith("a=rtpmap:", StringComparison.Ordinal)) continue;
            var parts = line.AsSpan(9);
            int separator = parts.IndexOf(' ');
            if (separator > 0 && parts[(separator + 1)..].Equals("opus/48000/2", StringComparison.OrdinalIgnoreCase)
                && int.TryParse(parts[..separator], out int pt) && pt is >= 96 and <= 127) return pt;
        }
        throw new InvalidOperationException("SDP has no supported Opus payload type.");
    }

    static void Ensure(int ok, string stage)
    {
        if (ok == 0) throw new InvalidOperationException("GStreamer failed at " + stage);
    }

    static async Task<string> Local(nint relay, int leg, CancellationToken ct)
    {
        var start = System.Diagnostics.Stopwatch.StartNew();
        while (start.Elapsed < TimeSpan.FromSeconds(5))
        {
            ct.ThrowIfCancellationRequested();
            var text = vr_sdp(relay, leg);
            if (text != 0)
            {
                try { return Marshal.PtrToStringUTF8(text) ?? throw new InvalidOperationException("Empty SDP."); }
                finally { vr_string_free(text); }
            }
            await Task.Delay(20, ct);
        }
        throw new TimeoutException("GStreamer ICE gathering timed out.");
    }

    internal static bool ConnectionExpired(int phone, int cpa, TimeSpan age, ref TimeSpan? unhealthySince)
    {
        if (phone >= 4 || cpa >= 4) return true;
        if (phone == 2 && cpa == 2)
        {
            unhealthySince = null;
            return false;
        }
        return age - (unhealthySince ??= age) >= TimeSpan.FromSeconds(30);
    }

    static void Pump(nint relay, CancellationToken stopping)
    {
        int closed = 0;
        var phone = new Control(relay, 0);
        var cpa = new Control(relay, 1);
        var session = new VoiceSession(() => Volatile.Write(ref closed, 1));
        session.BindControl(phone, downstream: true);
        session.BindControl(cpa, downstream: false);
        int cpaConnected = 0;
        session.StartWatchdog(() => Volatile.Read(ref cpaConnected) != 0);
        var elapsed = System.Diagnostics.Stopwatch.StartNew();
        TimeSpan? unhealthySince = null;
        try
        {
            while (!stopping.IsCancellationRequested && Volatile.Read(ref closed) == 0 && elapsed.Elapsed < TimeSpan.FromHours(2))
            {
                int phoneState = vr_state(relay, 0), cpaState = vr_state(relay, 1);
                Volatile.Write(ref cpaConnected, cpaState == 2 ? 1 : 0);
                if (ConnectionExpired(phoneState, cpaState, elapsed.Elapsed, ref unhealthySince)) break;
                int result = vr_event(relay, out int leg, out nint text, 50);
                if (result < 0) break;
                if (result == 0) continue;
                if (text == 0) session.Flush(leg == 0);
                else
                {
                    try { session.HandleMessage(leg == 0, Encoding.UTF8.GetBytes(Marshal.PtrToStringUTF8(text) ?? "")); }
                    finally { vr_string_free(text); }
                }
            }
        }
        catch (Exception ex) { Log.Warn("GStreamer session stopped: " + ex.GetType().Name); }
        finally { session.Close(); vr_free(relay); Slots.Release(); }
    }

    sealed class Control(nint relay, int index) : IControlChannel
    {
        public bool IsOpen => vr_open(relay, index) != 0;
        public void SendText(string text) => Ensure(vr_send(relay, index, text), "data channel send");
    }

    const string Lib = "libvoice-gst.so";
    [LibraryImport(Lib)] private static partial void vr_init();
    [LibraryImport(Lib)] private static partial int vr_ready();
    [LibraryImport(Lib)] private static partial nint vr_new(int pt);
    [LibraryImport(Lib)] private static partial void vr_free(nint relay);
    [LibraryImport(Lib, StringMarshalling=StringMarshalling.Utf8)] private static partial int vr_remote(nint relay, int leg, string sdp, int offer);
    [LibraryImport(Lib)] private static partial int vr_local(nint relay, int leg, int offer);
    [LibraryImport(Lib)] private static partial nint vr_sdp(nint relay, int leg);
    [LibraryImport(Lib)] private static partial int vr_state(nint relay, int leg);
    [LibraryImport(Lib)] private static partial int vr_open(nint relay, int leg);
    [LibraryImport(Lib, StringMarshalling=StringMarshalling.Utf8)] private static partial int vr_send(nint relay, int leg, string text);
    [LibraryImport(Lib)] private static partial int vr_event(nint relay, out int leg, out nint text, uint timeoutMs);
    [LibraryImport(Lib)] private static partial void vr_string_free(nint text);
}
