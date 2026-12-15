#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>
#include <drm_fourcc.h>
#include <pixman.h>
#include <wlr/render/drm_format_set.h>
#include <wlr/util/log.h>
#include "saeos.h"

/* --- Scanout buffer wrapper --- */

static void saeos_buffer_destroy(struct wlr_buffer *wlr_buffer) {
    struct wlr_saeos_buffer *buf = (struct wlr_saeos_buffer *)wlr_buffer;
    if (buf->data && buf->data != MAP_FAILED) {
        munmap(buf->data, buf->size);
    }
    if (buf->gpu_fd >= 0 && buf->handle != 0) {
        uint32_t h = buf->handle;
        ioctl(buf->gpu_fd, SAEOS_DISPLAY_DESTROY, &h);
    }
    free(buf);
}

static bool saeos_buffer_begin_data_ptr_access(
    struct wlr_buffer *wlr_buffer, uint32_t flags, void **data, uint32_t *format, size_t *stride) {
    (void)flags;
    struct wlr_saeos_buffer *buf = (struct wlr_saeos_buffer *)wlr_buffer;
    *data = buf->data;
    *format = buf->drm_format;
    *stride = buf->stride;
    return true;
}

static void saeos_buffer_end_data_ptr_access(struct wlr_buffer *wlr_buffer) {
    (void)wlr_buffer;
}

static const struct wlr_buffer_impl saeos_buffer_impl = {
    .destroy = saeos_buffer_destroy,
    .begin_data_ptr_access = saeos_buffer_begin_data_ptr_access,
    .end_data_ptr_access = saeos_buffer_end_data_ptr_access,
};

static struct wlr_saeos_buffer *allocate_scanout_buffer(
    int gpu_fd, uint32_t output_id, uint32_t mode_id) {
    struct saeos_gpu_allocate alloc_req = {
        .output_id = output_id,
        .mode_id = mode_id,
    };
    int handle = ioctl(gpu_fd, SAEOS_GPU_ALLOCATE, &alloc_req);
    if (handle <= 0) {
        wlr_log_errno(WLR_ERROR, "SAEOS_GPU_ALLOCATE failed for output %u mode %u",
                      output_id, mode_id);
        return NULL;
    }

    struct saeos_gpu_buffer info;
    memset(&info, 0, sizeof(info));
    /* GPU_BUFFER takes handle in the first u32 (offset 0) and returns output_id + buffer info. */
    info.output_id = (uint32_t)handle;
    if (ioctl(gpu_fd, SAEOS_GPU_BUFFER, &info) < 0) {
        wlr_log_errno(WLR_ERROR, "SAEOS_GPU_BUFFER failed");
        uint32_t h = (uint32_t)handle;
        ioctl(gpu_fd, SAEOS_DISPLAY_DESTROY, &h);
        return NULL;
    }

    size_t map_size = (size_t)((info.buf.size + 4095ULL) & ~4095ULL);
    void *data = mmap(NULL, map_size, PROT_READ | PROT_WRITE, MAP_SHARED,
                      gpu_fd, (off_t)info.buf.offset);
    if (data == MAP_FAILED) {
        wlr_log_errno(WLR_ERROR, "mmap scanout buffer failed");
        uint32_t h = (uint32_t)handle;
        ioctl(gpu_fd, SAEOS_DISPLAY_DESTROY, &h);
        return NULL;
    }

    struct wlr_saeos_buffer *buf = calloc(1, sizeof(*buf));
    if (!buf) {
        munmap(data, map_size);
        uint32_t h = (uint32_t)handle;
        ioctl(gpu_fd, SAEOS_DISPLAY_DESTROY, &h);
        return NULL;
    }
    wlr_buffer_init(&buf->base, &saeos_buffer_impl,
                    (int)info.buf.width, (int)info.buf.height);
    buf->gpu_fd = gpu_fd;
    buf->handle = (uint32_t)handle;
    buf->mode_id = mode_id;
    buf->width = info.buf.width;
    buf->height = info.buf.height;
    buf->stride = info.buf.stride;
    buf->drm_format = saeos_format_to_drm(info.buf.format);
    buf->size = map_size;
    buf->data = data;
    return buf;
}

static bool ensure_output_buffers(struct wlr_saeos_output *out) {
    if (out->buffers[0] && out->buffers[0]->mode_id == out->current_mode_id) {
        return true;
    }
    for (int i = 0; i < 2; i++) {
        if (out->buffers[i]) {
            wlr_buffer_drop(&out->buffers[i]->base);
            out->buffers[i] = NULL;
        }
    }
    for (int i = 0; i < 2; i++) {
        out->buffers[i] = allocate_scanout_buffer(
            out->backend->gpu_fd, out->output_id, out->current_mode_id);
        if (!out->buffers[i]) {
            return false;
        }
    }
    out->next_buf = 0;
    return true;
}

static int frame_timer_cb(void *data) {
    struct wlr_saeos_output *out = data;
    out->frame_pending = false;
    if (out->backend->seat_active && out->wlr_output.enabled) {
        wlr_output_send_frame(&out->wlr_output);
    }
    return 0;
}

static void schedule_next_frame(struct wlr_saeos_output *out) {
    if (!out->frame_timer || out->frame_pending) {
        return;
    }
    out->frame_pending = true;
    /* Pace at ~60 Hz (16 ms) since VirtIO-GPU has no physical vblank IRQ. */
    wl_event_source_timer_update(out->frame_timer, 16);
}

static bool output_test(struct wlr_output *wlr_output, const struct wlr_output_state *state) {
    (void)wlr_output;
    const uint32_t supported =
        WLR_OUTPUT_STATE_BUFFER | WLR_OUTPUT_STATE_MODE | WLR_OUTPUT_STATE_ENABLED |
        WLR_OUTPUT_STATE_SCALE | WLR_OUTPUT_STATE_TRANSFORM | WLR_OUTPUT_STATE_DAMAGE |
        WLR_OUTPUT_STATE_RENDER_FORMAT;
    if ((state->committed & ~supported) != 0) {
        return false;
    }
    return true;
}

static void copy_buffer_to_scanout(struct wlr_buffer *src, struct wlr_saeos_buffer *dst,
                                   uint32_t *dmg_x, uint32_t *dmg_y,
                                   uint32_t *dmg_w, uint32_t *dmg_h) {
    void *src_data = NULL;
    uint32_t src_fmt = 0;
    size_t src_stride = 0;
    if (!wlr_buffer_begin_data_ptr_access(src, WLR_BUFFER_DATA_PTR_ACCESS_READ,
                                          &src_data, &src_fmt, &src_stride)) {
        return;
    }
    uint32_t copy_w = (uint32_t)src->width < dst->width ? (uint32_t)src->width : dst->width;
    uint32_t copy_h = (uint32_t)src->height < dst->height ? (uint32_t)src->height : dst->height;
    uint32_t x0 = *dmg_x < copy_w ? *dmg_x : 0;
    uint32_t y0 = *dmg_y < copy_h ? *dmg_y : 0;
    uint32_t w = *dmg_w;
    uint32_t h = *dmg_h;
    if (w == 0 || h == 0 || x0 + w > copy_w || y0 + h > copy_h) {
        x0 = 0;
        y0 = 0;
        w = copy_w;
        h = copy_h;
    }
    const uint8_t *sbase = (const uint8_t *)src_data;
    uint8_t *dbase = (uint8_t *)dst->data;
    size_t row_bytes = (size_t)w * 4;
    for (uint32_t row = 0; row < h; row++) {
        memcpy(dbase + (size_t)(y0 + row) * dst->stride + (size_t)x0 * 4,
               sbase + (size_t)(y0 + row) * src_stride + (size_t)x0 * 4,
               row_bytes);
    }
    wlr_buffer_end_data_ptr_access(src);
    *dmg_x = x0;
    *dmg_y = y0;
    *dmg_w = w;
    *dmg_h = h;
}

static bool output_commit(struct wlr_output *wlr_output, const struct wlr_output_state *state) {
    struct wlr_saeos_output *out = (struct wlr_saeos_output *)wlr_output;
    struct wlr_saeos_backend *backend = out->backend;

    if (!output_test(wlr_output, state)) {
        return false;
    }
    if (!backend->seat_active) {
        return true;
    }
    if ((state->committed & WLR_OUTPUT_STATE_MODE) && state->mode) {
        /* Pick matching SaeOS mode_id if present. */
        struct saeos_gpu_output g_out;
        memset(&g_out, 0, sizeof(g_out));
        g_out.output_id = out->output_id;
        if (ioctl(backend->gpu_fd, SAEOS_GPU_OUTPUT, &g_out) == 0) {
            for (uint32_t m = 0; m < g_out.info.mode_count; m++) {
                struct saeos_gpu_mode gm;
                memset(&gm, 0, sizeof(gm));
                gm.output_id = out->output_id;
                gm.mode.id = m;
                if (ioctl(backend->gpu_fd, SAEOS_GPU_MODE, &gm) == 0 &&
                    (int)gm.mode.width == state->mode->width &&
                    (int)gm.mode.height == state->mode->height) {
                    out->current_mode_id = m;
                    break;
                }
            }
        }
    }

    if (!(state->committed & WLR_OUTPUT_STATE_BUFFER) || !state->buffer) {
        schedule_next_frame(out);
        return true;
    }

    /* If wlroots reports an explicit empty damage region (nothing changed) and
     * we already have an active scanout buffer, skip re-uploading. */
    if (!out->force_redraw && (state->committed & WLR_OUTPUT_STATE_DAMAGE) &&
        !pixman_region32_not_empty(&state->damage) &&
        !(state->committed & WLR_OUTPUT_STATE_MODE) &&
        (out->buffers[0] && (out->buffers[0]->active_scanout || out->buffers[1]->active_scanout))) {
        struct wlr_output_event_present present = {
            .commit_seq = wlr_output->commit_seq + 1,
            .presented = true,
        };
        wlr_output_send_present(wlr_output, &present);
        schedule_next_frame(out);
        return true;
    }

    if (!ensure_output_buffers(out)) {
        return false;
    }

    /* Choose an idle scanout buffer. */
    struct wlr_saeos_buffer *dst = out->buffers[out->next_buf];
    if (dst->in_flight && out->buffers[out->next_buf ^ 1] &&
        !out->buffers[out->next_buf ^ 1]->in_flight) {
        out->next_buf ^= 1;
        dst = out->buffers[out->next_buf];
    }
    out->next_buf ^= 1;

    uint32_t dx = 0, dy = 0, dw = dst->width, dh = dst->height;
    /* wlroots damage is relative to the previous frame. VirtIO tracks
     * uploads per resource, so a different handle needs the complete image. */
    bool use_damage = false;
    if (dst->active_scanout && !out->force_redraw &&
        (state->committed & WLR_OUTPUT_STATE_DAMAGE) &&
        pixman_region32_not_empty(&state->damage)) {
        pixman_box32_t *ext = pixman_region32_extents(&state->damage);
        if (ext->x2 > ext->x1 && ext->y2 > ext->y1) {
            dx = ext->x1 > 0 ? (uint32_t)ext->x1 : 0;
            dy = ext->y1 > 0 ? (uint32_t)ext->y1 : 0;
            dw = (uint32_t)(ext->x2 - (int32_t)dx);
            dh = (uint32_t)(ext->y2 - (int32_t)dy);
            use_damage = true;
        }
    }

    /* Always copy full frame when swapping between double buffers so both stay coherent. */
    uint32_t copy_x = 0, copy_y = 0, copy_w = dst->width, copy_h = dst->height;
    copy_buffer_to_scanout(state->buffer, dst, &copy_x, &copy_y, &copy_w, &copy_h);

    uint64_t cookie = ++backend->next_cookie;
    if (backend->async_gpu) {
        struct saeos_gpu_submit sub;
        memset(&sub, 0, sizeof(sub));
        sub.flags = 0;
        sub.count = 1;
        sub.cookie = cookie;
        sub.generation = backend->topology_gen;
        sub.entries[0].output_id = out->output_id;
        sub.entries[0].mode_id = dst->mode_id;
        sub.entries[0].handle = dst->handle;
        if (use_damage && dx + dw <= dst->width && dy + dh <= dst->height && dw > 0 && dh > 0) {
            sub.entries[0].flags = SAEOS_UPDATE_DAMAGE;
            sub.entries[0].x = dx;
            sub.entries[0].y = dy;
            sub.entries[0].width = dw;
            sub.entries[0].height = dh;
        }
        if (ioctl(backend->gpu_fd, SAEOS_GPU_SUBMIT, &sub) < 0) {
            if (errno == EAGAIN) {
                /* Drain completion and retry once with refreshed topology. */
                saeos_outputs_handle_gpu_event(backend, WL_EVENT_READABLE);
                struct saeos_gpu_topology topo;
                memset(&topo, 0, sizeof(topo));
                if (ioctl(backend->gpu_fd, SAEOS_GPU_TOPOLOGY, &topo) == 0) {
                    backend->topology_gen = topo.generation;
                    sub.generation = topo.generation;
                }
                if (ioctl(backend->gpu_fd, SAEOS_GPU_SUBMIT, &sub) < 0) {
                    wlr_log_errno(WLR_ERROR, "SAEOS_GPU_SUBMIT failed");
                    return false;
                }
            } else {
                wlr_log_errno(WLR_ERROR, "SAEOS_GPU_SUBMIT failed");
                return false;
            }
        }
    } else {
        struct saeos_gpu_commit com;
        memset(&com, 0, sizeof(com));
        com.flags = 0;
        com.count = 1;
        com.cookie = cookie;
        com.entries[0].output_id = out->output_id;
        com.entries[0].mode_id = dst->mode_id;
        com.entries[0].handle = dst->handle;
        if (ioctl(backend->gpu_fd, SAEOS_GPU_COMMIT, &com) < 0) {
            wlr_log_errno(WLR_ERROR, "SAEOS_GPU_COMMIT failed");
            return false;
        }
    }

    out->force_redraw = false;
    dst->in_flight = true;
    struct wlr_output_event_present present = {
        .commit_seq = wlr_output->commit_seq + 1,
        .presented = true,
    };
    wlr_output_send_present(wlr_output, &present);
    schedule_next_frame(out);
    return true;
}

static void output_destroy(struct wlr_output *wlr_output) {
    struct wlr_saeos_output *out = (struct wlr_saeos_output *)wlr_output;
    if (out->frame_timer) {
        wl_event_source_remove(out->frame_timer);
        out->frame_timer = NULL;
    }
    for (int i = 0; i < 2; i++) {
        if (out->buffers[i]) {
            wlr_buffer_drop(&out->buffers[i]->base);
            out->buffers[i] = NULL;
        }
    }
    wl_list_remove(&out->link);
    free(out);
}

static const struct wlr_drm_format_set *output_get_primary_formats(
    struct wlr_output *wlr_output, uint32_t buffer_caps) {
    (void)buffer_caps;
    static struct wlr_drm_format_set formats = {0};
    static bool initialized = false;
    if (!initialized) {
        wlr_drm_format_set_add(&formats, DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR);
        wlr_drm_format_set_add(&formats, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR);
        wlr_drm_format_set_add(&formats, DRM_FORMAT_XBGR8888, DRM_FORMAT_MOD_LINEAR);
        initialized = true;
    }
    (void)wlr_output;
    return &formats;
}

static const struct wlr_output_impl output_impl = {
    .destroy = output_destroy,
    .commit = output_commit,
    .get_primary_formats = output_get_primary_formats,
};

bool saeos_outputs_init(struct wlr_saeos_backend *backend) {
    struct saeos_gpu_info info;
    memset(&info, 0, sizeof(info));
    if (ioctl(backend->gpu_fd, SAEOS_GPU_INFO, &info) < 0) {
        return false;
    }
    if (backend->async_gpu) {
        struct saeos_gpu_topology topo;
        memset(&topo, 0, sizeof(topo));
        if (ioctl(backend->gpu_fd, SAEOS_GPU_TOPOLOGY, &topo) == 0) {
            backend->topology_gen = topo.generation;
        }
    }

    uint32_t claim_mask = 0;
    for (uint32_t ord = 0; ord < info.output_count && ord < SAEOS_GPU_MAX_OUTPUTS; ord++) {
        struct saeos_gpu_output g_out;
        memset(&g_out, 0, sizeof(g_out));
        g_out.output_id = ord;
        if (ioctl(backend->gpu_fd, SAEOS_GPU_OUTPUT, &g_out) < 0) {
            continue;
        }
        if ((g_out.info.capabilities & SAEOS_CAP_MODESET) == 0) {
            continue;
        }

        struct wlr_saeos_output *out = calloc(1, sizeof(*out));
        if (!out) {
            continue;
        }
        out->backend = backend;
        out->output_id = g_out.output_id;
        out->current_mode_id = g_out.info.current_mode;
        wlr_output_init(&out->wlr_output, &backend->backend, &output_impl, backend->loop, NULL);

        char name[32];
        snprintf(name, sizeof(name), "SAEOS-%u", g_out.output_id);
        wlr_output_set_name(&out->wlr_output, name);
        wlr_output_set_description(&out->wlr_output, "SaeOS Native Display");

        struct wlr_output_mode *preferred = NULL;
        for (uint32_t m = 0; m < g_out.info.mode_count; m++) {
            struct saeos_gpu_mode gm;
            memset(&gm, 0, sizeof(gm));
            gm.output_id = g_out.output_id;
            gm.mode.id = m;
            if (ioctl(backend->gpu_fd, SAEOS_GPU_MODE, &gm) < 0) {
                continue;
            }
            struct wlr_output_mode *mode = calloc(1, sizeof(*mode));
            if (!mode) {
                continue;
            }
            mode->width = (int32_t)gm.mode.width;
            mode->height = (int32_t)gm.mode.height;
            mode->refresh = 60000;
            mode->preferred = (m == g_out.info.current_mode);
            wl_list_insert(out->wlr_output.modes.prev, &mode->link);
            if (mode->preferred || !preferred) {
                preferred = mode;
                out->saeos_format = gm.mode.format;
                out->drm_format = saeos_format_to_drm(gm.mode.format);
            }
        }
        if (preferred) {
            out->wlr_output.width = preferred->width;
            out->wlr_output.height = preferred->height;
            out->wlr_output.refresh = preferred->refresh;
            out->wlr_output.current_mode = preferred;
        }
        out->frame_timer = wl_event_loop_add_timer(backend->loop, frame_timer_cb, out);
        wl_list_insert(&backend->outputs, &out->link);
        claim_mask |= (1U << g_out.output_id);
        wl_signal_emit_mutable(&backend->backend.events.new_output, &out->wlr_output);
    }

    if (claim_mask == 0) {
        wlr_log(WLR_ERROR, "No modeset-capable SaeOS outputs found");
        return false;
    }
    return true;
}

void saeos_outputs_activate(struct wlr_saeos_backend *backend) {
    uint32_t mask = 0;
    struct wlr_saeos_output *out;
    wl_list_for_each(out, &backend->outputs, link) {
        mask |= (1U << out->output_id);
    }
    if (mask != 0 && ioctl(backend->gpu_fd, SAEOS_GPU_CLAIM, &mask) < 0) {
        wlr_log_errno(WLR_ERROR, "SAEOS_GPU_CLAIM(0x%x) failed", mask);
        return;
    }
    backend->seat_active = true;
    if (backend->async_gpu) {
        struct saeos_gpu_topology topo;
        memset(&topo, 0, sizeof(topo));
        if (ioctl(backend->gpu_fd, SAEOS_GPU_TOPOLOGY, &topo) == 0) {
            backend->topology_gen = topo.generation;
        }
    }
    wl_list_for_each(out, &backend->outputs, link) {
        if (out->wlr_output.enabled) {
            /* The other VT replaced scanout even if the scene didn't change. */
            out->force_redraw = true;
            pixman_region32_t damage;
            pixman_region32_init_rect(&damage, 0, 0,
                out->wlr_output.width, out->wlr_output.height);
            struct wlr_output_event_damage event = {
                .output = &out->wlr_output,
                .damage = &damage,
            };
            wl_signal_emit_mutable(&out->wlr_output.events.damage, &event);
            pixman_region32_fini(&damage);
            wlr_output_send_frame(&out->wlr_output);
        }
    }
}

void saeos_outputs_deactivate(struct wlr_saeos_backend *backend) {
    struct wlr_saeos_output *out;
    wl_list_for_each(out, &backend->outputs, link) {
        if (out->frame_timer) {
            wl_event_source_timer_update(out->frame_timer, 0);
            out->frame_pending = false;
        }
    }
}

void saeos_outputs_destroy(struct wlr_saeos_backend *backend) {
    struct wlr_saeos_output *out, *tmp;
    wl_list_for_each_safe(out, tmp, &backend->outputs, link) {
        wlr_output_destroy(&out->wlr_output);
    }
}

void saeos_outputs_handle_gpu_event(struct wlr_saeos_backend *backend, uint32_t mask) {
    (void)mask;
    if (backend->async_gpu) {
        struct saeos_gpu_result res;
        while (ioctl(backend->gpu_fd, SAEOS_GPU_RESULT, &res) == 0) {
            for (uint32_t i = 0; i < res.count && i < SAEOS_GPU_MAX_OUTPUTS; i++) {
                struct wlr_saeos_output *out;
                wl_list_for_each(out, &backend->outputs, link) {
                    if (out->output_id != res.entries[i].output_id) {
                        continue;
                    }
                    for (int b = 0; b < 2; b++) {
                        if (!out->buffers[b]) continue;
                        if (out->buffers[b]->handle == res.entries[i].retired) {
                            out->buffers[b]->in_flight = false;
                            out->buffers[b]->active_scanout = false;
                        }
                        if (out->buffers[b]->handle == res.entries[i].submitted) {
                            out->buffers[b]->in_flight = false;
                            out->buffers[b]->active_scanout = true;
                        }
                    }
                }
            }
        }
    } else {
        struct saeos_gpu_event ev;
        while (read(backend->gpu_fd, &ev, sizeof(ev)) == (ssize_t)sizeof(ev)) {
            for (uint32_t i = 0; i < ev.count && i < SAEOS_GPU_MAX_OUTPUTS; i++) {
                struct wlr_saeos_output *out;
                wl_list_for_each(out, &backend->outputs, link) {
                    if (out->output_id != ev.entries[i].output_id) continue;
                    for (int b = 0; b < 2; b++) {
                        if (!out->buffers[b]) continue;
                        if (out->buffers[b]->handle == ev.entries[i].retired ||
                            out->buffers[b]->handle == ev.entries[i].submitted) {
                            out->buffers[b]->in_flight = false;
                        }
                    }
                }
            }
        }
    }
}
