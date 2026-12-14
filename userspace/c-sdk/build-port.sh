#!/usr/bin/env bash
# Cross-build an upstream release against the staged SaeOS sysroot.
set -euo pipefail
sdk="$(realpath "$2")"
root="$(realpath -m "$3")"
case "$1" in
    nasm)
        dist=nasm-3.02.tar.xz
        url=https://www.nasm.us/pub/nasm/releasebuilds/3.02/$dist
        sha=87336eba53b4acfe917424ab5d500d2b0054d9f5148d35c2273ccf2cfb712f0d
        name=nasm-3.02
        canonical=autoconf/helpers
        options=()
        target=nasm
        # Regular files use stdio until the VFS supports file-backed mmap.
        export ac_cv_func_mmap_fixed_mapped=no
        ;;
    make)
        dist=make-4.4.1.tar.gz
        url=https://ftp.gnu.org/gnu/make/$dist
        sha=dd16fb1d67bfab79a72f5e8390735c49e3e8e70b4945a15ab1f81ddb78658fb3
        name=make-4.4.1
        canonical=build-aux
        options=(--without-guile --disable-nls --disable-load --disable-posix-spawn)
        target=make
        export CPPFLAGS='-DPOSIX=1 -DNO_OUTPUT_SYNC=1'
        # Configure cannot run target executables. Fork works on SaeOS,
        # but the configure probe for vfork must use the fork fallback.
        export ac_cv_func_fork_works=yes ac_cv_func_vfork_works=no
        ;;
    *)
        printf 'Unknown SaeOS port: %s\n' "$1" >&2
        exit 2
        ;;
esac
archive="$root/distfiles/$dist"
mkdir -p "$root/distfiles" "$root/src" "$root/build/$name" "$root/bin"
if [[ ! -f "$archive" ]]; then
    tmp="$(mktemp "$archive.XXXXXX")"
    trap 'rm -f "$tmp"' EXIT
    curl --fail --show-error --silent --location "$url" --output "$tmp"
    printf '%s  %s\n' "$sha" "$tmp" | sha256sum -c -
    mv -- "$tmp" "$archive"
fi
printf '%s  %s\n' "$sha" "$archive" | sha256sum -c -
build_key=$(
    {
        printf '%s\n%s\n' "$1" "$sha"
        sha256sum "$0"
        find "$sdk/include" "$sdk/lib" "$sdk/saeos-cc" -type f -print0 | sort -z | xargs -0 sha256sum
        "${SAEOS_CLANG:-clang}" --version
        "${SAEOS_AR:-llvm-ar}" --version
    } | sha256sum | cut -d' ' -f1
)
stamp="$root/build/$name/.build-key"
if [[ -f "$stamp" && "$(<"$stamp")" == "$build_key" && -f "$root/bin/$1" ]]; then
    exit 0
fi
rm -f -- "$stamp"
source="$root/src/$name"
if [[ ! -f "$source/.saeos-extracted" ]]; then
    tar -xf "$archive" -C "$root/src"
    sed -i 's/| redox\*/| saeos* | redox*/' "$source/$canonical/config.sub"
    touch "$source/.saeos-extracted"
fi
cd "$root/build/$name"
export CC="$sdk/saeos-cc" AR="${SAEOS_AR:-llvm-ar}"
export RANLIB="${SAEOS_RANLIB:-llvm-ranlib}"
"$source/configure" --build="$(sh "$source/$canonical/config.guess")" \
    --host=x86_64-unknown-saeos "${options[@]}"
# A new SDK archive must relink even when all upstream objects are current.
rm -f "$target"
unset MAKEFLAGS MFLAGS
if [[ "$1" == make ]]; then
    make -C lib -j "${SAEOS_PORT_JOBS:-4}" all
fi
make -j "${SAEOS_PORT_JOBS:-4}" "$target"
install -m 755 "$target" "$root/bin/$1"
printf '%s\n' "$build_key" > "$stamp"
