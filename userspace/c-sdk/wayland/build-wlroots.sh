#!/usr/bin/env bash
# Cross-build wlroots 0.18.2 (Pixman + backend/saeos), tinywl, and saeos-wl-demo.
set -euo pipefail
port="$(cd -- "$(dirname -- "$0")" && pwd)"
sdk="$(realpath "$1")"
root="$(realpath -m "$2")"
sysroot="$root/wayland/sysroot"
work="$root/wayland/work"
cross="$root/wayland/saeos-cross.ini"
jobs="${SAEOS_PORT_JOBS:-$(nproc)}"

export SAEOS_SDK="$sdk"
export SAEOS_SYSROOT="$sysroot"
export SAEOS_CLANG="${SAEOS_CLANG:-clang}"
export SAEOS_AR="${SAEOS_AR:-llvm-ar}"
export SAEOS_RANLIB="${SAEOS_RANLIB:-llvm-ranlib}"
export SAEOS_STRIP="${SAEOS_STRIP:-llvm-strip}"

wlr_src="$work/wlroots-0.18.2"
wlr_build="$wlr_src/_build"
wlr_stamp="$wlr_src/.installed"

if [[ ! -f "$wlr_stamp" || "$0" -nt "$wlr_stamp" ]] ||
    [[ -n "$(find "$port/wlroots-saeos" -type f -newer "$wlr_stamp" -print -quit)" ]]; then
    echo "=== Building wlroots-0.18.2 (Pixman + backend/saeos) ==="
    rm -rf "$wlr_src"
    mkdir -p "$wlr_src"
    tar -xf "$root/distfiles/wlroots-0.18.2.tar.gz" -C "$wlr_src" --strip-components=1

    # Copy our SaeOS backend and public header into the wlroots tree.
    cp -r "$port/wlroots-saeos/backend/saeos" "$wlr_src/backend/saeos"
    install -m 644 "$port/wlroots-saeos/include/wlr/backend/saeos.h" \
        "$wlr_src/include/wlr/backend/saeos.h"

    # Patch meson_options.txt / meson.build / backend/meson.build / backend/backend.c
    python3 - "$wlr_src" <<'PY'
from pathlib import Path
import sys

root = Path(sys.argv[1])

# 1. Add 'saeos' backend option to meson_options.txt
opts = root / "meson_options.txt"
t = opts.read_text()
if "'saeos'" not in t:
    t = t.replace("'drm', 'libinput', 'x11'", "'drm', 'libinput', 'x11', 'saeos'")
    opts.write_text(t)

# 2. Allow building without libdrm on saeos (drm_fourcc.h is vendored in sysroot)
mb = root / "meson.build"
t = mb.read_text()
t = t.replace(
    "drm = dependency('libdrm', version: '>=2.4.122')",
    "drm = dependency('libdrm', version: '>=2.4.122', required: host_machine.system() != 'saeos')",
)
t = t.replace(
    "drm_full = dependency('libdrm', version: '>=2.4.122')",
    "drm_full = dependency('libdrm', version: '>=2.4.122', required: host_machine.system() != 'saeos')",
)
# Ensure backend/saeos is registered in features
if "'saeos-backend'" not in t:
    t = t.replace(
        "'x11-backend': false,",
        "'x11-backend': false,\n\t'saeos-backend': false,",
    )
mb.write_text(t)

# 3. backend/meson.build: include 'saeos' backend
bmb = root / "backend/meson.build"
t = bmb.read_text()
if "'saeos'" not in t:
    t = t.replace(
        "all_backends = ['drm', 'libinput', 'x11']",
        "all_backends = ['drm', 'libinput', 'x11', 'saeos']",
    )
    t = t.replace(
        "if 'x11' in backends",
        "if 'saeos' in backends\n\tsubdir('saeos')\n\tfeatures += { 'saeos-backend': true }\nendif\n\nif 'x11' in backends",
    )
    bmb.write_text(t)

# 4. include/wlr/config.h.in & include/wlr/backend/meson.build
cfg = root / "include/wlr/config.h.in"
if cfg.exists():
    t = cfg.read_text()
    if "WLR_HAS_SAEOS_BACKEND" not in t:
        t += "\n#mesondefine WLR_HAS_SAEOS_BACKEND\n"
        cfg.write_text(t)

hmb = root / "include/wlr/backend/meson.build"
if hmb.exists():
    t = hmb.read_text()
    if "'saeos.h'" not in t:
        t = t.replace("'headless.h',", "'headless.h',\n\t'saeos.h',")
        hmb.write_text(t)

# 5. backend/backend.c: autocreate SaeOS backend when WLR_HAS_SAEOS_BACKEND is set
bc = root / "backend/backend.c"
t = bc.read_text()
if "wlr/backend/saeos.h" not in t:
    t = "#include <wlr/config.h>\n#if WLR_HAS_SAEOS_BACKEND\n#include <wlr/backend/saeos.h>\n#endif\n" + t
    hook = """
#if WLR_HAS_SAEOS_BACKEND
	struct wlr_backend *saeos = wlr_saeos_backend_create(loop);
	if (saeos != NULL) {
		wlr_multi_backend_add(multi, saeos);
		if (!auto_backend_monitor_create(multi, saeos)) {
			goto error;
		}
		goto success;
	}
#endif
"""
    t = t.replace(
        "\t// Attempt DRM+libinput",
        hook + "\t// Attempt DRM+libinput",
    )
    bc.write_text(t)

# 6. util/shm.c: use memfd_create + F_DUPFD_CLOEXEC in allocate_shm_file_pair on SaeOS
shm = root / "util/shm.c"
t = shm.read_text()
if "memfd_create" not in t:
    saeos_pair = """bool allocate_shm_file_pair(size_t size, int *rw_fd_ptr, int *ro_fd_ptr) {
#ifdef __saeos__
\t{
\t\tint rw_fd = memfd_create("wlroots-shm", MFD_CLOEXEC);
\t\tif (rw_fd < 0) {
\t\t\treturn false;
\t\t}
\t\tint ret;
\t\tdo {
\t\t\tret = ftruncate(rw_fd, size);
\t\t} while (ret < 0 && errno == EINTR);
\t\tif (ret < 0) {
\t\t\tclose(rw_fd);
\t\t\treturn false;
\t\t}
\t\tint ro_fd = fcntl(rw_fd, F_DUPFD_CLOEXEC, 0);
\t\tif (ro_fd < 0) {
\t\t\tclose(rw_fd);
\t\t\treturn false;
\t\t}
\t\t*rw_fd_ptr = rw_fd;
\t\t*ro_fd_ptr = ro_fd;
\t\treturn true;
\t}
#endif
"""
    t = t.replace(
        "bool allocate_shm_file_pair(size_t size, int *rw_fd_ptr, int *ro_fd_ptr) {\n",
        saeos_pair,
    )
    shm.write_text(t)
PY

    meson setup "$wlr_build" "$wlr_src" \
        --cross-file "$cross" \
        --prefix=/usr \
        --libdir=lib \
        --buildtype=release \
        --default-library=shared \
        -Dwerror=false \
        -Dbackends=saeos \
        -Drenderers= \
        -Dallocators= \
        -Dsession=disabled \
        -Dxwayland=disabled \
        -Dexamples=false \
        -Dxcb-errors=disabled \
        -Dcolor-management=disabled

    ninja -C "$wlr_build" -j "$jobs"
    DESTDIR="$sysroot" ninja -C "$wlr_build" install
    touch "$wlr_stamp"
fi

echo "=== Building tinywl and saeos-wl-demo ==="
mkdir -p "$sysroot/usr/bin" "$work/apps"
printf '#ifndef _SAEOS_GETOPT_H\n#define _SAEOS_GETOPT_H\n#include <unistd.h>\n#endif\n' > "$sysroot/usr/include/getopt.h"

xdg_xml="$sysroot/usr/share/wayland-protocols/stable/xdg-shell/xdg-shell.xml"
wayland-scanner server-header "$xdg_xml" "$work/apps/xdg-shell-protocol.h"
wayland-scanner client-header "$xdg_xml" "$work/apps/xdg-shell-client-protocol.h"
wayland-scanner private-code  "$xdg_xml" "$work/apps/xdg-shell-protocol.c"

"$port/saeos-meson-cc" -O2 -DWLR_USE_UNSTABLE -I"$work/apps" \
    "$wlr_src/tinywl/tinywl.c" "$work/apps/xdg-shell-protocol.c" \
    $(SAEOS_SYSROOT="$sysroot" "$port/saeos-pkg-config" --cflags --libs wlroots-0.18 wayland-server xkbcommon pixman-1) \
    -Wl,-rpath,/usr/lib -o "$sysroot/usr/bin/tinywl"

"$port/saeos-meson-cc" -O2 -I"$work/apps" \
    "$port/saeos-wl-demo.c" "$work/apps/xdg-shell-protocol.c" \
    $(SAEOS_SYSROOT="$sysroot" "$port/saeos-pkg-config" --cflags --libs wayland-client) \
    -Wl,-rpath,/usr/lib -o "$sysroot/usr/bin/saeos-wl-demo"

# Stage dereferenced XKB data (mkinitramfs supports regular files and directories).
rm -rf "$root/wayland/stage/xkb"
mkdir -p "$root/wayland/stage"
cp -rL "$sysroot/usr/share/X11/xkb" "$root/wayland/stage/xkb"

echo "=== wlroots, tinywl, and saeos-wl-demo built successfully ==="
