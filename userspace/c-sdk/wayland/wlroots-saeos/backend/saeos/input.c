#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include <stdint.h>
#include <string.h>
#include "saeos.h"

/* Linux input-event-codes.h button numbers */
#define BTN_LEFT   0x110
#define BTN_RIGHT  0x111
#define BTN_MIDDLE 0x112

/* Map AT Set-1 scancode (bit 8 = E0 prefix) to Linux evdev keycode.
 * For non-E0 Set-1 scancodes 0x01..0x58, Linux evdev keycodes are identical! */
static uint32_t set1_to_evdev(uint32_t code) {
    if ((code & 0x100) == 0) {
        return code & 0x7f;
    }
    switch (code & 0x7f) {
    case 0x1c: return 96;  /* KEY_KPENTER */
    case 0x1d: return 97;  /* KEY_RIGHTCTRL */
    case 0x35: return 98;  /* KEY_KPSLASH */
    case 0x38: return 100; /* KEY_RIGHTALT */
    case 0x47: return 102; /* KEY_HOME */
    case 0x48: return 103; /* KEY_UP */
    case 0x49: return 104; /* KEY_PAGEUP */
    case 0x4b: return 105; /* KEY_LEFT */
    case 0x4d: return 106; /* KEY_RIGHT */
    case 0x4f: return 107; /* KEY_END */
    case 0x50: return 108; /* KEY_DOWN */
    case 0x51: return 109; /* KEY_PAGEDOWN */
    case 0x52: return 110; /* KEY_INSERT */
    case 0x53: return 111; /* KEY_DELETE */
    case 0x5b: return 125; /* KEY_LEFTMETA */
    case 0x5c: return 126; /* KEY_RIGHTMETA */
    case 0x5d: return 127; /* KEY_COMPOSE */
    default:   return 0;
    }
}

static const struct wlr_keyboard_impl kb_impl = {
    .name = "saeos-keyboard",
};

static const struct wlr_pointer_impl ptr_impl = {
    .name = "saeos-pointer",
};

void saeos_input_init(struct wlr_saeos_backend *backend) {
    wlr_keyboard_init(&backend->keyboard, &kb_impl, "saeos-keyboard");
    wlr_pointer_init(&backend->pointer, &ptr_impl, "saeos-pointer");
}

void saeos_input_register(struct wlr_saeos_backend *backend) {
    if (backend->input_registered) {
        return;
    }
    backend->input_registered = true;
    wl_signal_emit_mutable(&backend->backend.events.new_input, &backend->keyboard.base);
    wl_signal_emit_mutable(&backend->backend.events.new_input, &backend->pointer.base);
}

void saeos_input_destroy(struct wlr_saeos_backend *backend) {
    if (!backend->input_registered) {
        return;
    }
    wlr_keyboard_finish(&backend->keyboard);
    wlr_pointer_finish(&backend->pointer);
    backend->input_registered = false;
}

void saeos_input_handle_key(struct wlr_saeos_backend *backend, uint64_t ts_ns,
                            uint32_t scancode, uint32_t pressed) {
    uint32_t keycode = set1_to_evdev(scancode);
    if (keycode == 0) {
        return;
    }
    struct wlr_keyboard_key_event ev = {
        .time_msec = (uint32_t)(ts_ns / 1000000ULL),
        .keycode = keycode,
        .update_state = true,
        .state = pressed ? WL_KEYBOARD_KEY_STATE_PRESSED : WL_KEYBOARD_KEY_STATE_RELEASED,
    };
    wlr_keyboard_notify_key(&backend->keyboard, &ev);
}

void saeos_input_handle_pointer(struct wlr_saeos_backend *backend, uint64_t ts_ns,
                                int32_t dx, int32_t dy, uint32_t buttons) {
    uint32_t msec = (uint32_t)(ts_ns / 1000000ULL);
    bool any = false;
    if (dx != 0 || dy != 0) {
        struct wlr_pointer_motion_event ev = {
            .pointer = &backend->pointer,
            .time_msec = msec,
            .delta_x = (double)dx,
            .delta_y = (double)dy,
            .unaccel_dx = (double)dx,
            .unaccel_dy = (double)dy,
        };
        wl_signal_emit_mutable(&backend->pointer.events.motion, &ev);
        any = true;
    }

    static const struct { uint32_t bit; uint32_t code; } btn_map[3] = {
        { 1U << 0, BTN_LEFT },
        { 1U << 1, BTN_RIGHT },
        { 1U << 2, BTN_MIDDLE },
    };
    uint32_t diff = buttons ^ backend->prev_buttons;
    for (int i = 0; i < 3; i++) {
        if (diff & btn_map[i].bit) {
            struct wlr_pointer_button_event ev = {
                .pointer = &backend->pointer,
                .time_msec = msec,
                .button = btn_map[i].code,
                .state = (buttons & btn_map[i].bit)
                    ? WL_POINTER_BUTTON_STATE_PRESSED
                    : WL_POINTER_BUTTON_STATE_RELEASED,
            };
            wl_signal_emit_mutable(&backend->pointer.events.button, &ev);
            any = true;
        }
    }
    backend->prev_buttons = buttons;
    if (any) {
        wl_signal_emit_mutable(&backend->pointer.events.frame, &backend->pointer);
    }
}

void saeos_input_reset(struct wlr_saeos_backend *backend, uint64_t ts_ns) {
    struct wlr_keyboard *kb = &backend->keyboard;
    while (kb->num_keycodes > 0) {
        struct wlr_keyboard_key_event release = {
            .time_msec = (uint32_t)(ts_ns / 1000000ULL),
            .keycode = kb->keycodes[kb->num_keycodes - 1],
            .update_state = true,
            .state = WL_KEYBOARD_KEY_STATE_RELEASED,
        };
        wlr_keyboard_notify_key(kb, &release);
    }
    if (backend->prev_buttons != 0) {
        saeos_input_handle_pointer(backend, ts_ns, 0, 0, 0);
    }
}
