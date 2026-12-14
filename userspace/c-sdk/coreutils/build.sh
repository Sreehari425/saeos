#!/usr/bin/env bash
# Cross-build dynamically linked GNU Coreutils 9.7 for SaeOS (DynaSae PIE + libstdbuf.so).
set -euo pipefail

sdk="$(cd -- "$1" && pwd)"
ports="$(cd -- "$2" && pwd)"
here="$(cd -- "$(dirname -- "$0")" && pwd)"

tarball="$ports/coreutils/coreutils-source.tar.gz"
tarball_sha="$ports/coreutils/coreutils-source.sha256"
out="$ports/coreutils-bin"
stamp="$out/.stamp"

if [[ ! -f "$tarball" ]]; then
    echo "missing $tarball (run make coreutils-source first)" >&2
    exit 1
fi

want="$(
    {
        cat "$tarball_sha"
        sha256sum "$here/configure-flags.sh" "$here/build.sh" "$sdk/lib/libc.so.1" "$sdk/include/termios.h" "$sdk/include/unistd.h"
    } | sha256sum | awk '{print $1}'
)"

if [[ -f "$stamp" ]] && [[ "$(cat "$stamp")" == "$want" ]] && [[ -x "$out/bin/ls" ]] && [[ -x "$out/bin/stty" ]] && [[ -x "$out/bin/tty" ]]; then
    echo "coreutils-port: up to date ($out)"
    exit 0
fi

work="$ports/coreutils-build"
rm -rf "$work" "$out.tmp"
mkdir -p "$work/src" "$work/build" "$out.tmp/bin" "$out.tmp/libexec/coreutils"

# Wrapper around saeos-cc that compiles PIC/PIE and links dynamic PIE executables
# by default, while honoring -shared (for libstdbuf.so) without adding -pie.
cc_wrap="$work/saeos-cc-dyn"
cat > "$cc_wrap" <<EOF
#!/usr/bin/env bash
set -euo pipefail
link=true
shared=false
for arg in "\$@"; do
    case "\$arg" in
        -c|-S|-E|-M|-MM|-fsyntax-only|--version|-dump*|-print-*) link=false ;;
        -shared) shared=true ;;
    esac
done
if "\$link" && ! "\$shared"; then
    exec "$sdk/saeos-cc" -pie "\$@"
fi
exec "$sdk/saeos-cc" -fPIC "\$@"
EOF
chmod +x "$cc_wrap"

tar -xzf "$tarball" -C "$work/src" --strip-components=1

# shellcheck source=configure-flags.sh
source "$here/configure-flags.sh"

cd "$work/build"
CC="$cc_wrap" \
AR="${SAEOS_AR:-llvm-ar}" \
RANLIB="${SAEOS_RANLIB:-llvm-ranlib}" \
CFLAGS="-O2 -fPIE" \
LDFLAGS="" \
ac_cv_func_fork_works=yes \
ac_cv_func_vfork_works=no \
gl_cv_func_mbrtowc_incomplete_state=yes \
gl_cv_func_mbrtowc_sanitycheck=yes \
gl_cv_func_nanosleep=yes \
gl_cv_func_sleep_works=yes \
gl_cv_func_getcwd_path_max=yes \
gl_cv_func_getcwd_null=yes \
gl_cv_func_getcwd_posix_signature=yes \
fu_cv_sys_mounted_fread=no \
FORCE_UNSAFE_CONFIGURE=1 \
"$work/src/configure" \
    --host=x86_64-pc-linux-gnu \
    --prefix=/usr \
    --bindir=/bin \
    --libexecdir=/usr/libexec \
    "${coreutils_configure_flags[@]}"

jobs="$(nproc 2>/dev/null || echo 4)"
make -j"$jobs" \
    SUBDIRS=. \
    INFO_DEPS= \
    man1_MANS= \
    HELP2MAN=true \
    MAKEINFO=true \
    ACLOCAL=true \
    AUTOCONF=true \
    AUTOHEADER=true \
    AUTOMAKE=true \
    all

strip_bin="${SAEOS_STRIP:-llvm-strip}"
if ! command -v "$strip_bin" >/dev/null 2>&1; then
    strip_bin="strip"
fi

count=0
for f in src/*; do
    [[ -f "$f" && -x "$f" ]] || continue
    base="$(basename "$f")"
    case "$base" in
        *.o|*.a|*.so|make-prime-list|getlimits|libstdbuf.so) continue ;;
        ginstall) dest="install" ;;
        *) dest="$base" ;;
    esac
    cp "$f" "$out.tmp/bin/$dest"
    "$strip_bin" --strip-unneeded "$out.tmp/bin/$dest" 2>/dev/null || true
    chmod 755 "$out.tmp/bin/$dest"
    count=$((count + 1))
done

if [[ -f src/libstdbuf.so ]]; then
    cp src/libstdbuf.so "$out.tmp/libexec/coreutils/libstdbuf.so"
    "$strip_bin" --strip-unneeded "$out.tmp/libexec/coreutils/libstdbuf.so" 2>/dev/null || true
    chmod 755 "$out.tmp/libexec/coreutils/libstdbuf.so"
fi

cp "$ports/coreutils/COPYING" "$out.tmp/COPYING"
printf '%s\n' "$want" > "$out.tmp/.stamp"

rm -rf "$out"
mv "$out.tmp" "$out"
echo "coreutils-port: staged $count dynamic GNU Coreutils binaries in $out/bin"
