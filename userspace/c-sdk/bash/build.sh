#!/usr/bin/env bash
# Prepare the shared source archive and cross-build Bash against the SaeOS SDK.
set -euo pipefail
port="$(cd -- "$(dirname -- "$0")" && pwd)"
sdk="$(realpath "$1")"
root="$(realpath -m "$2")"
target=x86_64-unknown-saeos
name=bash-5.3
mirror=https://ftp.gnu.org/gnu/bash
mkdir -p "$root"/{distfiles,build,bin,bash}
work="$(mktemp -d "$root/bash/prepare.XXXXXX")"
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
        sha256sum "$0" "$port/configure-flags.sh" "$port/distfiles.sha256"
        find "$sdk/include" "$sdk/lib" "$sdk/saeos-cc" -type f -print0 | sort -z | xargs -0 sha256sum
        "${SAEOS_CLANG:-clang}" --version
        "${SAEOS_AR:-llvm-ar}" --version
        "${CC_FOR_BUILD:-cc}" --version
        printf '%s\n' "${CFLAGS_FOR_BUILD:--O2 -std=gnu17}"
    } | sha256sum | cut -d' ' -f1
)
stamp="$root/bash/.build-key"
if [[ -f "$stamp" && "$(<"$stamp")" == "$build_key" \
    && -f "$root/bin/bash" && -f "$root/bash/COPYING" \
    && -f "$root/bash/bash-source.tar.gz" && -f "$root/bash/bash-source.sha256" ]]; then
    exit 0
fi
rm -f -- "$stamp"

tar -xzf "$root/distfiles/$name.tar.gz" -C "$work"
while read -r _ release; do
    [[ "$release" == */bash53-* ]] || continue
    patch -s -d "$work/$name" -p0 < "$root/distfiles/${release##*/}"
done < "$port/distfiles.sha256"

sed -i 's/| redox\*/| saeos* | redox*/' "$work/$name/support/config.sub"
# The SDK declares clock_t in time.h and has no sys/times.h.
sed -i '/checking for clock_t/,/bash_cv_type_clock_t=yes/s@#include <sys/times.h>@#include <time.h>@' "$work/$name/configure"
sed -i '/BASH_CHECK_TYPE(clock_t/s@<sys/times.h>@<time.h>@' "$work/$name/configure.ac"
# The no-job-control build uses sigprocmask and sigaction, not sigsuspend.
sed -i 's/sigemptyset(\&ss); sigsuspend(\&ss);/sigemptyset(\&ss);/' \
    "$work/$name/configure" "$work/$name/aclocal.m4"
# Opening /dev/tty already handles the controlling terminal on SaeOS.
sed -i '/tty = (char \*)ttyname (fileno (stdin));/i #if defined (HAVE_TTYNAME)' "$work/$name/general.c"
sed -i '/tty_fd = open (tty, O_RDWR|O_NONBLOCK);/a #endif' "$work/$name/general.c"
# Bash's single-byte printf path uses a char and no multibyte limit.
sed -i '/^  mb_cur_max = MB_CUR_MAX;/i #if defined (HANDLE_MULTIBYTE)' "$work/$name/builtins/printf.def"
sed -i '/^  mb_cur_max = MB_CUR_MAX;/a #endif' "$work/$name/builtins/printf.def"
sed -i 's/^  int temp, c;/  int temp;\n  char c;/' "$work/$name/builtins/printf.def"
sed -i '/^#include <stdio.h>/a #include <strings.h>' "$work/$name/lib/readline/histsearch.c"
# The glob matcher still consults the UTF-8 flag in its single-byte build.
sed -i '/^#include "shmbutil.h"/a #if !defined (HANDLE_MULTIBYTE)\n# define locale_utf8locale 0\n#endif' \
    "$work/$name/lib/glob/smatch.c"
# Bash 5.3 has a stray colon in bashline.c's single-byte branch.
sed -i 's/    rl_point++:/    rl_point++;/' "$work/$name/bashline.c"
# Bundled libtermcap already defines PC/BC/UP; avoid -fno-common duplicates.
sed -i 's/^char PC, \*BC, \*UP;/extern char PC, *BC, *UP;/' "$work/$name/lib/readline/terminal.c"
# Use Bash's temporary-name fallback and preserve the shipped parser.
sed -i '/^#define USE_MKTEMP$/d' "$work/$name/config-top.h"
sed -i 's/!defined (_MINIX) || !defined (__MVS__)/defined (HAVE_SYS_PARAM_H)/' \
    "$work/$name/parse.y" "$work/$name/y.tab.c"
# Preserve the generated parser's ordering after the two edits.
touch "$work/$name/y.tab.c" "$work/$name/y.tab.h"
# These configure checks only need to know whether two files are equal.
sed -i 's/if diff /if cmp -s /; s/^    diff /    cmp -s /' "$work/$name/configure"
# Use the guest tar reader's portable ustar format, with no host ownership.
tar --format=ustar --sort=name --owner=0 --group=0 --numeric-owner \
    -C "$work" -cf - "$name" | gzip -n > "$work/bash-source.tar.gz"
(
    cd "$work"
    sha256sum bash-source.tar.gz > bash-source.sha256
)

source "$port/configure-flags.sh"
mkdir "$work/build"
(
    cd "$work/build"
    export CC="$sdk/saeos-cc" CC_FOR_BUILD="${CC_FOR_BUILD:-cc}"
    export CPPFLAGS="-D_POSIX_VERSION=200809L"
    export CFLAGS="-O2 -std=gnu17 -fPIE" CFLAGS_FOR_BUILD="${CFLAGS_FOR_BUILD:--O2 -std=gnu17}"
    export AR="${SAEOS_AR:-llvm-ar}" RANLIB="${SAEOS_RANLIB:-llvm-ranlib}"
    export LDFLAGS="-pie -L$sdk/lib"
    export ac_cv_func_fork_works=yes ac_cv_func_vfork_works=no
    export ac_cv_func_setresuid=no ac_cv_func_setresgid=no
    export bash_cv_func_sigsetjmp=missing bash_cv_getcwd_malloc=yes
    export bash_cv_termcap_lib=gnutermcap
    "$work/$name/configure" --build="$(sh "$work/$name/support/config.guess")" \
        --host="$target" "${bash_configure_flags[@]}"
    unset MAKEFLAGS MFLAGS
    make -j "${SAEOS_PORT_JOBS:-4}" bash
)
install -m 755 "$work/build/bash" "$root/bin/bash"
install -m 644 "$work/$name/COPYING" "$root/bash/COPYING"
mv -- "$work/bash-source.tar.gz" "$work/bash-source.sha256" "$root/bash/"
printf '%s\n' "$build_key" > "$stamp"
