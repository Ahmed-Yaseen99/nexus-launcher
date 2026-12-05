/* Focused GStreamer fixture, no PulseAudio, WebRTC relay, or account. */
#define NEXUS_MEDIA_TEST
#define main nexus_media_entry_for_fixture
#include "party_media.c"
#undef main
#include <assert.h>
#include <stdio.h>
#include <gst/app/gstappsink.h>

static void device_error(struct media *m, GstElement *owner, GQuark domain) {
    GError *error = g_error_new_literal(domain, 1, "inert private device error");
    assert(gst_bus_post(m->bus, gst_message_new_error(GST_OBJECT(owner), error, NULL)));
    g_error_free(error);
}

static void assert_samples(GstAppSink *output, gboolean expected_silence) {
    /* Confirm samples, not the instantaneously published selector property. */
    for (guint tries = 0; tries < 4; ++tries) {
        GstSample *sample = gst_app_sink_try_pull_sample(output, GST_SECOND);
        assert(sample);
        GstBuffer *buffer = gst_sample_get_buffer(sample);
        GstMapInfo map;
        assert(buffer && gst_buffer_map(buffer, &map, GST_MAP_READ));
        assert(map.size > 0);
        gboolean silent = TRUE;
        for (gsize i = 0; silent && i < map.size; ++i) silent = map.data[i] == 0;
        gst_buffer_unmap(buffer, &map);
        gst_sample_unref(sample);
        if (silent == expected_silence) return;
    }
    assert(FALSE);
}

int main(void) {
    assert(gst_init_check(NULL, NULL, NULL));
    struct media m = { .active = TRUE, .tracks = g_ptr_array_new() };
    g_mutex_init(&m.tracks_lock);
    m.pipeline = gst_parse_launch("audiotestsrc is-live=true wave=silence ! " AUDIO_CAPS " ! input-selector name=selector ! appsink name=observe async=false sync=false max-buffers=2 drop=true", NULL);
    assert(m.pipeline);
    GstElement *output = gst_bin_get_by_name(GST_BIN(m.pipeline), "observe");
    assert(output);
    m.selector = gst_bin_get_by_name(GST_BIN(m.pipeline), "selector");
    m.silence = gst_element_get_static_pad(m.selector, "sink_0");
    assert(m.silence);
    m.bus = gst_element_get_bus(m.pipeline);
    assert(gst_element_set_state(m.pipeline, GST_STATE_PLAYING) != GST_STATE_CHANGE_FAILURE);
    GstState state = GST_STATE_NULL;
    assert(gst_element_get_state(m.pipeline, &state, NULL, GST_SECOND) != GST_STATE_CHANGE_FAILURE);
    assert(state == GST_STATE_PLAYING);
    g_object_set(m.selector, "active-pad", m.silence, NULL);
    assert(!m.capture && !m.capture_pad);
    assert(microphone(&m, TRUE));
    assert(m.capture && m.capture_pad);
    assert_samples(GST_APP_SINK(output), FALSE);
    GstElement *old = gst_bin_get_by_name(GST_BIN(m.capture), "nexus-mic-source");
    assert(old);
    device_error(&m, old, GST_RESOURCE_ERROR);
    assert(pump_errors(&m));
    assert(!m.capture && !m.capture_pad && gst_pad_is_linked(m.silence));
    guint pads = 0;
    g_object_get(m.selector, "n-pads", &pads, NULL);
    assert(pads == 1);
    assert_samples(GST_APP_SINK(output), TRUE);

    /* Retry is explicit. Delayed errors from the old source cannot cut the new one. */
    assert(microphone(&m, TRUE));
    GstElement *replacement = m.capture;
    assert(replacement && m.capture_pad);
    device_error(&m, old, GST_RESOURCE_ERROR);
    assert(pump_errors(&m) && m.capture == replacement);
    gst_object_unref(old);

    /* Codec/transport-like and unrelated resource failures are still fatal. */
    GstElement *source = gst_bin_get_by_name(GST_BIN(m.capture), "nexus-mic-source");
    assert(source);
    device_error(&m, source, GST_STREAM_ERROR);
    assert(!pump_errors(&m));
    gst_object_unref(source);
    device_error(&m, m.selector, GST_RESOURCE_ERROR);
    assert(!pump_errors(&m));
    assert(gst_bus_post(m.bus, gst_message_new_eos(GST_OBJECT(m.pipeline))));
    assert(!pump_errors(&m));

    struct track endpoint = { .sink = output, .live = FALSE };
    g_ptr_array_add(m.tracks, &endpoint);
    device_error(&m, output, GST_RESOURCE_ERROR);
    assert(!pump_errors(&m) && !m.playback_failed); /* Retired output is not current. */
    endpoint.live = TRUE;
    device_error(&m, output, GST_STREAM_ERROR);
    assert(!pump_errors(&m) && !m.playback_failed); /* Codec errors remain distinct. */
    g_atomic_int_set(&m.abort, 1);
    device_error(&m, output, GST_RESOURCE_ERROR);
    assert(!pump(&m) && m.playback_failed); /* Classify, then fail closed. */
    fputs("[party-output-fixture] only current sink resource failure classified; helper must exit\n", stderr);
    g_ptr_array_unref(m.tracks);
    g_mutex_clear(&m.tracks_lock);

    mute(&m);
    assert(!m.capture && !m.capture_pad);
    assert_samples(GST_APP_SINK(output), TRUE);
    gst_element_set_state(m.pipeline, GST_STATE_NULL);
    gst_object_unref(output);
    gst_object_unref(m.bus);
    gst_object_unref(m.silence);
    gst_object_unref(m.selector);
    gst_object_unref(m.pipeline);
    fputs("[party-mic-fixture] silence first, explicit retry, retired source ignored, unrelated failures fatal\n", stderr);
    return 0;
}
