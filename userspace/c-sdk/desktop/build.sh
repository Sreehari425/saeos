#!/usr/bin/env bash
set -euo pipefail
unset MAKEFLAGS MFLAGS
port=$(realpath "${DESKTOP_PORT:-$(dirname "$0")}")
wl=$(realpath "$port/../wayland")
export SAEOS_SDK=$(realpath "$1")
base=$(realpath "$2/wayland/sysroot")
root=$(realpath "$3")
export SAEOS_SYSROOT="$root/sysroot"
export CC="$wl/saeos-meson-cc" PKG_CONFIG="$wl/saeos-pkg-config"
export AR=llvm-ar RANLIB=llvm-ranlib
jobs=${SAEOS_PORT_JOBS:-8}
cd "$root"
export CCACHE_DIR="$root/ccache"
mkdir -p sysroot src build
# Reinstalling generated headers changes their mtimes and otherwise makes
# every interactive launch recompile nearly all desktop libraries.
key=$(
    find "$port" "$base" "$SAEOS_SDK/include" "$SAEOS_SDK/lib" "$root/llvm/stage" \
        -type f -print0 | sort -z | xargs -0 sha256sum
    sha256sum "$wl/meson-cross.sh" "$CC" "$PKG_CONFIG"
    "${SAEOS_CLANG:-clang}" --version
)
key=$(printf '%s' "$key" | sha256sum)
if [[ -f build/desktop.key && $(<build/desktop.key) == "$key" &&
      -x sysroot/usr/bin/sway && -x sysroot/usr/bin/swaymsg && -x sysroot/usr/bin/foot ]]; then
    echo "Desktop ports are current"
    exit 0
fi
cp -a "$base/." sysroot/
install -m644 "$port"/include/*.h sysroot/usr/include/
bash "$wl/meson-cross.sh" "$SAEOS_SDK" "$SAEOS_SYSROOT" "$root/cross.ini"
while read -r hash file; do
    name=$(sed -E 's/[-_][0-9].*//' <<< "$file")
    patchfile="$port/$name.patch"
    if [[ -f $patchfile ]]; then
        hash+="-$(sha256sum <"$patchfile" | cut -d' ' -f1)"
    fi
    if [[ ! -f src/$name/.prepared || $(cat "src/$name/.prepared") != "$hash" ]]; then
        mkdir -p "src/$name"
        tar -xf "distfiles/$file" --strip-components=1 -C "src/$name"
        if [[ -f $patchfile ]]; then
            patch -d "src/$name" --batch --fuzz=0 -p1 <"$patchfile"
        fi
        echo "$hash" >"src/$name/.prepared"
    fi
done < "$port/distfiles.sha256"
meson_port() {
    local name=$1
    shift
    local setup=()
    if [[ -f build/$name/build.ninja ]]; then
        setup+=(--reconfigure)
    fi
    env -u CC -u PKG_CONFIG meson setup "${setup[@]}" "build/$name" "src/$name" \
        --cross-file "$root/cross.ini" --prefix=/usr --libdir=lib --buildtype=release \
        --wrap-mode=nodownload -Dauto_features=disabled "$@"
    ninja -k 0 -C "build/$name" -j "$jobs"
    DESTDIR="$SAEOS_SYSROOT" meson install --no-rebuild -C "build/$name"
}
cmake_port() {
    local name=$1
    shift
    cmake -G Ninja -S "src/$name" -B "build/$name" -DCMAKE_SYSTEM_NAME=Linux \
        -DCMAKE_C_COMPILER="$CC" -DCMAKE_INSTALL_PREFIX=/usr -DCMAKE_INSTALL_LIBDIR=lib \
        -DCMAKE_BUILD_TYPE=Release -DCMAKE_FIND_ROOT_PATH="$SAEOS_SYSROOT" \
        -DCMAKE_FIND_ROOT_PATH_MODE_LIBRARY=ONLY -DCMAKE_FIND_ROOT_PATH_MODE_INCLUDE=ONLY \
        -DCMAKE_FIND_ROOT_PATH_MODE_PACKAGE=ONLY -DCMAKE_FIND_ROOT_PATH_MODE_PROGRAM=NEVER \
        -DBUILD_SHARED_LIBS=ON -DBUILD_TESTING=OFF "$@"
    ninja -k 0 -C "build/$name" -j "$jobs"
    DESTDIR="$SAEOS_SYSROOT" cmake --install "build/$name"
}
meson_port wayland-protocols -Dtests=false
meson_port tllist
cmake_port zlib -DZLIB_BUILD_EXAMPLES=OFF
cmake_port expat -DEXPAT_BUILD_TOOLS=OFF -DEXPAT_BUILD_EXAMPLES=OFF -DEXPAT_BUILD_TESTS=OFF -DEXPAT_BUILD_DOCS=OFF
cmake_port libpng1.6 -DPNG_TESTS=OFF -DPNG_TOOLS=OFF -DPNG_STATIC=OFF
meson_port freetype -Dzlib=system -Dpng=enabled
# SaeOS has random() but lacks the separate BSD state APIs.
meson_port fontconfig -Dcache-build=disabled
meson_port fribidi -Ddocs=false -Dtests=false -Dbin=false
# Both SaeOS locales always use a decimal point.
meson_port fcft -Dsvg-backend=none -Dwerror=false
cmake_port pcre2 -DPCRE2_BUILD_PCRE2GREP=OFF -DPCRE2_BUILD_TESTS=OFF
cmake_port json-c -DCMAKE_POLICY_VERSION_MINIMUM=3.5 -DDISABLE_WERROR=ON -DBUILD_STATIC_LIBS=OFF
install -Dm644 src/libevdev/include/linux/linux/input-event-codes.h sysroot/usr/include/linux/input-event-codes.h
# Only the standalone terminal is installed. No syslog service runs on SaeOS.
meson_port foot -Dc_args="-D__STDC_ISO_10646__=201706L -DSIGRTMAX=65" -Dc_link_args="-lpcre2-posix -lpcre2-8 -Wl,-rpath,/usr/lib" -Dtests=false -Dthemes=false -Dime=false -Dutmp-backend=none -Dwerror=false
meson_port cairo -Dfontconfig=enabled -Dfreetype=enabled -Dpng=enabled -Dzlib=enabled -Dc_link_args="$root/llvm/stage/lib/saeos/libclang_rt.builtins.a -Wl,-rpath,/usr/lib"
(
    mkdir -p build/libiconv
    cd build/libiconv
    if [[ ! -e Makefile ]]; then
        ../../src/libiconv/configure --host=x86_64-unknown-linux-gnu --prefix=/usr --disable-static --disable-nls --without-libiconv-prefix --disable-rpath
    fi
    make lib/localcharset.h
    make -C lib -j"$jobs" install DESTDIR="$SAEOS_SYSROOT"
    install -m644 include/iconv.h.inst "$SAEOS_SYSROOT/usr/include/iconv.h"
)
mkdir -p sysroot/usr/include/sys
printf '#include <poll.h>\n' >sysroot/usr/include/sys/poll.h
meson_port 33934de09af6a6627eb44e310a8079df009abdbb
source "$port/glib.sh"
source "$port/text.sh"
source "$port/sway.sh"
printf '%s\n' "$key" >build/desktop.key
