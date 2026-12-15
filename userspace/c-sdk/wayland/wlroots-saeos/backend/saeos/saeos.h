#ifndef BACKEND_SAEOS_H
#define BACKEND_SAEOS_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <saeos/display.h>
#include <wayland-server-core.h>
#include <wlr/backend/interface.h>
#include <wlr/backend/saeos.h>
#include <wlr/interfaces/wlr_buffer.h>
#include <wlr/interfaces/wlr_keyboard.h>
#include <wlr/interfaces/wlr_output.h>
#include <wlr/interfaces/wlr_pointer.h>

struct wlr_saeos_buffer {
    struct wlr_buffer base;
    int gpu_fd;
    uint32_t handle;
    uint32_t mode_id;
    uint32_t width;
    uint32_t height;
    uint32_t stride;
    uint32_t drm_format;
    size_t size;
    void *data;
    bool in_flight;
    bool active_scanout;
};

struct wlr_saeos_output {
    struct wlr_output wlr_output;
    struct wlr_saeos_backend *backend;
    struct wl_list link;

    uint32_t output_id;
    uint32_t current_mode_id;
    uint32_t saeos_format;
    uint32_t drm_format;
    struct wlr_saeos_buffer *buffers[2];
    int next_buf;
    struct wl_event_source *frame_timer;
    bool frame_pending;
    bool force_redraw;
};

struct wlr_saeos_backend {
    struct wlr_backend backend;
    struct wl_event_loop *loop;

    int tty_fd;
    int seat_fd;
    int gpu_fd;
    bool started;
    bool seat_active;
    bool async_gpu;
    uint64_t topology_gen;
    uint64_t next_cookie;

    struct wl_event_source *seat_source;
    struct wl_event_source *gpu_source;
    struct wl_list outputs;

    struct wlr_keyboard keyboard;
    struct wlr_pointer pointer;
    bool input_registered;
    uint32_t prev_buttons;
};

struct wlr_saeos_backend *saeos_backend_from_backend(struct wlr_backend *wlr_backend);
uint32_t saeos_format_to_drm(uint32_t saeos_format);

bool saeos_outputs_init(struct wlr_saeos_backend *backend);
void saeos_outputs_activate(struct wlr_saeos_backend *backend);
void saeos_outputs_deactivate(struct wlr_saeos_backend *backend);
void saeos_outputs_destroy(struct wlr_saeos_backend *backend);
void saeos_outputs_handle_gpu_event(struct wlr_saeos_backend *backend, uint32_t mask);

void saeos_input_init(struct wlr_saeos_backend *backend);
void saeos_input_register(struct wlr_saeos_backend *backend);
void saeos_input_destroy(struct wlr_saeos_backend *backend);
void saeos_input_handle_key(struct wlr_saeos_backend *backend, uint64_t ts_ns,
                            uint32_t scancode, uint32_t pressed);
void saeos_input_handle_pointer(struct wlr_saeos_backend *backend, uint64_t ts_ns,
                                int32_t dx, int32_t dy, uint32_t buttons);
void saeos_input_reset(struct wlr_saeos_backend *backend, uint64_t ts_ns);

#endif
