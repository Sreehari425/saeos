#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>
#include <drm_fourcc.h>
#include <wlr/util/log.h>
#include "saeos.h"

uint32_t saeos_format_to_drm(uint32_t saeos_format) {
    switch (saeos_format) {
    case SAEOS_FORMAT_RGBX8888:
        return DRM_FORMAT_XBGR8888;
    case SAEOS_FORMAT_BGRX8888:
    default:
        return DRM_FORMAT_XRGB8888;
    }
}

static int handle_seat_event(int fd, uint32_t mask, void *data) {
    struct wlr_saeos_backend *backend = data;
    if (mask & (WL_EVENT_HANGUP | WL_EVENT_ERROR)) {
        wlr_log(WLR_INFO, "SaeOS seat closed or revoked");
        wl_event_source_remove(backend->seat_source);
        backend->seat_source = NULL;
        return 0;
    }
    struct saeos_seat_event ev;
    while (read(fd, &ev, sizeof(ev)) == (ssize_t)sizeof(ev)) {
        switch (ev.kind) {
        case SAEOS_SEAT_EVENT_ACTIVATE:
            wlr_log(WLR_INFO, "SaeOS seat activated");
            backend->seat_active = true;
            saeos_outputs_activate(backend);
            break;
        case SAEOS_SEAT_EVENT_DEACTIVATE:
            wlr_log(WLR_INFO, "SaeOS seat deactivated");
            backend->seat_active = false;
            saeos_input_reset(backend, ev.timestamp_ns);
            saeos_outputs_deactivate(backend);
            break;
        case SAEOS_SEAT_EVENT_KEY:
            saeos_input_handle_key(backend, ev.timestamp_ns, ev.a, ev.b);
            break;
        case SAEOS_SEAT_EVENT_POINTER:
            saeos_input_handle_pointer(backend, ev.timestamp_ns,
                                       (int32_t)ev.a, (int32_t)ev.b, ev.c);
            break;
        case SAEOS_SEAT_EVENT_RESET:
            saeos_input_reset(backend, ev.timestamp_ns);
            break;
        default:
            break;
        }
    }
    return 0;
}

static int handle_gpu_event(int fd, uint32_t mask, void *data) {
    (void)fd;
    struct wlr_saeos_backend *backend = data;
    saeos_outputs_handle_gpu_event(backend, mask);
    return 0;
}

static bool backend_start(struct wlr_backend *wlr_backend) {
    struct wlr_saeos_backend *backend = saeos_backend_from_backend(wlr_backend);
    wlr_log(WLR_INFO, "Starting SaeOS backend (async=%d, seat=%d)",
            backend->async_gpu, backend->seat_fd >= 0);

    if (!saeos_outputs_init(backend)) {
        wlr_log(WLR_ERROR, "Failed to initialize SaeOS GPU outputs");
        return false;
    }
    saeos_input_register(backend);
    backend->started = true;

    if (backend->seat_fd >= 0) {
        /* Drain any initial activation event queued on VT_ACQUIRE. */
        handle_seat_event(backend->seat_fd, WL_EVENT_READABLE, backend);
    } else {
        /* Direct /dev/gpu/N/modeset mode (no VT seat): activate immediately. */
        backend->seat_active = true;
        saeos_outputs_activate(backend);
    }
    return true;
}

static void backend_destroy(struct wlr_backend *wlr_backend) {
    struct wlr_saeos_backend *backend = saeos_backend_from_backend(wlr_backend);
    if (!backend) {
        return;
    }
    wlr_backend_finish(wlr_backend);
    saeos_outputs_destroy(backend);
    saeos_input_destroy(backend);
    if (backend->seat_source) {
        wl_event_source_remove(backend->seat_source);
    }
    if (backend->gpu_source) {
        wl_event_source_remove(backend->gpu_source);
    }
    if (backend->gpu_fd >= 0) {
        ioctl(backend->gpu_fd, SAEOS_DISPLAY_RELEASE, 0);
        close(backend->gpu_fd);
    }
    if (backend->seat_fd >= 0) {
        close(backend->seat_fd);
    }
    if (backend->tty_fd >= 0) {
        close(backend->tty_fd);
    }
    free(backend);
}

static uint32_t backend_get_buffer_caps(struct wlr_backend *wlr_backend) {
    (void)wlr_backend;
    return WLR_BUFFER_CAP_DATA_PTR | WLR_BUFFER_CAP_SHM;
}

static const struct wlr_backend_impl backend_impl = {
    .start = backend_start,
    .destroy = backend_destroy,
    .get_buffer_caps = backend_get_buffer_caps,
};

bool wlr_backend_is_saeos(const struct wlr_backend *backend) {
    return backend && backend->impl == &backend_impl;
}

struct wlr_saeos_backend *saeos_backend_from_backend(struct wlr_backend *wlr_backend) {
    return (struct wlr_saeos_backend *)wlr_backend;
}

struct wlr_backend *wlr_saeos_backend_create(struct wl_event_loop *loop) {
    struct wlr_saeos_backend *backend = calloc(1, sizeof(*backend));
    if (!backend) {
        return NULL;
    }
    wlr_backend_init(&backend->backend, &backend_impl);
    backend->loop = loop;
    backend->tty_fd = -1;
    backend->seat_fd = -1;
    backend->gpu_fd = -1;
    wl_list_init(&backend->outputs);

    const char *direct_gpu = getenv("SAEOS_GPU_DEV");
    if (direct_gpu && direct_gpu[0] != '\0') {
        backend->gpu_fd = open(direct_gpu, O_RDWR | O_CLOEXEC | O_NONBLOCK);
        if (backend->gpu_fd < 0) {
            wlr_log_errno(WLR_ERROR, "Failed to open %s", direct_gpu);
            goto err;
        }
    } else {
        const char *tty_path = getenv("SAEOS_VT_TTY");
        if (!tty_path || tty_path[0] == '\0') {
            tty_path = "/dev/tty";
        }
        backend->tty_fd = open(tty_path, O_RDWR | O_CLOEXEC);
        if (backend->tty_fd >= 0) {
            int sfd = ioctl(backend->tty_fd, SAEOS_VT_ACQUIRE, 0);
            if (sfd >= 0) {
                backend->seat_fd = sfd;
                int flags = fcntl(backend->seat_fd, F_GETFL, 0);
                if (flags >= 0) {
                    fcntl(backend->seat_fd, F_SETFL, flags | O_NONBLOCK);
                }
                backend->gpu_fd = ioctl(backend->seat_fd, SAEOS_VT_OPEN_GPU, 0);
            }
        }
        if (backend->gpu_fd < 0) {
            wlr_log(WLR_INFO, "VT_ACQUIRE unavailable, falling back to /dev/gpu/0/modeset");
            backend->gpu_fd = open("/dev/gpu/0/modeset", O_RDWR | O_CLOEXEC | O_NONBLOCK);
            if (backend->gpu_fd < 0) {
                wlr_log_errno(WLR_ERROR, "Failed to open /dev/gpu/0/modeset");
                goto err;
            }
        }
    }

    struct saeos_gpu_info info;
    memset(&info, 0, sizeof(info));
    if (ioctl(backend->gpu_fd, SAEOS_GPU_INFO, &info) < 0) {
        wlr_log_errno(WLR_ERROR, "SAEOS_GPU_INFO failed");
        goto err;
    }
    backend->async_gpu = (info.capabilities & SAEOS_CAP_ASYNC) != 0;

    if (backend->seat_fd >= 0) {
        backend->seat_source = wl_event_loop_add_fd(
            loop, backend->seat_fd, WL_EVENT_READABLE, handle_seat_event, backend);
        if (!backend->seat_source) {
            goto err;
        }
    }
    backend->gpu_source = wl_event_loop_add_fd(
        loop, backend->gpu_fd, WL_EVENT_READABLE, handle_gpu_event, backend);
    if (!backend->gpu_source) {
        goto err;
    }

    saeos_input_init(backend);
    return &backend->backend;

err:
    backend_destroy(&backend->backend);
    return NULL;
}
