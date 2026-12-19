using System.Text;
using System.Text.Json.Nodes;

namespace VoiceRelay;

public sealed class VoiceSession
{
    readonly object gate = new();
    readonly Action? onClosed;
    readonly TimeProvider clock;
    // Both fields are protected by gate: the timestamp and timeout move together.
    long eventAt;
    int timeoutSeconds;
    readonly Queue<string> phoneQueue = new();
    readonly Queue<string> cpaQueue = new();
    readonly object phoneSend = new(), cpaSend = new();
    long closed;
    IControlChannel? phoneChannel, cpaChannel;
    Timer? watchdog;
    Func<bool>? isCpaConnected;
    public long RtpFromPhone;
    public long RtpFromCpa;

    public VoiceSession(Action? onClosed = null, TimeProvider? clock = null)
    {
        this.onClosed = onClosed;
        this.clock = clock ?? TimeProvider.System;
    }

    public void BindControl(IControlChannel channel, bool downstream)
    {
        lock (gate)
        {
            if (downstream) phoneChannel = channel;
            else cpaChannel = channel;
        }
    }

    public void StartWatchdog(Func<bool> isCpaConnected)
    {
        lock (gate)
        {
            if (Interlocked.Read(ref closed) != 0 || watchdog is not null) return;
            this.isCpaConnected = isCpaConnected;
            watchdog = new Timer(_ => Check(), null, TimeSpan.FromSeconds(3), TimeSpan.FromSeconds(3));
        }
    }

    public void HandleMessage(bool downstream, byte[] data)
    {
        if (data is null || data.Length == 0 || data.Length > 1024 * 1024 || Interlocked.Read(ref closed) != 0) return;
        JsonNode? root;
        try { root = JsonNode.Parse(data); }
        catch (System.Text.Json.JsonException) { return; }
        if (root is not JsonObject obj)
        {
            Log.Warn("[voice-diag] non-object json dir=" + Downstream(downstream));
            return;
        }

        var type = EventTranslator.GetString(obj, "type");
        if ((downstream && type == "response.audio.done") || (!downstream && type == "session.update"))
        {
            lock (gate)
            {
                var nextTimeout = timeoutSeconds switch
                {
                    0 when downstream => 30,
                    30 when !downstream => 10,
                    _ => timeoutSeconds,
                };
                if (nextTimeout != timeoutSeconds)
                {
                    eventAt = clock.GetTimestamp();
                    timeoutSeconds = nextTimeout;
                }
            }
        }
        if (downstream)
        {
            var (events, changed) = EventTranslator.EncodeWithChanged(obj);
            foreach (var item in events)
                Enqueue(false, changed ? item.ToJsonString() : Encoding.UTF8.GetString(data));
            if (type == "session.close") _ = CloseAfterAsync();
        }
        else
        {
            var item = EventTranslator.DecodeWithChanged(obj, out bool changed);
            Enqueue(true, changed ? item.ToJsonString() : Encoding.UTF8.GetString(data));
        }
    }

    async Task CloseAfterAsync()
    {
        await Task.Delay(500).ConfigureAwait(false);
        Close();
    }

    public void Enqueue(bool downstream, string payload)
    {
        lock (gate)
        {
            if (Interlocked.Read(ref closed) != 0) return;
            var queue = downstream ? phoneQueue : cpaQueue;
            if (queue.Count >= 128) queue.Dequeue();
            queue.Enqueue(payload);
        }
        Drain(downstream);
    }

    void Drain(bool downstream)
    {
        lock (downstream ? phoneSend : cpaSend)
        {
            while (true)
            {
                IControlChannel? channel;
                string payload;
                lock (gate)
                {
                    channel = downstream ? phoneChannel : cpaChannel;
                    var queue = downstream ? phoneQueue : cpaQueue;
                    if (Interlocked.Read(ref closed) != 0 || channel is null || !channel.IsOpen || queue.Count == 0) return;
                    payload = queue.Dequeue();
                }
                try { channel.SendText(payload); }
                catch (Exception ex) { Log.Warn("[voice-diag] send dir=" + Downstream(downstream) + ": " + ex.Message); return; }
            }
        }
    }

    public void Flush(bool downstream) => Drain(downstream);

    public void Close()
    {
        if (Interlocked.Exchange(ref closed, 1) != 0) return;
        lock (gate)
        {
            watchdog?.Dispose();
            phoneQueue.Clear();
            cpaQueue.Clear();
        }
        Log.Info("[voice-diag] session=closed rtp_from_phone=" + Interlocked.Read(ref RtpFromPhone) + " rtp_from_cpa=" + Interlocked.Read(ref RtpFromCpa));
        onClosed?.Invoke();
    }

    void Check()
    {
        if (Interlocked.Read(ref closed) != 0) return;
        // Peer failure is handled by the connection-state callbacks on both legs.
        if (isCpaConnected?.Invoke() == true && HasExpired()) Close();
    }

    bool HasExpired()
    {
        lock (gate)
            return timeoutSeconds != 0 && clock.GetElapsedTime(eventAt) >= TimeSpan.FromSeconds(timeoutSeconds);
    }

    static string Downstream(bool downstream) => downstream ? "cpa_to_phone" : "phone_to_cpa";
}
