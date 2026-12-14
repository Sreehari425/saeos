#!/usr/bin/env bash
# Prepare patched, compact ustar source archives for Phase 1 GNU utilities
# (used by both host cross-builds and in-guest self-hosted bootstrap).
set -euo pipefail

port="$(cd -- "$(dirname -- "$0")" && pwd)"
root="$(realpath -m "$1")"
mkdir -p "$root/distfiles" "$root/gnu-utils/licenses"

work="$(mktemp -d "$root/gnu-utils/prepare.XXXXXX")"
trap 'rm -rf -- "$work"' EXIT

while read -r hash url; do
    [[ -n "$hash" ]] || continue
    file="$root/distfiles/${url##*/}"
    if [[ ! -f "$file" ]]; then
        curl --fail --show-error --silent --location "$url" -o "$work/download"
        printf '%s  %s\n' "$hash" "$work/download" | sha256sum -c -
        mv -- "$work/download" "$file"
    fi
    printf '%s  %s\n' "$hash" "$file" | sha256sum -c -
done < "$port/distfiles.sha256"

build_key=$(
    {
        sha256sum "$0" "$port/distfiles.sha256"
    } | sha256sum | cut -d' ' -f1
)
stamp="$root/gnu-utils/.build-key"
if [[ -f "$stamp" && "$(<"$stamp")" == "$build_key" \
    && -f "$root/gnu-utils/gnu-utils-sources.sha256" ]]; then
    ready=1
    while read -r _ url; do
        [[ -n "$url" ]] || continue
        fname="${url##*/}"
        pkg="${fname%%-*}"
        if [[ ! -f "$root/gnu-utils/${pkg}-source.tar.gz" ]]; then
            ready=0
            break
        fi
    done < "$port/distfiles.sha256"
    if [[ "$ready" -eq 1 ]]; then
        exit 0
    fi
fi
rm -f -- "$stamp"

patch_gnulib_dir() {
    local dir="$1"
    for f in fseterr.c fpurge.c freadahead.c freadptr.c freadseek.c fseeko.c; do
        if [[ -f "$dir/$f" ]] && ! grep -q '<stdio_ext.h>' "$dir/$f"; then
            sed -i '/^#include "stdio-impl.h"/a #include <stdio_ext.h>' "$dir/$f"
        fi
    done
    if [[ -f "$dir/fseterr.c" ]] && ! grep -q '__saeos__' "$dir/fseterr.c"; then
        sed -i '/^#elif 0 .*unknown/i #elif defined __saeos__\n  __fseterr (fp);' "$dir/fseterr.c"
    fi
    if [[ -f "$dir/getprogname.c" ]] && ! grep -q '__saeos__' "$dir/getprogname.c"; then
        sed -i '/^#ifndef HAVE_GETPROGNAME/i #ifdef __saeos__\n# define HAVE_GETPROGNAME 1\n#endif' "$dir/getprogname.c"
    fi
    if [[ -f "$dir/mountlist.c" ]] && ! grep -q '__saeos__' "$dir/mountlist.c"; then
        sed -i 's/^#if MOUNTED_NOT_PORTED$/#if MOUNTED_NOT_PORTED \&\& !defined __saeos__/' "$dir/mountlist.c"
    fi
    if [[ -f "$dir/fpurge.c" ]] && ! grep -q '__saeos__' "$dir/fpurge.c"; then
        sed -i '/^# else$/i # elif defined __saeos__\n  __fpurge (fp);\n  return 0;' "$dir/fpurge.c"
    fi
    if [[ -f "$dir/freadahead.c" ]] && ! grep -q '__saeos__' "$dir/freadahead.c"; then
        sed -i '/^#else$/i #elif defined __saeos__\n  return __freadahead (fp);' "$dir/freadahead.c"
    fi
    if [[ -f "$dir/freadptr.c" ]] && ! grep -q '__saeos__' "$dir/freadptr.c"; then
        sed -i '/^#else$/i #elif defined __saeos__\n  return __freadptr (fp, sizep);' "$dir/freadptr.c"
    fi
    if [[ -f "$dir/freadseek.c" ]] && ! grep -q '__saeos__' "$dir/freadseek.c"; then
        sed -i '/^#else$/i #elif defined __saeos__\n  __freadptrinc (fp, increment);' "$dir/freadseek.c"
    fi
    if [[ -f "$dir/fseeko.c" ]] && ! grep -q '__saeos__' "$dir/fseeko.c"; then
        sed -i '/^#else$/i #elif defined __saeos__\n  if (__freadahead (fp) == 0 \&\& __fpending (fp) == 0)' "$dir/fseeko.c"
    fi
}

: > "$work/gnu-utils-sources.sha256"

while read -r _ url; do
    [[ -n "$url" ]] || continue
    fname="${url##*/}"
    pkg="${fname%%-*}"
    pkg_work="$work/$pkg"
    mkdir -p "$pkg_work"
    tar -xf "$root/distfiles/$fname" -C "$pkg_work"
    src="$(find "$pkg_work" -mindepth 1 -maxdepth 1 -type d | head -n 1)"
    base="$(basename "$src")"

    # Recognize the SaeOS host triplet in every config.sub.
    while IFS= read -r csub; do
        if ! grep -q 'saeos\*' "$csub"; then
            if grep -q '| redox\*' "$csub"; then
                sed -i 's/| redox\*/| saeos* | redox*/' "$csub"
            elif grep -q '| linux-gnu\*' "$csub"; then
                sed -i 's/| linux-gnu\*/| saeos* | linux-gnu*/' "$csub"
            fi
        fi
    done < <(find "$src" -name config.sub -type f)

    # Wire gnulib stdio/program-name/mountlist hooks wherever gnulib lives.
    for gdir in "$src/lib" "$src/gl/lib" "$src/gnu" "$src/gnulib/lib"; do
        if [[ -d "$gdir" ]]; then
            patch_gnulib_dir "$gdir"
        fi
    done

    # Strip large non-essential directories while preserving Makefile.in stubs
    # referenced by configure/config.status.
    for d in "$src/tests" "$src/test" "$src/checks" "$src/examples" "$src/gnulib-tests"; do
        if [[ -d "$d" ]]; then
            find "$d" -mindepth 1 -maxdepth 1 ! -name '*.in' -exec rm -rf {} +
        fi
    done
    if [[ -d "$src/po" ]]; then
        find "$src/po" -type f \( -name '*.po' -o -name '*.gmo' -o -name '*.pot' \) -delete
    fi
    if [[ "$pkg" == "ed" && -f "$src/buffer.c" ]]; then
        sed -i '/#include <sys\/file\.h>/d' "$src/buffer.c"
    fi
    if [[ "$pkg" == "findutils" && -f "$src/configure" ]]; then
        sed -i 's/as_fn_error \$? "could not determine how to read list of mounted file systems"/ac_list_mounted_fs=found #/' "$src/configure"
    fi
    if [[ "$pkg" == "cpio" && -f "$src/src/main.c" ]]; then
        sed -i '/#include <system\.h>/a #include <strings.h>' "$src/src/main.c"
    fi

    # Save license file.
    mkdir -p "$root/gnu-utils/licenses/$pkg"
    if [[ -f "$src/COPYING" ]]; then
        install -m 644 "$src/COPYING" "$root/gnu-utils/licenses/$pkg/COPYING"
    fi

    # Pack in ustar format with no host ownership for SaeOS's guest tar reader.
    out_tar="$work/${pkg}-source.tar.gz"
    tar --format=ustar --sort=name --owner=0 --group=0 --numeric-owner \
        -C "$pkg_work" -cf - "$base" | gzip -n > "$out_tar"
    (
        cd "$work"
        sha256sum "${pkg}-source.tar.gz" >> gnu-utils-sources.sha256
    )
    mv -- "$out_tar" "$root/gnu-utils/${pkg}-source.tar.gz"
done < "$port/distfiles.sha256"

mv -- "$work/gnu-utils-sources.sha256" "$root/gnu-utils/gnu-utils-sources.sha256"
printf '%s\n' "$build_key" > "$stamp"
echo "gnu-utils-source: prepared 12 archives in $root/gnu-utils"
