#!/usr/bin/env bash
# Cross-build the text utilities required by configure and config.status.
set -euo pipefail
port="$(cd -- "$(dirname -- "$0")" && pwd)"
sdk="$(realpath "$1")"
root="$(realpath -m "$2")"
mkdir -p "$root/distfiles" "$root/bash-tools"
work="$(mktemp -d "$root/bash-tools/build.XXXXXX")"
trap 'rm -rf -- "$work"' EXIT

export CC="$sdk/saeos-cc" AR="${SAEOS_AR:-llvm-ar}" RANLIB="${SAEOS_RANLIB:-llvm-ranlib}"
export LDFLAGS="-L$sdk/lib"
unset MAKEFLAGS MFLAGS
jobs="${SAEOS_PORT_JOBS:-4}"

while read -r hash url; do
    file="$root/distfiles/${url##*/}"
    if [[ ! -f "$file" ]]; then
        curl --fail --show-error --silent --location "$url" -o "$work/download"
        printf '%s  %s\n' "$hash" "$work/download" | sha256sum -c -
        mv -- "$work/download" "$file"
    fi
    printf '%s  %s\n' "$hash" "$file" | sha256sum -c -
done < "$port/tools.sha256"

build_key=$(
    {
        sha256sum "$0" "$port/tools.sha256" "$port/build-utils.c"
        find "$sdk/include" "$sdk/lib" "$sdk/saeos-cc" -type f -print0 | sort -z | xargs -0 sha256sum
        "${SAEOS_CLANG:-clang}" --version
        "${SAEOS_AR:-llvm-ar}" --version
    } | sha256sum | cut -d' ' -f1
)
stamp="$root/bash-tools/.build-key"
outputs=(chmod cmp cp expr od rmdir sort test tr sed grep awk GNU-COPYING mawk-COPYING)
if [[ -f "$stamp" && "$(<"$stamp")" == "$build_key" ]]; then
    ready=1
    for out in "${outputs[@]}"; do
        if [[ ! -f "$root/bash-tools/$out" ]]; then
            ready=0
            break
        fi
    done
    if [[ "$ready" -eq 1 ]]; then
        exit 0
    fi
fi
rm -f -- "$stamp"

while read -r _ url; do
    tar -xf "$root/distfiles/${url##*/}" -C "$work"
done < "$port/tools.sha256"

gnu_tool() (
    cd "$work/$1"
    package=$1
    shift
    # Keep the SDK's C-locale mbstate_t and disable gnulib's thread backends.
    gl_cv_func_mbrtowc_incomplete_state=yes gl_cv_func_mbrtowc_sanitycheck=yes \
        ./configure --host=x86_64-unknown-none --build="$(sh build-aux/config.guess)" \
        --disable-nls --disable-threads "$@"
    sed -i 's/\(S\["REPLACE_MBSTATE_T"\]=\)"1"/\1"0"/' config.status
    ./config.status
    if [[ "$package" == sed-* ]]; then
        make -j "$jobs" sed/sed
    else
        make -j "$jobs" -C lib
        make -j "$jobs" -C src grep
    fi
)

# Use the SDK's FILE error flag and program name interfaces.
sed -i '/^#include "stdio-impl.h"/a #include <stdio_ext.h>' "$work/sed-4.10/lib/fseterr.c"
sed -i '/^#elif 0 .*unknown/i #elif defined __saeos__\n  __fseterr (fp);' "$work/sed-4.10/lib/fseterr.c"
for package in sed-4.10 grep-3.12; do
    sed -i '/^#ifndef HAVE_GETPROGNAME/i #ifdef __saeos__\n# define HAVE_GETPROGNAME 1\n#endif' \
        "$work/$package/lib/getprogname.c"
done
gnu_tool sed-4.10 --disable-i18n --without-selinux
gnu_tool grep-3.12 --disable-perl-regexp

mawk="$work/mawk-1.3.4-20250131"
(
    cd "$mawk"
    # Use execv so this code does not need a variadic exec wrapper.
    sed -i 's/execl(shell, shell, "-c", name, (char \*) 0);/execv(shell, (char *const []) { (char *) shell, "-c", (char *) name, NULL });/' files.c
    ./configure --host=x86_64-unknown-none --build="$(sh config.guess)"
    make -j "$jobs" mawk
)

sed_source="$work/sed-4.10"
"$CC" -std=gnu17 -O2 -I"$sed_source" -I"$sed_source/lib" "$port/build-utils.c" \
    "$sed_source/lib/libsed.a" -L"$sdk/lib" -o "$work/build-utils"
for tool in chmod cmp cp expr od rmdir sort test tr; do
    install -m 755 "$work/build-utils" "$root/bash-tools/$tool"
done
install -m 755 "$work/sed-4.10/sed/sed" "$root/bash-tools/sed"
install -m 755 "$work/grep-3.12/src/grep" "$root/bash-tools/grep"
install -m 755 "$mawk/mawk" "$root/bash-tools/awk"
install -m 644 "$work/sed-4.10/COPYING" "$root/bash-tools/GNU-COPYING"
install -m 644 "$mawk/COPYING" "$root/bash-tools/mawk-COPYING"
printf '%s\n' "$build_key" > "$stamp"
