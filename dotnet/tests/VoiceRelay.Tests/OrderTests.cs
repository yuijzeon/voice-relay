// order_test parity — mirrors go/order_test.go: same-direction concurrent
// sends must not invert on the wire; the opposite direction stays
// independent of a slow send.
using Xunit;
using VoiceRelay;

namespace VoiceRelay.Tests;

sealed class OrderChannel : IControlChannel
{
    readonly object _mu = new();
    readonly List<string> _started = new();
    readonly List<string> _sent = new();
    readonly TaskCompletionSource _first = new(TaskCreationOptions.RunContinuationsAsynchronously);
    readonly TaskCompletionSource _gate = new(TaskCreationOptions.RunContinuationsAsynchronously);
    readonly bool _blockFirst;
    int _once;

    public OrderChannel(bool blockFirst) { _blockFirst = blockFirst; }

    public bool IsOpen => true;

    public void SendText(string payload)
    {
        bool isFirst;
        lock (_mu) { _started.Add(payload); isFirst = _started.Count == 1; }
        if (isFirst && _blockFirst)
        {
            if (Interlocked.Exchange(ref _once, 1) == 0) _first.TrySetResult();
            _gate.Task.Wait(TimeSpan.FromSeconds(5));
        }
        lock (_mu) _sent.Add(payload);
    }

    public Task FirstStarted => _first.Task;
    public void Release() => _gate.TrySetResult();
    public IReadOnlyList<string> Sent { get { lock (_mu) return _sent.ToList(); } }
}

public sealed class OrderTests
{
    [Fact]
    public async Task Same_direction_sends_keep_their_order_while_an_opposite_send_stays_free()
    {
        var down = new OrderChannel(blockFirst: true);
        var up = new OrderChannel(blockFirst: false);
        var session = new VoiceSession();
        session.BindControl(down, downstream: true);
        session.BindControl(up, downstream: false);

        // First downstream send goes in flight and blocks inside SendText.
        _ = Task.Run(() => session.Enqueue(true, "A"));
        var started = await Task.WhenAny(down.FirstStarted, Task.Delay(TimeSpan.FromSeconds(5)));
        Assert.Same(down.FirstStarted, started);

        // A concurrent same-direction enqueue must not overtake A on the wire.
        _ = Task.Run(() => session.Enqueue(true, "B"));
        await Task.Delay(250);

        // The opposite direction must stay unblocked while A is in flight.
        var upTask = Task.Run(() => session.Enqueue(false, "C"));
        var finished = await Task.WhenAny(upTask, Task.Delay(TimeSpan.FromSeconds(5)));
        Assert.Same(upTask, finished);
        await upTask;

        down.Release(); // release A
        await WaitUntil(async () => down.Sent.Count >= 2, TimeSpan.FromSeconds(5));
        await WaitUntil(async () => up.Sent.Count >= 1, TimeSpan.FromSeconds(5));

        var got = down.Sent;
        Assert.Equal(2, got.Count);
        Assert.Equal("A", got[0]);
        Assert.Equal("B", got[1]);
        Assert.Equal(new[] { "C" }, up.Sent);
    }

    static async Task WaitUntil(Func<Task<bool>> condition, TimeSpan timeout)
    {
        var deadline = DateTime.UtcNow + timeout;
        while (DateTime.UtcNow < deadline)
        {
            if (await condition()) return;
            await Task.Delay(5);
        }
        throw new TimeoutException("condition not met within " + timeout);
    }
}
