using System.Reflection;
using System.Text;
using VoiceRelay;
using Xunit;

namespace VoiceRelay.Tests;

public sealed class WatchdogTests
{
    sealed class Clock : TimeProvider
    {
        long timestamp;
        public override long TimestampFrequency => TimeSpan.TicksPerSecond;
        public override long GetTimestamp() => timestamp;
        public void Advance(int seconds) => timestamp += TimeSpan.FromSeconds(seconds).Ticks;
    }

    [Theory]
    [InlineData(false, 30)]
    [InlineData(true, 10)]
    public void Watchdog_counts_from_event_not_session_creation(bool afterUpdate, int seconds)
    {
        var time = new Clock();
        var isExpired = typeof(VoiceSession).GetMethod("HasExpired", BindingFlags.Instance | BindingFlags.NonPublic);
        Assert.NotNull(isExpired);
        var session = new VoiceSession(clock: time);
        time.Advance(90);
        session.HandleMessage(true, Encoding.UTF8.GetBytes("{\"type\":\"response.audio.done\"}"));
        if (afterUpdate)
        {
            time.Advance(20);
            session.HandleMessage(false, Encoding.UTF8.GetBytes("{\"type\":\"session.update\"}"));
        }
        time.Advance(seconds - 1);
        Assert.False((bool)isExpired.Invoke(session, null)!);
        time.Advance(1);
        Assert.True((bool)isExpired.Invoke(session, null)!);
    }
}
