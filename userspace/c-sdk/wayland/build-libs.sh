#!/usr/bin/env bash
# Cross-build core Wayland C libraries (libffi, wayland, wayland-protocols,
# pixman, libxkbcommon, xkeyboard-config) against the SaeOS dynamic C SDK.
set -euo pipefail
port="$(cd -- "$(dirname -- "$0")" && pwd)"
sdk="$(realpath "$1")"
root="$(realpath -m "$2")"
sysroot="$root/wayland/sysroot"
work="$root/wayland/work"
jobs="${SAEOS_PORT_JOBS:-$(nproc)}"

mkdir -p "$sysroot/usr/include/libdrm" "$sysroot/usr/lib/pkgconfig" "$sysroot/usr/share/pkgconfig" "$work"

# Verify distfiles are present (and match pinned hashes if present).
if [[ -f "$port/distfiles.sha256" ]]; then
    (cd "$root/distfiles" && sha256sum -c "$port/distfiles.sha256")
fi

# Install vendored drm_fourcc.h constants and headers-only xf86drm.h stubs (no libdrm required).
install -m 644 "$port/drm_fourcc.h" "$sysroot/usr/include/drm_fourcc.h"
install -m 644 "$port/drm_fourcc.h" "$sysroot/usr/include/libdrm/drm_fourcc.h"
install -m 644 "$port/xf86drm.h" "$sysroot/usr/include/xf86drm.h"
install -m 644 "$port/xf86drm.h" "$sysroot/usr/include/xf86drmMode.h"
cat > "$sysroot/usr/lib/pkgconfig/libdrm.pc" <<'EOF'
prefix=/usr
includedir=${prefix}/include
Name: libdrm
Description: SaeOS headers-only DRM fourcc constants
Version: 2.4.122
Cflags: -I${includedir} -I${includedir}/libdrm
EOF

export SAEOS_SDK="$sdk"
export SAEOS_SYSROOT="$sysroot"
export SAEOS_CLANG="${SAEOS_CLANG:-clang}"
export SAEOS_AR="${SAEOS_AR:-llvm-ar}"
export SAEOS_RANLIB="${SAEOS_RANLIB:-llvm-ranlib}"
export SAEOS_STRIP="${SAEOS_STRIP:-llvm-strip}"

cross="$root/wayland/saeos-cross.ini"
bash "$port/meson-cross.sh" "$sdk" "$sysroot" "$cross"

build_meson() {
    local name="$1"
    local tarball="$2"
    shift 2
    local stamp="$work/$name/.installed"
    if [[ -f "$stamp" ]]; then
        echo "=== $name: up to date ==="
        return 0
    fi
    echo "=== Building $name ==="
    rm -rf "$work/$name"
    mkdir -p "$work/$name"
    tar -xf "$root/distfiles/$tarball" -C "$work/$name" --strip-components=1
    local src="$work/$name"
    local bdir="$work/$name/_build"
    # Optional per-package hook
    local hook="patch_${name//[-.]/_}"
    if declare -F "$hook" >/dev/null; then
        "$hook" "$src"
    fi
    meson setup "$bdir" "$src" \
        --cross-file "$cross" \
        --prefix=/usr \
        --libdir=lib \
        --buildtype=release \
        --default-library=shared \
        "$@"
    ninja -C "$bdir" -j "$jobs"
    DESTDIR="$sysroot" ninja -C "$bdir" install
    touch "$stamp"
}

# 1. libffi 3.4.6 (autotools)
build_libffi() {
    local name="libffi-3.4.6"
    local stamp="$work/$name/.installed"
    if [[ -f "$stamp" ]]; then
        echo "=== $name: up to date ==="
        return 0
    fi
    echo "=== Building $name ==="
    rm -rf "$work/$name"
    mkdir -p "$work/$name"
    tar -xf "$root/distfiles/$name.tar.gz" -C "$work/$name" --strip-components=1
    local src="$work/$name"
    sed -i 's/| redox\*/| saeos* | redox*/' "$src/config.sub"
    # Teach libtool to build shared libraries on saeos* (same ELF dynamic rules as linux).
    sed -i 's/linux-gnu\*)/linux-gnu* | saeos*)/g' "$src/configure"
    sed -i 's/\*linux\*/*linux* | *saeos*/g' "$src/configure"
    mkdir -p "$src/_build"
    (
        cd "$src/_build"
        export CC="$port/saeos-meson-cc"
        export AR="$SAEOS_AR"
        export RANLIB="$SAEOS_RANLIB"
        export CFLAGS="-O2 -fPIC"
        export LDFLAGS="-L$sdk/lib"
        "$src/configure" \
            --build="$(sh "$src/config.guess")" \
            --host=x86_64-unknown-saeos \
            --prefix=/usr \
            --libdir=/usr/lib \
            --enable-shared \
            --disable-static \
            --disable-docs \
            --disable-multi-os-directory
        unset MAKEFLAGS MFLAGS
        make -j "$jobs"
        make DESTDIR="$sysroot" install
    )
    touch "$stamp"
}

# Patch hook for wayland-1.23.1: allow newer host wayland-scanner and avoid open_memstream.
patch_wayland_1_23_1() {
    local src="$1"
    sed -i "s/version: meson.project_version()/version: '>=' + meson.project_version()/g" "$src/src/meson.build"
    # wl_closure_print uses open_memstream solely for WAYLAND_DEBUG=1 formatting;
    # fall back cleanly to stderr when open_memstream is absent.
    sed -i 's/f = open_memstream(&buffer, &buffer_length);/f = NULL; (void)buffer; (void)buffer_length;/' "$src/src/connection.c"
}

build_libffi

build_meson wayland-1.23.1 wayland-1.23.1.tar.xz \
    -Dscanner=false \
    -Ddocumentation=false \
    -Dtests=false \
    -Ddtd_validation=false

build_meson wayland-protocols-1.38 wayland-protocols-1.38.tar.xz \
    -Dtests=false

build_meson pixman-0.44.2 pixman-0.44.2.tar.gz \
    -Dtests=disabled \
    -Ddemos=disabled \
    -Dgtk=disabled \
    -Dlibpng=disabled \
    -Dopenmp=disabled \
    -Dmmx=disabled \
    -Dssse3=disabled \
    -Da64-neon=disabled

build_meson libxkbcommon-1.7.0 libxkbcommon-1.7.0.tar.xz \
    -Denable-x11=false \
    -Denable-wayland=false \
    -Denable-docs=false \
    -Denable-tools=false \
    -Denable-xkbregistry=false \
    -Dxkb-config-root=/usr/share/X11/xkb

# xkeyboard-config is pure data; build natively and install into sysroot.
build_xkb_data() {
    local name="xkeyboard-config-2.43"
    local stamp="$work/$name/.installed"
    if [[ -f "$stamp" ]]; then
        echo "=== $name: up to date ==="
        return 0
    fi
    echo "=== Installing $name ==="
    rm -rf "$work/$name"
    mkdir -p "$work/$name"
    tar -xf "$root/distfiles/$name.tar.xz" -C "$work/$name" --strip-components=1
    meson setup "$work/$name/_build" "$work/$name" \
        --prefix=/usr \
        --datadir=share \
        -Dxorg-rules-symlinks=true \
        -Dcompat-rules=true
    DESTDIR="$sysroot" ninja -C "$work/$name/_build" install
    touch "$stamp"
}

build_xkb_data

echo "=== Core Wayland libraries built successfully in $sysroot ==="
