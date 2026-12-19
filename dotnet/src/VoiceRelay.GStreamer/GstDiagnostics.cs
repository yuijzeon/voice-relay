using System.Runtime.InteropServices;

internal static partial class Gst
{
    const string Core = "libgstreamer-1.0.so.0";
    const string GObject = "libgobject-2.0.so.0";
    const string Sdp = "libgstsdp-1.0.so.0";
    const string GLib = "libglib-2.0.so.0";
    const int Null = 1, Ready = 2, Playing = 4;

    internal static void Run(bool exchange)
    {
        gst_init(0, 0);
        var pipeline = gst_parse_launch("webrtcbin name=peer bundle-policy=max-bundle audiotestsrc is-live=true wave=sine ! audioconvert ! audioresample ! opusenc ! rtpopuspay pt=111 ! application/x-rtp,media=audio,encoding-name=OPUS,clock-rate=48000,payload=111,encoding-params=(string)2 ! peer.", out var error);
        if (error != 0 || pipeline == 0)
        {
            if (pipeline != 0) gst_object_unref(pipeline);
            if (error != 0) g_error_free(error);
            throw new InvalidOperationException("Cannot create GStreamer pipeline; check webrtcbin, appsrc and libnice.");
        }
        nint peer = 0, channel = 0;
        try
        {
            peer = gst_bin_get_by_name(pipeline, "peer");
            if (peer == 0 || gst_element_set_state(pipeline, Ready) == 0)
                throw new InvalidOperationException("WebRTC pipeline could not enter READY.");
            EmitChannel(peer, "create-data-channel", "oai-events", 0, out channel);
            if (channel == 0 || gst_element_set_state(pipeline, Playing) == 0)
                throw new InvalidOperationException("WebRTC data channel or pipeline failed to start.");
            var sink = gst_element_get_static_pad(peer, "sink_0");
            if (sink == 0) throw new InvalidOperationException("Missing Opus input pad.");
            try
            {
                var capsDeadline = System.Diagnostics.Stopwatch.StartNew();
                while (true)
                {
                    var caps = gst_pad_get_current_caps(sink);
                    if (caps != 0) { gst_caps_unref(caps); break; }
                    if (capsDeadline.Elapsed >= TimeSpan.FromSeconds(3)) throw new TimeoutException("No Opus caps on WebRTC input.");
                    Thread.Sleep(10);
                }
            }
            finally { gst_object_unref(sink); }
            var offer = WithPromise(p =>
            {
                EmitDescription(peer, "create-offer", 0, p);
                if (vr_replied(p) == 0) throw new InvalidOperationException("GStreamer did not generate an offer.");
                var result = gst_promise_get_reply(p);
                var value = result == 0 ? 0 : gst_structure_get_value(result, "offer");
                var description = value == 0 ? 0 : g_value_get_boxed(value);
                if (description == 0) throw new InvalidOperationException("GStreamer offer was missing.");
                return WithPromise(set =>
                {
                    EmitDescription(peer, "set-local-description", description, set);
                    return vr_replied(set);
                });
            });
            if (offer == 0) throw new InvalidOperationException("GStreamer did not set its local description.");
            var watch = System.Diagnostics.Stopwatch.StartNew();
            while (watch.Elapsed < TimeSpan.FromSeconds(5))
            {
                GetInt(peer, "ice-gathering-state", out var state, 0);
                if (state == 2)
                {
                    GetDescription(peer, "local-description", out var desc, 0);
                    if (desc == 0) break;
                    try
                    {
                        // GstWebRTCSessionDescription's public struct: enum followed by GstSDPMessage*.
                        var sdp = Marshal.ReadIntPtr(desc, IntPtr.Size);
                        var text = gst_sdp_message_as_text(sdp);
                        try
                        {
                            var offerText = Marshal.PtrToStringUTF8(text) ?? throw new InvalidOperationException("Empty SDP.");
                            if (exchange) ExchangeChannel(peer, channel, offerText);
                            else Console.Write(offerText);
                            return;
                        }
                        finally { g_free(text); }
                    }
                    finally { gst_webrtc_session_description_free(desc); }
                }
                Thread.Sleep(20);
            }
            throw new TimeoutException("GStreamer did not finish ICE gathering.");
        }
        finally
        {
            gst_element_set_state(pipeline, Null);
            if (channel != 0) g_object_unref(channel);
            if (peer != 0) gst_object_unref(peer);
            gst_object_unref(pipeline);
        }
    }

    static int WithPromise(Func<nint, int> run)
    {
        var promise = gst_promise_new();
        try { return run(promise); }
        finally { gst_promise_unref(promise); }
    }

    [LibraryImport(Core, StringMarshalling = StringMarshalling.Utf8)] private static partial nint gst_element_get_static_pad(nint element, string name);
    [LibraryImport(Core)] private static partial nint gst_pad_get_current_caps(nint pad);
    [LibraryImport(Core)] private static partial void gst_caps_unref(nint caps);

    [LibraryImport(Core)] private static partial void gst_init(nint argc, nint argv);
    [LibraryImport(Core, StringMarshalling = StringMarshalling.Utf8)] private static partial nint gst_parse_launch(string pipeline, out nint error);
    [LibraryImport(Core, StringMarshalling = StringMarshalling.Utf8)] private static partial nint gst_bin_get_by_name(nint bin, string name);
    [LibraryImport(Core)] private static partial int gst_element_set_state(nint element, int state);
    [LibraryImport(Core)] private static partial void gst_object_unref(nint obj);
    [LibraryImport(Core)] private static partial nint gst_promise_new();
    [LibraryImport("libvoice-gst.so")] private static partial int vr_replied(nint promise);
    [LibraryImport(Core)] private static partial nint gst_promise_get_reply(nint promise);
    [LibraryImport(Core)] private static partial void gst_promise_unref(nint promise);
    [LibraryImport(Core, StringMarshalling = StringMarshalling.Utf8)] private static partial nint gst_structure_get_value(nint structure, string name);
    [LibraryImport(GObject)] private static partial nint g_value_get_boxed(nint value);
    [LibraryImport(GObject)] private static partial void g_object_unref(nint obj);
    [LibraryImport(GLib)] private static partial void g_error_free(nint error);
    [LibraryImport(GLib)] private static partial void g_free(nint memory);
    [LibraryImport(Sdp)] private static partial nint gst_sdp_message_as_text(nint sdp);
    [LibraryImport("libgstwebrtc-1.0.so.0")] private static partial void gst_webrtc_session_description_free(nint desc);
    // Fixed integer/pointer argument signatures for the Linux x64 GLib varargs ABI.
    [LibraryImport(GObject, EntryPoint="g_signal_emit_by_name", StringMarshalling = StringMarshalling.Utf8)] private static partial void EmitDescription(nint obj, string name, nint description, nint promise);
    [LibraryImport(GObject, EntryPoint="g_signal_emit_by_name", StringMarshalling = StringMarshalling.Utf8)] private static partial void EmitChannel(nint obj, string name, string label, nint options, out nint result);
    [LibraryImport(GObject, EntryPoint="g_object_get", StringMarshalling = StringMarshalling.Utf8)] private static partial void GetInt(nint obj, string name, out int result, nint terminator);
    [LibraryImport(GObject, EntryPoint="g_object_get", StringMarshalling = StringMarshalling.Utf8)] private static partial void GetDescription(nint obj, string name, out nint result, nint terminator);
}
