/* Minimal Wayland client (wl_shm + xdg_shell) for SaeOS graphics testing. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>
#include <wayland-client.h>

#include "xdg-shell-client-protocol.h"

struct demo_state {
    struct wl_display *display;
    struct wl_registry *registry;
    struct wl_compositor *compositor;
    struct wl_shm *shm;
    struct wl_seat *seat;
    struct wl_keyboard *keyboard;
    struct xdg_wm_base *wm_base;
    struct wl_surface *surface;
    struct xdg_surface *xdg_surface;
    struct xdg_toplevel *xdg_toplevel;
    struct wl_buffer *current_buffer;

    int width;
    int height;
    uint32_t color;
    bool solid;
    bool ready_marker;
    bool exit_after_commit;
    bool announced;
    bool running;
};

static struct wl_buffer *create_shm_buffer(struct demo_state *s) {
    int stride = s->width * 4;
    size_t size = (size_t)stride * (size_t)s->height;
    int fd = memfd_create("saeos-wl-demo", MFD_CLOEXEC);
    if (fd < 0) {
        perror("memfd_create");
        return NULL;
    }
    if (ftruncate(fd, (off_t)size) < 0) {
        perror("ftruncate");
        close(fd);
        return NULL;
    }
    uint32_t *pixels = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (pixels == MAP_FAILED) {
        perror("mmap");
        close(fd);
        return NULL;
    }
    uint32_t fill = 0xff000000U | (s->color & 0x00ffffffU);
    uint32_t border = 0xffffffffU;
    for (int y = 0; y < s->height; y++) {
        for (int x = 0; x < s->width; x++) {
            bool is_edge = !s->solid && (x < 4 || y < 4 || x >= s->width - 4 || y >= s->height - 4);
            pixels[y * s->width + x] = is_edge ? border : fill;
        }
    }
    munmap(pixels, size);

    struct wl_shm_pool *pool = wl_shm_create_pool(s->shm, fd, (int32_t)size);
    struct wl_buffer *buffer = wl_shm_pool_create_buffer(
        pool, 0, s->width, s->height, stride, WL_SHM_FORMAT_XRGB8888);
    wl_shm_pool_destroy(pool);
    close(fd);
    return buffer;
}

static void buffer_release(void *data, struct wl_buffer *buffer) {
    struct demo_state *s = data;
    if (buffer != s->current_buffer) {
        wl_buffer_destroy(buffer);
    }
}

static const struct wl_buffer_listener buffer_listener = {
    .release = buffer_release,
};

static void draw_frame(struct demo_state *s) {
    struct wl_buffer *buf = create_shm_buffer(s);
    if (!buf) {
        return;
    }
    if (s->current_buffer) {
        wl_buffer_destroy(s->current_buffer);
    }
    s->current_buffer = buf;
    wl_buffer_add_listener(buf, &buffer_listener, s);
    wl_surface_attach(s->surface, buf, 0, 0);
    wl_surface_damage_buffer(s->surface, 0, 0, s->width, s->height);
    wl_surface_commit(s->surface);
}

static void xdg_wm_base_ping(void *data, struct xdg_wm_base *wm_base, uint32_t serial) {
    (void)data;
    xdg_wm_base_pong(wm_base, serial);
}

static const struct xdg_wm_base_listener wm_base_listener = {
    .ping = xdg_wm_base_ping,
};

static void xdg_surface_configure(void *data, struct xdg_surface *xdg_surface, uint32_t serial) {
    struct demo_state *s = data;
    xdg_surface_ack_configure(xdg_surface, serial);
    if (!s->current_buffer) {
        draw_frame(s);
    }
}

static const struct xdg_surface_listener xdg_surface_listener = {
    .configure = xdg_surface_configure,
};

static void xdg_toplevel_configure(
    void *data, struct xdg_toplevel *toplevel, int32_t width, int32_t height,
    struct wl_array *states) {
    (void)toplevel;
    (void)states;
    struct demo_state *s = data;
    if (width > 0 && height > 0) {
        s->width = width;
        s->height = height;
    }
}

static void xdg_toplevel_close(void *data, struct xdg_toplevel *toplevel) {
    (void)toplevel;
    struct demo_state *s = data;
    s->running = false;
}

static const struct xdg_toplevel_listener xdg_toplevel_listener = {
    .configure = xdg_toplevel_configure,
    .close = xdg_toplevel_close,
};

static void kb_keymap(void *data, struct wl_keyboard *kb, uint32_t format, int32_t fd, uint32_t size) {
    (void)data;
    (void)kb;
    (void)format;
    (void)size;
    close(fd);
}

static void kb_enter(void *data, struct wl_keyboard *kb, uint32_t serial,
                     struct wl_surface *surface, struct wl_array *keys) {
    (void)data; (void)kb; (void)serial; (void)surface; (void)keys;
}

static void kb_leave(void *data, struct wl_keyboard *kb, uint32_t serial, struct wl_surface *surface) {
    (void)data; (void)kb; (void)serial; (void)surface;
}

static void kb_key(void *data, struct wl_keyboard *kb, uint32_t serial,
                   uint32_t time, uint32_t key, uint32_t state) {
    (void)kb; (void)serial; (void)time;
    struct demo_state *s = data;
    if (state != WL_KEYBOARD_KEY_STATE_PRESSED) {
        return;
    }
    /* Linux evdev: KEY_ESC=1, KEY_Q=16, KEY_SPACE=57 */
    if (key == 1 || key == 16) {
        s->running = false;
    } else if (key == 57) {
        static const uint32_t palette[] = { 0x3366cc, 0x22aa66, 0xcc4433, 0x9944cc };
        static size_t idx = 0;
        idx = (idx + 1) % (sizeof(palette) / sizeof(palette[0]));
        s->color = palette[idx];
        draw_frame(s);
    }
}

static void kb_modifiers(void *data, struct wl_keyboard *kb, uint32_t serial,
                         uint32_t depressed, uint32_t latched, uint32_t locked, uint32_t group) {
    (void)data; (void)kb; (void)serial; (void)depressed; (void)latched; (void)locked; (void)group;
}

static void kb_repeat_info(void *data, struct wl_keyboard *kb, int32_t rate, int32_t delay) {
    (void)data; (void)kb; (void)rate; (void)delay;
}

static const struct wl_keyboard_listener keyboard_listener = {
    .keymap = kb_keymap,
    .enter = kb_enter,
    .leave = kb_leave,
    .key = kb_key,
    .modifiers = kb_modifiers,
    .repeat_info = kb_repeat_info,
};

static void seat_capabilities(void *data, struct wl_seat *seat, uint32_t caps) {
    struct demo_state *s = data;
    if ((caps & WL_SEAT_CAPABILITY_KEYBOARD) && !s->keyboard) {
        s->keyboard = wl_seat_get_keyboard(seat);
        wl_keyboard_add_listener(s->keyboard, &keyboard_listener, s);
    }
}

static void seat_name(void *data, struct wl_seat *seat, const char *name) {
    (void)data; (void)seat; (void)name;
}

static const struct wl_seat_listener seat_listener = {
    .capabilities = seat_capabilities,
    .name = seat_name,
};

static void registry_global(void *data, struct wl_registry *registry,
                            uint32_t name, const char *interface, uint32_t version) {
    struct demo_state *s = data;
    (void)version;
    if (strcmp(interface, wl_compositor_interface.name) == 0) {
        s->compositor = wl_registry_bind(registry, name, &wl_compositor_interface, 4);
    } else if (strcmp(interface, wl_shm_interface.name) == 0) {
        s->shm = wl_registry_bind(registry, name, &wl_shm_interface, 1);
    } else if (strcmp(interface, xdg_wm_base_interface.name) == 0) {
        s->wm_base = wl_registry_bind(registry, name, &xdg_wm_base_interface, 1);
        xdg_wm_base_add_listener(s->wm_base, &wm_base_listener, s);
    } else if (strcmp(interface, wl_seat_interface.name) == 0) {
        s->seat = wl_registry_bind(registry, name, &wl_seat_interface, 5);
        wl_seat_add_listener(s->seat, &seat_listener, s);
    }
}

static void registry_global_remove(void *data, struct wl_registry *registry, uint32_t name) {
    (void)data; (void)registry; (void)name;
}

static const struct wl_registry_listener registry_listener = {
    .global = registry_global,
    .global_remove = registry_global_remove,
};

int main(int argc, char **argv) {
    struct demo_state s = {
        .width = 480,
        .height = 320,
        .color = 0x3366cc,
        .solid = false,
        .ready_marker = false,
        .announced = false,
        .running = true,
    };

    for (int i = 1; i < argc; i++) {
        if (strcmp(argv[i], "--color") == 0 && i + 1 < argc) {
            s.color = (uint32_t)strtoul(argv[++i], NULL, 16);
        } else if (strcmp(argv[i], "--width") == 0 && i + 1 < argc) {
            s.width = atoi(argv[++i]);
        } else if (strcmp(argv[i], "--height") == 0 && i + 1 < argc) {
            s.height = atoi(argv[++i]);
        } else if (strcmp(argv[i], "--solid") == 0) {
            s.solid = true;
        } else if (strcmp(argv[i], "--ready-marker") == 0) {
            s.ready_marker = true;
        } else if (strcmp(argv[i], "--exit-after-commit") == 0) {
            s.exit_after_commit = true;
        }
    }

    s.display = wl_display_connect(NULL);
    if (!s.display) {
        fprintf(stderr, "saeos-wl-demo: failed to connect to Wayland display\n");
        return 1;
    }

    s.registry = wl_display_get_registry(s.display);
    wl_registry_add_listener(s.registry, &registry_listener, &s);
    wl_display_roundtrip(s.display);

    if (!s.compositor || !s.shm || !s.wm_base) {
        fprintf(stderr, "saeos-wl-demo: missing required Wayland globals\n");
        return 1;
    }

    s.surface = wl_compositor_create_surface(s.compositor);
    s.xdg_surface = xdg_wm_base_get_xdg_surface(s.wm_base, s.surface);
    xdg_surface_add_listener(s.xdg_surface, &xdg_surface_listener, &s);
    s.xdg_toplevel = xdg_surface_get_toplevel(s.xdg_surface);
    xdg_toplevel_add_listener(s.xdg_toplevel, &xdg_toplevel_listener, &s);
    xdg_toplevel_set_title(s.xdg_toplevel, "SaeOS Wayland Demo");
    wl_surface_commit(s.surface);

    while (s.running && wl_display_dispatch(s.display) != -1) {
        if (s.ready_marker && s.current_buffer && !s.announced) {
            s.announced = true;
            wl_display_flush(s.display);
            usleep(250000);
            fprintf(stdout, "saeos-wl-demo: committed\n");
            fflush(stdout);
            if (s.exit_after_commit) {
                usleep(500000);
                kill(0, SIGTERM);
                s.running = false;
            }
        }
    }

    if (s.keyboard) wl_keyboard_destroy(s.keyboard);
    if (s.seat) wl_seat_destroy(s.seat);
    xdg_toplevel_destroy(s.xdg_toplevel);
    xdg_surface_destroy(s.xdg_surface);
    wl_surface_destroy(s.surface);
    xdg_wm_base_destroy(s.wm_base);
    wl_shm_destroy(s.shm);
    wl_compositor_destroy(s.compositor);
    wl_registry_destroy(s.registry);
    wl_display_disconnect(s.display);
    return 0;
}
