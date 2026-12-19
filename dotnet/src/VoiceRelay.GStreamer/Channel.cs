using System.Runtime.InteropServices;
using System.Text;

internal static partial class Gst
{
    const string WebRtc = "libgstwebrtc-1.0.so.0";

    // Local test protocol: byte length on one line, then that many UTF-8 bytes.
    static unsafe void ExchangeChannel(nint peer, nint channel, string offer)
    {
        if (Connect(channel, "on-message-string", &OnMessage, 0, 0, 0) == 0)
            throw new InvalidOperationException("Cannot subscribe to data channel.");
        var bytes = Encoding.UTF8.GetBytes(offer);
        Console.WriteLine(bytes.Length);
        Console.Out.Flush();
        Console.OpenStandardOutput().Write(bytes);
        using var input = Console.OpenStandardInput();
        int size = 0, digit;
        while ((digit = input.ReadByte()) != '\n')
        {
            if (digit is < '0' or > '9' || size > 52428) throw new InvalidOperationException("Invalid SDP length.");
            size = size * 10 + digit - '0';
        }
        if (size is <= 0 or > 524288) throw new InvalidOperationException("Invalid SDP length.");
        var answer = new byte[size];
        input.ReadExactly(answer);
        if (gst_sdp_message_new(out var message) != 0) throw new InvalidOperationException("Cannot allocate SDP.");
        nint description = 0;
        try
        {
            fixed (byte* data = answer)
                if (gst_sdp_message_parse_buffer(data, (uint)size, message) != 0)
                    throw new InvalidOperationException("Cannot parse answer SDP.");
            description = gst_webrtc_session_description_new(3, message);
            if (description == 0) throw new InvalidOperationException("Cannot allocate answer.");
            message = 0;
            WithPromise(p =>
            {
                EmitDescription(peer, "set-remote-description", description, p);
                if (vr_replied(p) == 0) throw new InvalidOperationException("Cannot set remote description.");
                return 0;
            });
            while (input.ReadByte() >= 0) { }
        }
        finally
        {
            if (description != 0) gst_webrtc_session_description_free(description);
            if (message != 0) gst_sdp_message_free(message);
        }
    }

    [UnmanagedCallersOnly]
    static void OnMessage(nint channel, nint utf8, nint unused)
    {
        gst_webrtc_data_channel_send_string_full(channel, utf8, out var error);
        if (error != 0) g_error_free(error);
    }

    [LibraryImport(Sdp)] private static partial int gst_sdp_message_new(out nint message);
    [LibraryImport(Sdp)] private static partial int gst_sdp_message_free(nint message);
    [LibraryImport(Sdp)] private static unsafe partial int gst_sdp_message_parse_buffer(byte* data, uint size, nint message);
    [LibraryImport(WebRtc)] private static partial nint gst_webrtc_session_description_new(int type, nint sdp);
    [LibraryImport(WebRtc)] private static partial int gst_webrtc_data_channel_send_string_full(nint channel, nint text, out nint error);
    [LibraryImport(GObject, EntryPoint="g_signal_connect_data", StringMarshalling=StringMarshalling.Utf8)]
    private static unsafe partial nuint Connect(nint instance, string signal, delegate* unmanaged<nint,nint,nint,void> handler, nint data, nint destroy, int flags);
}
