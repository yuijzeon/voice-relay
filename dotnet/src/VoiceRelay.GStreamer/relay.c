#define GST_USE_UNSTABLE_API
#include <gst/gst.h>
#include <gst/app/gstappsrc.h>
#include <gst/app/gstappsink.h>
#include <gst/webrtc/webrtc.h>
#include <gst/rtp/rtp.h>

/* Typed wrappers around GObject signals and native streaming callbacks. */
typedef struct relay Relay;
typedef struct { Relay *relay; int index, pt; GstElement *pc, *input, *output; GstWebRTCDataChannel *dc; } Leg;
struct relay { GstElement *pipeline; Leg legs[2]; GMutex lock; GAsyncQueue *events; gint stopping, closed; };
typedef struct { int index; gchar *text; } Event;
static void free_event(gpointer p) { Event *e = p; g_free(e->text); g_free(e); }
static void event(Leg *leg, const gchar *text) {
    if (g_atomic_int_get(&leg->relay->stopping) || (text && strlen(text) > 1024*1024)) return;
    GAsyncQueue *q = leg->relay->events;
    g_async_queue_lock(q);
    if (g_async_queue_length_unlocked(q) < 256) {
        Event *e = g_new(Event, 1); e->index = leg->index; e->text = g_strdup(text);
        g_async_queue_push_unlocked(q, e);
    }
    g_async_queue_unlock(q);
}
static void on_text(GstWebRTCDataChannel *ch, gchar *text, Leg *leg) { (void)ch; event(leg, text); }
static void on_open(GstWebRTCDataChannel *ch, Leg *leg) { (void)ch; event(leg, NULL); }
static void on_close(GstWebRTCDataChannel *ch, Leg *leg) { (void)ch; g_atomic_int_set(&leg->relay->closed, 1); }
static void bind_channel(GstElement *pc, GstWebRTCDataChannel *ch, Leg *leg) {
    (void)pc;
    gchar *label = NULL; g_object_get(ch, "label", &label, NULL);
    gboolean wanted = g_strcmp0(label, "oai-events") == 0; g_free(label);
    if (!wanted) return;
    g_mutex_lock(&leg->relay->lock);
    if (!leg->dc && !g_atomic_int_get(&leg->relay->stopping)) {
        leg->dc = g_object_ref(ch);
        g_signal_connect(ch, "on-message-string", G_CALLBACK(on_text), leg);
        g_signal_connect(ch, "on-open", G_CALLBACK(on_open), leg);
        g_signal_connect(ch, "on-close", G_CALLBACK(on_close), leg);
        on_open(ch, leg);
    }
    g_mutex_unlock(&leg->relay->lock);
}
static void prepare(GstElement *pc, GstWebRTCDataChannel *ch, gboolean local, Leg *leg) {
    if (!local) bind_channel(pc, ch, leg);
}
static void incoming_pad(GstElement *pc, GstPad *pad, Leg *leg) {
    (void)pc;
    if (GST_PAD_DIRECTION(pad) != GST_PAD_SRC) return;
    GstPad *sink = gst_element_get_static_pad(leg->output, "sink");
    if (!gst_pad_is_linked(sink)) gst_pad_link(pad, sink);
    gst_object_unref(sink);
}
static GstFlowReturn packet(GstAppSink *sink, Leg *leg) {
    GstSample *sample = gst_app_sink_pull_sample(sink);
    if (!sample) return GST_FLOW_OK;
    Leg *dest = &leg->relay->legs[1-leg->index];
    GstBuffer *buf = gst_buffer_copy_deep(gst_sample_get_buffer(sample));
    gst_sample_unref(sample);
    GstRTPBuffer rtp = GST_RTP_BUFFER_INIT;
    if (!buf || !gst_rtp_buffer_map(buf, GST_MAP_READWRITE, &rtp)) { if (buf) gst_buffer_unref(buf); return GST_FLOW_OK; }
    if (gst_rtp_buffer_get_payload_type(&rtp) != leg->pt) { gst_rtp_buffer_unmap(&rtp); gst_buffer_unref(buf); return GST_FLOW_OK; }
    gst_rtp_buffer_remove_extension_data(&rtp);
    gst_rtp_buffer_set_payload_type(&rtp, dest->pt);
    gst_rtp_buffer_unmap(&rtp);
    GST_BUFFER_PTS(buf) = GST_CLOCK_TIME_NONE; GST_BUFFER_DTS(buf) = GST_CLOCK_TIME_NONE;
    if (!g_atomic_int_get(&leg->relay->stopping)) gst_app_src_push_buffer(GST_APP_SRC(dest->input), buf);
    else gst_buffer_unref(buf);
    return GST_FLOW_OK;
}
void vr_free(Relay *r) {
    if (!r) return;
    g_atomic_int_set(&r->stopping, 1);
    gst_element_set_state(r->pipeline, GST_STATE_NULL);
    for (int i=0;i<2;i++) if (r->legs[i].dc) g_object_unref(r->legs[i].dc);
    gst_object_unref(r->pipeline); g_async_queue_unref(r->events); g_mutex_clear(&r->lock); g_free(r);
}
void vr_init(void) { gst_init(NULL, NULL); }
int vr_ready(void) {
    const char *plugins[] = {"webrtcbin", "appsrc", "appsink", "nicesrc", "dtlssrtpenc", "sctpenc"};
    for (unsigned i=0;i<G_N_ELEMENTS(plugins);i++) { GstElementFactory *f = gst_element_factory_find(plugins[i]); if (!f) return 0; gst_object_unref(f); }
    return 1;
}
static gboolean make_leg(Relay *r, int index, int pt) {
    Leg *leg = &r->legs[index]; leg->relay = r; leg->index = index; leg->pt = pt;
    leg->pc = gst_element_factory_make("webrtcbin", NULL);
    leg->input = gst_element_factory_make("appsrc", NULL);
    leg->output = gst_element_factory_make("appsink", NULL);
    if (!leg->pc || !leg->input || !leg->output) {
        if (leg->pc) gst_object_unref(leg->pc);
        if (leg->input) gst_object_unref(leg->input);
        if (leg->output) gst_object_unref(leg->output);
        return FALSE;
    }
    gst_bin_add_many(GST_BIN(r->pipeline), leg->pc, leg->input, leg->output, NULL);
    g_object_set(leg->pc, "bundle-policy", GST_WEBRTC_BUNDLE_POLICY_MAX_BUNDLE, "latency", 40u, NULL);
    GstCaps *caps = gst_caps_new_simple("application/x-rtp", "media", G_TYPE_STRING, "audio", "encoding-name", G_TYPE_STRING, "OPUS", "clock-rate", G_TYPE_INT, 48000, "payload", G_TYPE_INT, pt, "encoding-params", G_TYPE_STRING, "2", NULL);
    g_object_set(leg->input, "caps", caps, "is-live", TRUE, "format", GST_FORMAT_TIME, "do-timestamp", TRUE, "max-buffers", (guint64)64, "leaky-type", GST_APP_LEAKY_TYPE_DOWNSTREAM, NULL);
    g_object_set(leg->output, "async", FALSE, "sync", FALSE, "emit-signals", TRUE, "max-buffers", 32u, "drop", TRUE, NULL);
    GstPad *src = gst_element_get_static_pad(leg->input, "src"), *sink = gst_element_request_pad_simple(leg->pc, "sink_%u");
    gboolean linked = sink && gst_pad_link(src, sink) == GST_PAD_LINK_OK;
    if (linked) {
        GstWebRTCRTPTransceiver *transceiver = NULL;
        g_object_get(sink, "transceiver", &transceiver, NULL);
        if (transceiver) { g_object_set(transceiver, "codec-preferences", caps, "direction", GST_WEBRTC_RTP_TRANSCEIVER_DIRECTION_SENDRECV, NULL); gst_object_unref(transceiver); }
        else linked = FALSE;
    }
    gst_caps_unref(caps); gst_object_unref(src); if (sink) gst_object_unref(sink);
    g_signal_connect(leg->pc, "pad-added", G_CALLBACK(incoming_pad), leg);
    g_signal_connect(leg->pc, "prepare-data-channel", G_CALLBACK(prepare), leg);
    g_signal_connect(leg->pc, "on-data-channel", G_CALLBACK(bind_channel), leg);
    g_signal_connect(leg->output, "new-sample", G_CALLBACK(packet), leg);
    return linked;
}
Relay *vr_new(int phone_pt) {
    Relay *r = g_new0(Relay, 1);
    r->pipeline = gst_pipeline_new(NULL); r->events = g_async_queue_new_full(free_event); g_mutex_init(&r->lock);
    if (!make_leg(r, 0, phone_pt) || !make_leg(r, 1, 111) || gst_element_set_state(r->pipeline, GST_STATE_READY) == GST_STATE_CHANGE_FAILURE) goto fail;
    GstWebRTCDataChannel *ch = NULL;
    g_signal_emit_by_name(r->legs[1].pc, "create-data-channel", "oai-events", NULL, &ch);
    if (!ch) goto fail;
    bind_channel(r->legs[1].pc, ch, &r->legs[1]); g_object_unref(ch);
    if (gst_element_set_state(r->pipeline, GST_STATE_PLAYING) == GST_STATE_CHANGE_FAILURE) goto fail;
    return r;
fail: vr_free(r); return NULL;
}
static gboolean interrupt_promise(GstClock *clock, GstClockTime time, GstClockID id, gpointer data) {
    (void)clock; (void)time; (void)id;
    gst_promise_interrupt(data);
    return FALSE;
}
int vr_replied(GstPromise *p) {
    GstClock *clock = gst_system_clock_obtain();
    GstClockID deadline = gst_clock_new_single_shot_id(clock, gst_clock_get_time(clock) + 5 * GST_SECOND);
    GstClockReturn scheduled = gst_clock_id_wait_async(deadline, interrupt_promise, gst_promise_ref(p), (GDestroyNotify)gst_promise_unref);
    gboolean ok = scheduled == GST_CLOCK_OK && gst_promise_wait(p) == GST_PROMISE_RESULT_REPLIED;
    gst_clock_id_unschedule(deadline);
    gst_clock_id_unref(deadline);
    gst_object_unref(clock);
    if (!ok) return FALSE;
    const GstStructure *s = gst_promise_get_reply(p);
    if (s && gst_structure_has_field(s, "error")) {
        const GValue *value = gst_structure_get_value(s, "error");
        const GError *error = value && G_VALUE_HOLDS(value, G_TYPE_ERROR) ? g_value_get_boxed(value) : NULL;
        if (error) g_debug("SDP operation rejected: %s", error->message);
        return FALSE;
    }
    return TRUE;
}
int vr_remote(Relay *r, int index, const char *text, int offer) {
    GstSDPMessage *msg = NULL;
    if (gst_sdp_message_new_from_text(text, &msg) != GST_SDP_OK) return 0;
    GstWebRTCSessionDescription *description = gst_webrtc_session_description_new(offer ? GST_WEBRTC_SDP_TYPE_OFFER : GST_WEBRTC_SDP_TYPE_ANSWER, msg);
    GstPromise *p = gst_promise_new(); g_signal_emit_by_name(r->legs[index].pc, "set-remote-description", description, p);
    gboolean ok = vr_replied(p); gst_promise_unref(p); gst_webrtc_session_description_free(description); return ok;
}
int vr_local(Relay *r, int index, int offer) {
    GstElement *pc = r->legs[index].pc;
    GstPromise *p = gst_promise_new(); GstWebRTCSessionDescription *d = NULL;
    g_signal_emit_by_name(pc, offer ? "create-offer" : "create-answer", NULL, p);
    const GstStructure *reply = vr_replied(p) ? gst_promise_get_reply(p) : NULL;
    if (reply) gst_structure_get(reply, offer ? "offer" : "answer", GST_TYPE_WEBRTC_SESSION_DESCRIPTION, &d, NULL);
    gst_promise_unref(p); if (!d) return 0;
    p = gst_promise_new(); g_signal_emit_by_name(pc, "set-local-description", d, p);
    gboolean ok = vr_replied(p); gst_promise_unref(p); gst_webrtc_session_description_free(d); return ok;
}
char *vr_sdp(Relay *r, int index) {
    GstWebRTCICEGatheringState state; GstWebRTCSessionDescription *d = NULL;
    g_object_get(r->legs[index].pc, "ice-gathering-state", &state, NULL);
    if (state != GST_WEBRTC_ICE_GATHERING_STATE_COMPLETE) return NULL;
    g_object_get(r->legs[index].pc, "local-description", &d, NULL);
    if (!d) return NULL;
    char *text = gst_sdp_message_as_text(d->sdp); gst_webrtc_session_description_free(d); return text;
}
int vr_state(Relay *r, int index) { gint state; g_object_get(r->legs[index].pc, "connection-state", &state, NULL); return state; }
int vr_open(Relay *r, int index) {
    g_mutex_lock(&r->lock); GstWebRTCDataChannel *ch = r->legs[index].dc; if (ch) g_object_ref(ch); g_mutex_unlock(&r->lock);
    if (!ch) return 0;
    GstWebRTCDataChannelState state; g_object_get(ch, "ready-state", &state, NULL);
    g_object_unref(ch); return state == GST_WEBRTC_DATA_CHANNEL_STATE_OPEN;
}
int vr_send(Relay *r, int index, const char *text) {
    g_mutex_lock(&r->lock); GstWebRTCDataChannel *ch = r->legs[index].dc; if (ch) g_object_ref(ch); g_mutex_unlock(&r->lock);
    if (!ch) return 0;
    GstWebRTCDataChannelState state; g_object_get(ch, "ready-state", &state, NULL);
    gboolean ok = state == GST_WEBRTC_DATA_CHANNEL_STATE_OPEN && gst_webrtc_data_channel_send_string_full(ch, text, NULL);
    g_object_unref(ch); return ok;
}
int vr_event(Relay *r, int *index, char **text, guint timeout_ms) {
    if (g_atomic_int_get(&r->closed)) return -1;
    Event *e = g_async_queue_timeout_pop(r->events, (guint64)timeout_ms * 1000);
    if (!e) return 0;
    *index = e->index; *text = e->text; g_free(e); return 1;
}
void vr_string_free(char *s) { g_free(s); }
