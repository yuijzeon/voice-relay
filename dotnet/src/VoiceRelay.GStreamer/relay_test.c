/* Build separately from the production shared library. */
#include "relay.c"

int main(void) {
    vr_init();
    Relay *r = vr_new(111);
    g_assert_nonnull(r);
    g_signal_emit_by_name(r->legs[1].dc, "on-close");
    int leg;
    char *text;
    g_assert_cmpint(vr_event(r, &leg, &text, 0), ==, -1);
    vr_free(r);

    GstPromise *pending = gst_promise_new();
    g_assert_false(vr_replied(pending));
    gst_promise_unref(pending);
}
