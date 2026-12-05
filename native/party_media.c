/* A credential-free, single-session Xbox Party media subprocess.
 * Bounded JSON lines over owned stdio. Only its parent authorizes audio. */
#define _POSIX_C_SOURCE 200809L
#define GST_USE_UNSTABLE_API
#include <gst/gst.h>
#include <gst/webrtc/webrtc.h>
#include <json-glib/json-glib.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <string.h>
#include <unistd.h>

#define RECV_SLOTS 15
#define AUDIO_CAPS "audio/x-raw,format=S16LE,rate=48000,channels=1"
#define OPUS_CAPS "application/x-rtp,media=audio,encoding-name=OPUS,clock-rate=48000,payload=(int)111"
#define MAX_SDP (100 * 1024)
#define MAX_FRAME (384 * 1024)
#define MAX_CONTROL (32 * 1024)

#ifdef NEXUS_MEDIA_TEST
#define PLAYBACK "fakesink name=playback signal-handoffs=true sync=false async=false"
#define CAPTURE "audiotestsrc name=nexus-mic-source is-live=true wave=sine volume=0.2"
#else
#define PLAYBACK "pulsesink name=playback async=false"
#define CAPTURE "pulsesrc name=nexus-mic-source"
#endif

struct track {
    GstPad *source;
    GstElement *bin, *gate, *sink;
    gchar *mid;
    guint serial;
    gboolean live, installing;
#ifdef NEXUS_MEDIA_TEST
    gint decoded;
#endif
};
struct media {
    GstElement *pipeline, *rtc, *selector, *capture;
    GstPad *silence, *capture_pad;
    GstBus *bus;
    GstWebRTCDataChannel *channel;
    GAsyncQueue *events;
    GPtrArray *tracks;
    GMutex tracks_lock;
    guint serial;
    gint abort, closing;
    gboolean running, answered, ready, active, playback_failed;
};

static JsonObject *event(const char *kind) {
    JsonObject *o = json_object_new();
    json_object_set_string_member(o, "event", kind);
    return o;
}

/* Consumes the object. Never block capture/lifecycle on an abandoned pipe. */
static gboolean emit(JsonObject *o) {
    JsonNode *node = json_node_new(JSON_NODE_OBJECT);
    json_node_take_object(node, o);
    JsonGenerator *generator = json_generator_new();
    json_generator_set_root(generator, node);
    gsize len = 0;
    gchar *data = json_generator_to_data(generator, &len);
    g_object_unref(generator);
    json_node_free(node);
    gboolean ok = data && len + 1 <= MAX_FRAME;
    if (ok) {
        data[len++] = '\n';
        const gint64 end = g_get_monotonic_time() + 300 * G_TIME_SPAN_MILLISECOND;
        for (gsize sent = 0; sent < len;) {
            if (g_get_monotonic_time() >= end) { ok = FALSE; break; }
            ssize_t n = write(STDOUT_FILENO, data + sent, len - sent);
            if (n > 0) { sent += (gsize)n; continue; }
            if (n < 0 && errno == EINTR) continue;
            if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) {
                struct pollfd fd = { .fd = STDOUT_FILENO, .events = POLLOUT };
                (void)poll(&fd, 1, 15);
                continue;
            }
            ok = FALSE;
            break;
        }
    }
    g_free(data);
    return ok;
}

static void post(struct media *m, JsonObject *o) {
    g_async_queue_lock(m->events);
    if (g_atomic_int_get(&m->closing) || g_async_queue_length_unlocked(m->events) >= 32) {
        json_object_unref(o);
        if (!g_atomic_int_get(&m->closing)) g_atomic_int_set(&m->abort, 1);
    } else {
        g_async_queue_push_unlocked(m->events, o);
    }
    g_async_queue_unlock(m->events);
}

static const gchar *text(JsonObject *o, const char *name, gsize max) {
    JsonNode *n = json_object_get_member(o, name);
    if (!n || !JSON_NODE_HOLDS_VALUE(n) || json_node_get_value_type(n) != G_TYPE_STRING) return NULL;
    const gchar *s = json_node_get_string(n);
    return s && *s && strlen(s) <= max ? s : NULL;
}
static gboolean flag(JsonObject *o, const char *name, gboolean *value) {
    JsonNode *n = json_object_get_member(o, name);
    if (!n || !JSON_NODE_HOLDS_VALUE(n) || json_node_get_value_type(n) != G_TYPE_BOOLEAN) return FALSE;
    *value = json_node_get_boolean(n);
    return TRUE;
}
static gint64 integer(JsonObject *o, const char *name) {
    JsonNode *n = json_object_get_member(o, name);
    return n && JSON_NODE_HOLDS_VALUE(n) && json_node_get_value_type(n) == G_TYPE_INT64 ? json_node_get_int(n) : -1;
}
static gboolean mid_valid(const gchar *mid) {
    if (!mid || !*mid || strlen(mid) > 128) return FALSE;
    for (const gchar *p = mid; *p; ++p) {
        if (!g_ascii_isalnum(*p) && *p != '-' && *p != '_' && *p != '.') return FALSE;
    }
    return TRUE;
}

static JsonObject *track_event(const char *kind, const struct track *t) {
    JsonObject *o = event(kind);
    json_object_set_string_member(o, "mid", t->mid);
    json_object_set_int_member(o, "track", t->serial);
    return o;
}

#ifdef NEXUS_MEDIA_TEST
static void decoded(GstElement *sink, GstBuffer *buffer, GstPad *pad, struct track *t) {
    (void)sink; (void)buffer; (void)pad;
    g_atomic_int_inc(&t->decoded);
}
#endif

static void recv_pad(GstElement *rtc, GstPad *pad, struct media *m) {
    (void)rtc;
    if (GST_PAD_DIRECTION(pad) != GST_PAD_SRC || g_atomic_int_get(&m->closing)) return;
    GstWebRTCRTPTransceiver *transceiver = NULL;
    gchar *mid = NULL;
    guint line = G_MAXUINT;
    g_object_get(pad, "transceiver", &transceiver, NULL);
    if (transceiver) {
        g_object_get(transceiver, "mid", &mid, "mlineindex", &line, NULL);
        gst_object_unref(transceiver);
    }
    if (!mid_valid(mid) || line >= RECV_SLOTS) {
        g_free(mid);
        g_atomic_int_set(&m->abort, 1);
        return;
    }
    GError *error = NULL;
    GstElement *bin = gst_parse_bin_from_description(
        "queue leaky=downstream max-size-buffers=6 max-size-bytes=0 max-size-time=0 ! "
        "rtpopusdepay ! opusdec ! audioconvert ! audioresample ! "
        "valve name=gate drop=true drop-mode=forward-sticky-events ! " PLAYBACK, TRUE, &error);
    if (!bin || error) {
        if (bin) gst_object_unref(bin);
        g_clear_error(&error);
        g_free(mid);
        g_atomic_int_set(&m->abort, 1);
        return;
    }
    struct track *t = g_new0(struct track, 1);
    t->source = gst_object_ref(pad);
    t->gate = gst_bin_get_by_name(GST_BIN(bin), "gate");
    t->mid = mid;
    t->live = TRUE;
    t->installing = TRUE;
    t->sink = gst_bin_get_by_name(GST_BIN(bin), "playback");
#ifdef NEXUS_MEDIA_TEST
    if (t->sink) g_signal_connect(t->sink, "handoff", G_CALLBACK(decoded), t);
#endif
    g_mutex_lock(&m->tracks_lock);
    gboolean unique = t->sink && m->tracks->len < RECV_SLOTS * 2 && m->serial < G_MAXINT;
    for (guint i = 0; i < m->tracks->len; ++i) {
        struct track *other = g_ptr_array_index(m->tracks, i);
        if (other->live && !strcmp(other->mid, mid)) unique = FALSE;
    }
    gboolean added = unique && t->gate && gst_bin_add(GST_BIN(m->pipeline), bin);
    if (added) {
        t->bin = bin;
        t->serial = ++m->serial;
        g_ptr_array_add(m->tracks, t);
    }
    g_mutex_unlock(&m->tracks_lock);
    if (!added) {
        gst_object_unref(bin);
        gst_object_unref(t->source);
        if (t->gate) gst_object_unref(t->gate);
        if (t->sink) gst_object_unref(t->sink);
        g_free(t->mid);
        g_free(t);
        g_atomic_int_set(&m->abort, 1);
        return;
    }
    GstPad *sink_pad = gst_element_get_static_pad(bin, "sink");
    gboolean linked = sink_pad && gst_element_sync_state_with_parent(bin) && gst_pad_link(pad, sink_pad) == GST_PAD_LINK_OK;
    if (sink_pad) gst_object_unref(sink_pad);
    g_mutex_lock(&m->tracks_lock);
    // pad-removed can run while the branch is being attached. Finish holding
    // the slot before it can be reaped, and publish only a still-live track.
    if (t->live) {
        if (linked) post(m, track_event("track", t));
        else g_atomic_int_set(&m->abort, 1);
    }
    t->installing = FALSE;
    g_mutex_unlock(&m->tracks_lock);
}

static void recv_removed(GstElement *rtc, GstPad *pad, struct media *m) {
    (void)rtc;
    g_mutex_lock(&m->tracks_lock);
    for (guint i = 0; i < m->tracks->len; ++i) {
        struct track *t = g_ptr_array_index(m->tracks, i);
        if (t->source == pad && t->live) {
            g_object_set(t->gate, "drop", TRUE, NULL);
            t->live = FALSE;
            if (!t->installing && !g_atomic_int_get(&m->closing)) post(m, track_event("track-removed", t));
            break;
        }
    }
    g_mutex_unlock(&m->tracks_lock);
}

static void reap_tracks(struct media *m, gboolean all) {
    for (;;) {
        struct track *t = NULL;
        g_mutex_lock(&m->tracks_lock);
        for (guint i = 0; i < m->tracks->len; ++i) {
            struct track *candidate = g_ptr_array_index(m->tracks, i);
            if (all || (!candidate->live && !candidate->installing)) {
                t = g_ptr_array_steal_index_fast(m->tracks, i);
                break;
            }
        }
        g_mutex_unlock(&m->tracks_lock);
        if (!t) break;
        gst_element_set_state(t->bin, GST_STATE_NULL);
        gst_bin_remove(GST_BIN(m->pipeline), t->bin);
        gst_object_unref(t->gate);
        gst_object_unref(t->sink);
        gst_object_unref(t->source);
        g_free(t->mid);
        g_free(t);
    }
}

static void relay_message(GstWebRTCDataChannel *channel, const gchar *message, struct media *m) {
    (void)channel;
    if (!message || strnlen(message, MAX_CONTROL + 1) > MAX_CONTROL || !g_utf8_validate(message, -1, NULL)) {
        g_atomic_int_set(&m->abort, 1);
        return;
    }
    JsonObject *o = event("relay");
    json_object_set_string_member(o, "text", message);
    post(m, o);
}
static void channel_closed(GstWebRTCDataChannel *channel, struct media *m) {
    (void)channel;
    if (!g_atomic_int_get(&m->closing)) g_atomic_int_set(&m->abort, 1);
}
static void channel_error(GstWebRTCDataChannel *channel, GError *error, struct media *m) {
    (void)error;
    channel_closed(channel, m);
}

static gboolean reply_ok(GstPromise *p) {
    if (gst_promise_wait(p) != GST_PROMISE_RESULT_REPLIED) return FALSE;
    const GstStructure *reply = gst_promise_get_reply(p);
    return !reply || !gst_structure_has_field(reply, "error");
}
static gboolean apply_description(GstElement *rtc, const char *action, GstWebRTCSessionDescription *sdp) {
    GstPromise *p = gst_promise_new();
    g_signal_emit_by_name(rtc, action, sdp, p);
    gboolean ok = reply_ok(p);
    gst_promise_unref(p);
    return ok;
}

static gboolean start(struct media *m) {
    if (m->pipeline) return FALSE;
    GError *error = NULL;
    m->pipeline = gst_parse_launch("webrtcbin name=rtc bundle-policy=max-bundle "
        "input-selector name=send sync-streams=true drop-backwards=true ! queue ! opusenc ! "
        "rtpopuspay pt=111 ! capsfilter name=outcaps caps=" OPUS_CAPS " "
        "audiotestsrc is-live=true wave=silence ! " AUDIO_CAPS " ! send.", &error);
    if (!m->pipeline || error) { g_clear_error(&error); return FALSE; }
    m->rtc = gst_bin_get_by_name(GST_BIN(m->pipeline), "rtc");
    m->selector = gst_bin_get_by_name(GST_BIN(m->pipeline), "send");
    m->silence = m->selector ? gst_element_get_static_pad(m->selector, "sink_0") : NULL;
    m->bus = gst_element_get_bus(m->pipeline);
    if (!m->rtc || !m->selector || !m->silence || !m->bus) return FALSE;
    g_object_set(m->selector, "active-pad", m->silence, NULL);
    GstCaps *caps = gst_caps_from_string(OPUS_CAPS);
    gboolean all = TRUE;
    for (guint i = 0; i < RECV_SLOTS; ++i) {
        GstWebRTCRTPTransceiver *t = NULL;
        g_signal_emit_by_name(m->rtc, "add-transceiver", GST_WEBRTC_RTP_TRANSCEIVER_DIRECTION_RECVONLY, caps, &t);
        if (!t) { all = FALSE; break; }
        gst_object_unref(t);
    }
    gst_caps_unref(caps);
    if (!all) return FALSE;
    GstElement *outcaps = gst_bin_get_by_name(GST_BIN(m->pipeline), "outcaps");
    GstPad *src = outcaps ? gst_element_get_static_pad(outcaps, "src") : NULL;
    GstPad *out = gst_element_request_pad_simple(m->rtc, "sink_15");
    GstWebRTCRTPTransceiver *t = NULL;
    if (src && out && gst_pad_link(src, out) == GST_PAD_LINK_OK) g_object_get(out, "transceiver", &t, NULL);
    if (src) gst_object_unref(src);
    if (out) gst_object_unref(out);
    if (outcaps) gst_object_unref(outcaps);
    if (!t) return FALSE;
    g_object_set(t, "direction", GST_WEBRTC_RTP_TRANSCEIVER_DIRECTION_SENDONLY, NULL);
    gst_object_unref(t);
    g_signal_connect(m->rtc, "pad-added", G_CALLBACK(recv_pad), m);
    g_signal_connect(m->rtc, "pad-removed", G_CALLBACK(recv_removed), m);
    if (gst_element_set_state(m->pipeline, GST_STATE_PLAYING) == GST_STATE_CHANGE_FAILURE) return FALSE;
    GstStructure *options = gst_structure_new("application/data-channel", "ordered", G_TYPE_BOOLEAN,
        TRUE, "protocol", G_TYPE_STRING, "controlV1", NULL);
    g_signal_emit_by_name(m->rtc, "create-data-channel", "control", options, &m->channel);
    gst_structure_free(options);
    if (!m->channel) return FALSE;
    g_signal_connect(m->channel, "on-close", G_CALLBACK(channel_closed), m);
    g_signal_connect(m->channel, "on-error", G_CALLBACK(channel_error), m);
    g_signal_connect(m->channel, "on-message-string", G_CALLBACK(relay_message), m);
    GstPromise *p = gst_promise_new();
    g_signal_emit_by_name(m->rtc, "create-offer", NULL, p);
    GstWebRTCSessionDescription *offer = NULL;
    if (reply_ok(p) && gst_promise_get_reply(p))
        gst_structure_get(gst_promise_get_reply(p), "offer", GST_TYPE_WEBRTC_SESSION_DESCRIPTION, &offer, NULL);
    gst_promise_unref(p);
    if (!offer) return FALSE;
    gchar *serialized = apply_description(m->rtc, "set-local-description", offer) ? gst_sdp_message_as_text(offer->sdp) : NULL;
    gst_webrtc_session_description_free(offer);
    if (!serialized || strlen(serialized) > MAX_SDP || !g_str_has_prefix(serialized, "v=0\r\n")) {
        g_free(serialized);
        return FALSE;
    }
    JsonObject *o = event("offer");
    json_object_set_string_member(o, "sdp", serialized);
    g_free(serialized);
    return emit(o);
}

static gboolean valid_answer(const GstSDPMessage *answer) {
    if (gst_sdp_message_medias_len(answer) != RECV_SLOTS + 2) return FALSE;
    for (guint i = 0; i < RECV_SLOTS + 2; ++i) {
        const GstSDPMedia *line = gst_sdp_message_get_media(answer, i);
        const char *kind = i == RECV_SLOTS + 1 ? "application" : "audio";
        if (g_strcmp0(gst_sdp_media_get_media(line), kind) ||
            !mid_valid(gst_sdp_media_get_attribute_val(line, "mid"))) return FALSE;
    }
    return TRUE;
}

static gboolean answer(struct media *m, JsonObject *o) {
    if (!m->rtc || m->answered) return FALSE;
    JsonNode *node = json_object_get_member(o, "candidates");
    JsonArray *rows = node && JSON_NODE_HOLDS_ARRAY(node) ? json_node_get_array(node) : NULL;
    const gchar *sdp = text(o, "sdp", MAX_SDP);
    if (!rows || json_array_get_length(rows) > 128 || !sdp || !g_str_has_prefix(sdp, "v=0\r\n")) return FALSE;
    GstSDPMessage *msg = NULL;
    if (gst_sdp_message_new_from_text(sdp, &msg) != GST_SDP_OK || !msg) return FALSE;
    if (!valid_answer(msg)) { gst_sdp_message_free(msg); return FALSE; }
    const gchar *candidate[128];
    guint indices[128], count = json_array_get_length(rows);
    for (guint i = 0; i < count; ++i) {
        JsonNode *row = json_array_get_element(rows, i);
        JsonObject *item = row && JSON_NODE_HOLDS_OBJECT(row) ? json_node_get_object(row) : NULL;
        const gchar *c = item ? text(item, "candidate", 4096) : NULL;
        if (!c || strpbrk(c, "\r\n\t")) { gst_sdp_message_free(msg); return FALSE; }
        if (g_str_has_prefix(c, "a=")) c += 2;
        if (!strcmp(c, "end-of-candidates")) { candidate[i] = NULL; continue; }
        gint64 idx = integer(item, "sdpMLineIndex");
        const gchar *mid = text(item, "sdpMid", 128);
        if (idx < 0 && mid) {
            for (guint n = 0; n < RECV_SLOTS + 2; ++n) {
                if (!g_strcmp0(mid, gst_sdp_media_get_attribute_val(gst_sdp_message_get_media(msg, n), "mid"))) {
                    idx = n;
                    break;
                }
            }
        }
        if (!g_str_has_prefix(c, "candidate:") || idx < 0 || idx >= RECV_SLOTS + 2 ||
            (mid && g_strcmp0(mid, gst_sdp_media_get_attribute_val(gst_sdp_message_get_media(msg, (guint)idx), "mid")))) {
            gst_sdp_message_free(msg);
            return FALSE;
        }
        indices[i] = (guint)idx;
        candidate[i] = c;
    }
    GstWebRTCSessionDescription *desc = gst_webrtc_session_description_new(GST_WEBRTC_SDP_TYPE_ANSWER, msg);
    gboolean ok = apply_description(m->rtc, "set-remote-description", desc);
    gst_webrtc_session_description_free(desc);
    if (!ok) return FALSE;
    for (guint i = 0; i < count; ++i) {
        if (candidate[i]) g_signal_emit_by_name(m->rtc, "add-ice-candidate", indices[i], candidate[i]);
    }
    m->answered = TRUE;
    return emit(event("answer-applied"));
}

static gboolean send_relay(struct media *m, const gchar *message) {
    if (!m->channel) return FALSE;
    GstWebRTCDataChannelState state;
    guint64 buffered = 0;
    g_object_get(m->channel, "ready-state", &state, "buffered-amount", &buffered, NULL);
    return state == GST_WEBRTC_DATA_CHANNEL_STATE_OPEN && buffered <= 64 * 1024 &&
        gst_webrtc_data_channel_send_string_full(m->channel, message, NULL);
}

static void mute(struct media *m) {
    if (!m->capture) return;
    g_object_set(m->selector, "active-pad", m->silence, NULL);
    gst_element_set_state(m->capture, GST_STATE_NULL);
    gst_element_release_request_pad(m->selector, m->capture_pad);
    gst_object_unref(m->capture_pad);
    gst_bin_remove(GST_BIN(m->pipeline), m->capture);
    m->capture = NULL;
    m->capture_pad = NULL;
}

static GQuark microphone_source(void) {
    return g_quark_from_static_string("nexus-owned-microphone-source");
}

static gboolean microphone(struct media *m, gboolean on) {
    if (!on) mute(m);
    if (on && m->active && !m->capture) {
        GError *error = NULL;
        GstElement *bin = gst_parse_bin_from_description(CAPTURE " ! audioconvert ! audioresample ! "
            AUDIO_CAPS " ! queue leaky=downstream max-size-buffers=3 max-size-bytes=0 max-size-time=0", TRUE, &error);
        GstElement *source = bin && !error ? gst_bin_get_by_name(GST_BIN(bin), "nexus-mic-source") : NULL;
        if (source) g_object_set_qdata(G_OBJECT(source), microphone_source(), GINT_TO_POINTER(1));
        if (source && gst_bin_add(GST_BIN(m->pipeline), bin)) {
            GstPad *src = gst_element_get_static_pad(bin, "src");
            GstPad *dst = gst_element_request_pad_simple(m->selector, "sink_%u");
            if (src && dst && gst_pad_link(src, dst) == GST_PAD_LINK_OK && gst_element_sync_state_with_parent(bin)) {
                m->capture = bin;
                m->capture_pad = dst;
                g_object_set(m->selector, "active-pad", dst, NULL);
            } else {
                if (dst) { gst_element_release_request_pad(m->selector, dst); gst_object_unref(dst); }
                gst_element_set_state(bin, GST_STATE_NULL);
                gst_bin_remove(GST_BIN(m->pipeline), bin);
            }
            if (src) gst_object_unref(src);
        } else if (bin) {
            gst_object_unref(bin);
        }
        if (source) gst_object_unref(source);
        g_clear_error(&error);
    }
    JsonObject *o = event("microphone");
    json_object_set_boolean_member(o, "on", m->capture != NULL);
    json_object_set_boolean_member(o, "ok", !on || m->capture != NULL);
    return emit(o);
}

static gboolean peer(struct media *m, JsonObject *o) {
    const gchar *mid = text(o, "mid", 128);
    gint64 track = integer(o, "track");
    gboolean enable;
    if (!mid_valid(mid) || track <= 0 || !flag(o, "enabled", &enable)) return FALSE;
    gboolean applied = FALSE;
    g_mutex_lock(&m->tracks_lock);
    for (guint i = 0; i < m->tracks->len; ++i) {
        struct track *t = g_ptr_array_index(m->tracks, i);
        if (t->live && t->serial == track && !strcmp(t->mid, mid) && (!enable || m->active)) {
            g_object_set(t->gate, "drop", !enable, NULL);
            applied = TRUE;
            break;
        }
    }
    g_mutex_unlock(&m->tracks_lock);
    JsonObject *reply = event("peer");
    json_object_set_int_member(reply, "track", track);
    json_object_set_boolean_member(reply, "applied", applied);
    return emit(reply);
}

static gboolean command(struct media *m, const gchar *line, gsize len) {
    JsonParser *parser = json_parser_new();
    gboolean ok = FALSE;
    if (json_parser_load_from_data(parser, line, (gssize)len, NULL)) {
        JsonNode *root = json_parser_get_root(parser);
        JsonObject *o = root && JSON_NODE_HOLDS_OBJECT(root) ? json_node_get_object(root) : NULL;
        const gchar *op = o ? text(o, "command", 32) : NULL;
        guint keys = o ? json_object_get_size(o) : 0;
        if (op && !strcmp(op, "start") && keys == 1) ok = start(m);
        else if (op && !strcmp(op, "answer") && keys == 3) ok = answer(m, o);
        else if (op && !strcmp(op, "activate") && keys == 1 && m->ready && !m->active) {
            m->active = TRUE;
            ok = emit(event("active"));
        } else if (op && !strcmp(op, "control") && keys == 2 && m->ready) {
            const gchar *message = text(o, "text", MAX_CONTROL);
            ok = message && send_relay(m, message);
        } else if (op && !strcmp(op, "peer") && keys == 4 && m->ready) ok = peer(m, o);
        else if (op && !strcmp(op, "microphone") && keys == 2) {
            gboolean on;
            ok = flag(o, "on", &on) && microphone(m, on);
        } else if (op && !strcmp(op, "close") && keys == 1) {
            m->running = FALSE;
            ok = TRUE;
        }
#ifdef NEXUS_MEDIA_TEST
        else if (op && !strcmp(op, "test-decoded") && keys == 1) {
            JsonObject *report = event("test-decoded");
            gint count = 0;
            g_mutex_lock(&m->tracks_lock);
            for (guint i = 0; i < m->tracks->len; ++i) {
                struct track *t = g_ptr_array_index(m->tracks, i);
                count += g_atomic_int_get(&t->decoded);
            }
            g_mutex_unlock(&m->tracks_lock);
            json_object_set_int_member(report, "buffers", count);
            ok = emit(report);
        }
#endif
    }
    g_object_unref(parser);
    return ok;
}

static gboolean current_playback(struct media *m, GstObject *source) {
    gboolean current = FALSE;
    g_mutex_lock(&m->tracks_lock);
    for (guint i = 0; i < m->tracks->len; ++i) {
        struct track *t = g_ptr_array_index(m->tracks, i);
        if (t->live && source == GST_OBJECT(t->sink)) {
            current = TRUE;
            break;
        }
    }
    g_mutex_unlock(&m->tracks_lock);
    return current;
}

static gboolean pump_errors(struct media *m) {
    for (guint i = 0; i < 16; ++i) {
        GstMessage *message = gst_bus_pop_filtered(m->bus, GST_MESSAGE_ERROR | GST_MESSAGE_EOS);
        if (!message) return TRUE;
        GstObject *source = GST_MESSAGE_SRC(message);
        gboolean resource_error = FALSE;
        if (GST_MESSAGE_TYPE(message) == GST_MESSAGE_ERROR && source) {
            GError *error = NULL;
            gst_message_parse_error(message, &error, NULL);
            resource_error = error && error->domain == GST_RESOURCE_ERROR;
            g_clear_error(&error);
        }
        gboolean microphone_error = resource_error && g_object_get_qdata(G_OBJECT(source), microphone_source());
        gboolean current_mic = microphone_error && m->capture && gst_object_has_as_ancestor(source, GST_OBJECT(m->capture));
        gboolean current_output = resource_error && !microphone_error && current_playback(m, source);
        gst_message_unref(message);
        if (!microphone_error) {
            // Diagnostic only. Do not bypass gates, replace a sink, or recover the session.
            m->playback_failed = current_output;
            return FALSE;
        }
        if (current_mic) {
            /* The silence selector and device teardown precede any status update.
             * An error from a retired input must never touch a replacement. */
            mute(m);
            if (!emit(event("microphone-lost"))) return FALSE;
        }
    }
    return TRUE;
}

static gboolean pump(struct media *m) {
    // A synchronous sink failure can leave both a posted error and abort set.
    if (m->bus && !pump_errors(m)) return FALSE;
    if (g_atomic_int_get(&m->abort)) return FALSE;
    if (m->bus) {
        GstWebRTCPeerConnectionState transport;
        GstWebRTCDataChannelState channel;
        g_object_get(m->rtc, "connection-state", &transport, NULL);
        g_object_get(m->channel, "ready-state", &channel, NULL);
        if (transport == GST_WEBRTC_PEER_CONNECTION_STATE_FAILED || transport == GST_WEBRTC_PEER_CONNECTION_STATE_CLOSED ||
            transport == GST_WEBRTC_PEER_CONNECTION_STATE_DISCONNECTED) return FALSE;
        if (!m->ready && transport == GST_WEBRTC_PEER_CONNECTION_STATE_CONNECTED && channel == GST_WEBRTC_DATA_CHANNEL_STATE_OPEN) {
            if (!send_relay(m, "{\"type\":\"SessionConfiguration\",\"channelVersion\":1,\"contentMessage\":\"{\\\"messageVersion\\\":1,\\\"useSessionDocumentForPrivacy\\\":false}\"}") ||
                !emit(event("transport-ready"))) return FALSE;
            m->ready = TRUE;
        }
    }
    for (guint i = 0; i < 32; ++i) {
        JsonObject *o = g_async_queue_try_pop(m->events);
        if (!o) break;
        if (!emit(o)) return FALSE;
    }
    reap_tracks(m, FALSE);
    return TRUE;
}

static gboolean run(struct media *m) {
    JsonObject *o = event("ready");
    json_object_set_int_member(o, "version", 1);
    if (!emit(o)) return FALSE;
    GString *frame = g_string_new(NULL);
    gboolean ok = TRUE;
    while (m->running && ok) {
        if (!pump(m)) { ok = FALSE; break; }
        struct pollfd fd = { .fd = STDIN_FILENO, .events = POLLIN };
        int ready = poll(&fd, 1, 25);
        if (ready < 0 && errno != EINTR) { ok = FALSE; break; }
        if (ready <= 0) continue;
        gchar chunk[8192];
        ssize_t n = read(STDIN_FILENO, chunk, sizeof(chunk));
        if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR)) continue;
        if (n <= 0) { ok = n == 0 && !frame->len; break; }
        if (memchr(chunk, '\0', (gsize)n)) { ok = FALSE; break; }
        const gchar *start = chunk, *end = chunk + n;
        while (start < end && ok && m->running) {
            const gchar *nl = memchr(start, '\n', (gsize)(end - start));
            const gchar *stop = nl ? nl : end;
            if (frame->len + (gsize)(stop - start) >= MAX_FRAME) { ok = FALSE; break; }
            g_string_append_len(frame, start, stop - start);
            if (nl) {
                ok = command(m, frame->str, frame->len);
                g_string_truncate(frame, 0);
            }
            start = nl ? nl + 1 : end;
        }
    }
    g_string_free(frame, TRUE);
    return ok;
}

static void cleanup(struct media *m) {
    g_atomic_int_set(&m->closing, 1);
    mute(m);
    if (m->channel) gst_webrtc_data_channel_close(m->channel);
    if (m->pipeline) gst_element_set_state(m->pipeline, GST_STATE_NULL);
    reap_tracks(m, TRUE);
    if (m->channel) g_object_unref(m->channel);
    if (m->bus) gst_object_unref(m->bus);
    if (m->silence) gst_object_unref(m->silence);
    if (m->selector) gst_object_unref(m->selector);
    if (m->rtc) gst_object_unref(m->rtc);
    if (m->pipeline) gst_object_unref(m->pipeline);
    g_ptr_array_unref(m->tracks);
    g_mutex_clear(&m->tracks_lock);
    g_async_queue_unref(m->events);
}

int main(int argc, char **argv) {
    (void)argv;
    if (argc != 1 || isatty(STDIN_FILENO) || isatty(STDOUT_FILENO) || !gst_init_check(NULL, NULL, NULL) ||
        fcntl(STDIN_FILENO, F_SETFL, O_NONBLOCK) < 0 || fcntl(STDOUT_FILENO, F_SETFL, O_NONBLOCK) < 0) return 1;
    const gchar *plugins[] = {"webrtcbin", "nicesrc", "opusenc", "opusdec", "valve", "input-selector",
#ifndef NEXUS_MEDIA_TEST
        "pulsesink", "pulsesrc",
#endif
    };
    for (guint i = 0; i < G_N_ELEMENTS(plugins); ++i) {
        GstElementFactory *factory = gst_element_factory_find(plugins[i]);
        if (!factory) return 1;
        gst_object_unref(factory);
    }
    struct media m = {.events = g_async_queue_new_full((GDestroyNotify)json_object_unref),
        .tracks = g_ptr_array_new(), .running = TRUE};
    g_mutex_init(&m.tracks_lock);
    gboolean ok = run(&m);
    cleanup(&m);
    if (!ok) (void)emit(event(m.playback_failed ? "playback-unavailable" : "failed"));
    return ok ? 0 : 1;
}
