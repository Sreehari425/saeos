#!/usr/bin/env bash
# Prepare the shared GNU Coreutils source archive for native dynamic builds on SaeOS.
set -euo pipefail
port="$(cd -- "$(dirname -- "$0")" && pwd)"
root="$(realpath -m "$1")"
name=coreutils-9.7
mirror=https://ftp.gnu.org/gnu/coreutils
mkdir -p "$root"/{distfiles,coreutils}
work="$(mktemp -d "$root/coreutils/prepare.XXXXXX")"
trap 'rm -rf -- "$work"' EXIT

while read -r hash release; do
    file="$root/distfiles/${release##*/}"
    if [[ ! -f "$file" ]]; then
        curl --fail --show-error --silent --location "$mirror/$release" -o "$work/download"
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
stamp="$root/coreutils/.build-key"
if [[ -f "$stamp" && "$(<"$stamp")" == "$build_key" \
    && -f "$root/coreutils/COPYING" \
    && -f "$root/coreutils/coreutils-source.tar.gz" \
    && -f "$root/coreutils/coreutils-source.sha256" ]]; then
    exit 0
fi
rm -f -- "$stamp"

tar -xJf "$root/distfiles/$name.tar.xz" -C "$work"
src="$work/$name"

# Recognize the SaeOS host triplet.
sed -i 's/| redox\*/| saeos* | redox*/' "$src/build-aux/config.sub"

# Wire gnulib stdio/program-name/mountlist hooks to SaeOS's libc.so.1 exports.
for f in fseterr.c fpurge.c freadahead.c freadptr.c freadseek.c fseeko.c; do
    sed -i '/^#include "stdio-impl.h"/a #include <stdio_ext.h>' "$src/lib/$f"
done
sed -i '/^#elif 0 .*unknown/i #elif defined __saeos__\n  __fseterr (fp);' "$src/lib/fseterr.c"
sed -i '/^#ifndef HAVE_GETPROGNAME/i #ifdef __saeos__\n# define HAVE_GETPROGNAME 1\n#endif' "$src/lib/getprogname.c"
sed -i 's/^#if MOUNTED_NOT_PORTED$/#if MOUNTED_NOT_PORTED \&\& !defined __saeos__/' "$src/lib/mountlist.c"
sed -i '/^# else$/i # elif defined __saeos__\n  __fpurge (fp);\n  return 0;' "$src/lib/fpurge.c"
sed -i '/^#else$/i #elif defined __saeos__\n  return __freadahead (fp);' "$src/lib/freadahead.c"
sed -i '/^#else$/i #elif defined __saeos__\n  return __freadptr (fp, sizep);' "$src/lib/freadptr.c"
sed -i '/^#else$/i #elif defined __saeos__\n  __freadptrinc (fp, increment);' "$src/lib/freadseek.c"
sed -i '/^#else$/i #elif defined __saeos__\n  if (__freadahead (fp) == 0 \&\& __fpending (fp) == 0)' "$src/lib/fseeko.c"

# Declare mpz_out_str in bundled mini-gmp when SaeOS <stdio.h> is included.
sed -i 's/|| defined (__DEFINED_FILE)/|| defined (__DEFINED_FILE) || defined (_SAEOS_STDIO_H)/' "$src/lib/mini-gmp.h"

# Keep the dev initramfs compact: strip translations, test suites, unused m4 macros, and
# texinfo docs while preserving stub files referenced by configure/config.status/make.
rm -rf "$src/tests" "$src/doc" "$src/man"
find "$src/m4" -mindepth 1 ! -name 'cu-progs.m4' -delete
find "$src/po" -type f \( -name '*.po' -o -name '*.gmo' -o -name '*.pot' \) -delete
find "$src/gnulib-tests" -mindepth 1 ! -name 'Makefile.in' -delete

# Pack in ustar format with no host ownership for SaeOS's guest tar reader.
tar --format=ustar --sort=name --owner=0 --group=0 --numeric-owner \
    -C "$work" -cf - "$name" | gzip -n > "$work/coreutils-source.tar.gz"
(
    cd "$work"
    sha256sum coreutils-source.tar.gz > coreutils-source.sha256
)

install -m 644 "$src/COPYING" "$root/coreutils/COPYING"
mv -- "$work/coreutils-source.tar.gz" "$work/coreutils-source.sha256" "$root/coreutils/"
printf '%s\n' "$build_key" > "$stamp"
