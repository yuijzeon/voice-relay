// Run with `dotnet run --project GStreamerLifecycle.csproj`.
TimeSpan? since = null;
void Check(int phone, int cpa, int seconds, bool expired)
{
    if (GStreamerRelay.ConnectionExpired(phone, cpa, TimeSpan.FromSeconds(seconds), ref since) != expired)
        throw new Exception($"Unexpected expiration at {seconds}s (states {phone}, {cpa}).");
}

Check(0, 1, 0, false);
Check(0, 1, 29, false);
Check(0, 1, 30, true);
since = null;
Check(2, 2, 60, false);
Check(3, 2, 61, false);
Check(3, 2, 90, false);
Check(2, 2, 90, false);
Check(2, 3, 91, false);
Check(2, 3, 120, false);
Check(2, 3, 121, true);
Check(4, 2, 122, true);
Check(2, 5, 122, true);
