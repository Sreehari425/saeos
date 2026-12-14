# Run with /bin/bash from the parent directory for the new build.
set -e
sdk=/usr/share/saeos-dev/bash
target=x86_64-unknown-saeos
export PATH=/usr/libexec/saeos-bash:/bin:/usr/bin LC_ALL=C

case "${1:-}" in
    ''|--prepare)
        (
            mkdir bash-native
            cd bash-native
            (cd "$sdk" && sha256sum -c bash-source.sha256)
            printf '%s\n' 'Extracting the Bash source archive'
            tar -xzf "$sdk/bash-source.tar.gz"
            mkdir build
        )
        if [[ ${1:-} == --prepare ]]; then exit 0; fi
        ;;
    --configure-only) ;;
    *) printf 'Unknown native build option: %s\n' "$1" >&2; exit 2 ;;
esac
cd bash-native/build
test ! -e ./bash

source "$sdk/configure-flags.sh"
printf '%s\n' 'Configuring Bash with guest cc'
# The guest pthread shim does not support the linker's detached worker threads.
if ! CONFIG_SHELL=/bin/bash CC='cc' CC_FOR_BUILD='cc' CPPFLAGS=-D_POSIX_VERSION=200809L CFLAGS="-O2 -std=gnu17" LDFLAGS="${LDFLAGS:--Wl,--threads=1}" LD=/bin/ld.lld AR=ar RANLIB=ranlib bash_cv_termcap_lib=gnutermcap ac_cv_func_setresuid=no ac_cv_func_setresgid=no \
    /bin/bash ../bash-5.3/configure --build="$target" --host="$target" \
    "${bash_configure_flags[@]}"; then
    printf '%s\n' 'Native Bash configure failed' >&2
    if [[ -r config.log ]]; then cat config.log >&2; fi
    exit 1
fi

if [[ ${1:-} == --configure-only ]]; then exit 0; fi

printf '%s\n' 'Building Bash inside SaeOS'
# Guest tar can give configure.ac a later mtime than the shipped configure.
# Keep the script we just ran, since this release build needs no Autoconf.
if ! make -o ../bash-5.3/configure -j "${SAEOS_BASH_JOBS:-2}" SHELL=/bin/bash bash; then
    printf '%s\n' 'Native Bash make failed' >&2
    exit 1
fi
test -x ./bash
