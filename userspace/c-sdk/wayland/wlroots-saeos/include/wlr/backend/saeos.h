#ifndef WLR_BACKEND_SAEOS_H
#define WLR_BACKEND_SAEOS_H

#include <stdbool.h>
#include <wayland-server-core.h>
#include <wlr/backend.h>

struct wlr_backend *wlr_saeos_backend_create(struct wl_event_loop *loop);
bool wlr_backend_is_saeos(const struct wlr_backend *backend);

#endif
