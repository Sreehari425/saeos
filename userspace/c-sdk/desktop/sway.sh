# Only the input configuration enums are needed with the native wlroots backend.
sed 's|#include <libudev.h>|struct udev; struct udev_device;|' src/libinput/src/libinput.h >sysroot/usr/include/libinput.h
# Generate the button name subset consumed by sway/input/cursor.c.
mkdir -p sysroot/usr/include/libevdev
{
cat <<'HEADER'
#pragma once
#include <linux/input-event-codes.h>
#include <string.h>
static const struct { const char *name; unsigned code; } saeos_buttons[] = {
HEADER
awk '$1=="#define" && $2 ~ /^BTN_/ {print "{\"" $2 "\", " $2 "},"}' sysroot/usr/include/linux/input-event-codes.h
cat <<'HEADER'
    {NULL, 0}
};
static inline int libevdev_event_code_from_name(unsigned type, const char *name) {
    if (type == EV_KEY)
        for (int i = 0; saeos_buttons[i].name; i++)
            if (!strcmp(saeos_buttons[i].name, name)) return saeos_buttons[i].code;
    return -1;
}
static inline const char *libevdev_event_code_get_name(unsigned type, unsigned code) {
    if (type == EV_KEY)
        for (int i = 0; saeos_buttons[i].name; i++)
            if (saeos_buttons[i].code == code) return saeos_buttons[i].name;
    return NULL;
}
HEADER
} >sysroot/usr/include/libevdev/libevdev.h
meson_port sway -Dwerror=false -Dswaybar=false -Dswaynag=false -Dtray=disabled \
    -Ddefault-wallpaper=false -Dsysconfdir=/etc -Dman-pages=disabled \
    -Dbash-completions=false -Dzsh-completions=false -Dfish-completions=false
