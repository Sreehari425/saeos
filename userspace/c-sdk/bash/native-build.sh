# Run with /bin/bash from the parent directory for the new build.
set -e
sdk=/usr/share/saeos-dev/bash
target=x86_64-unknown-saeos
export PATH=/usr/libexec/saeos-bash:/bin:/usr/bin LC_ALL=C

mkdir bash-native
cd bash-native
(cd "$sdk" && sha256sum -c bash-source.sha256)
printf '%s\n' 'Extracting the Bash source archive'
tar -xzf "$sdk/bash-source.tar.gz"
mkdir build
cd build
test ! -e ./bash

source "$sdk/configure-flags.sh"
printf '%s\n' 'Configuring Bash with guest cc'
if ! CONFIG_SHELL=/bin/bash CC=cc CC_FOR_BUILD=cc CPPFLAGS=-D_POSIX_VERSION=200809L CFLAGS="-O2 -std=gnu17" LD=/bin/ld.lld AR=ar RANLIB=ranlib \
    /bin/bash ../bash-5.3/configure --build="$target" --host="$target" \
    "${bash_configure_flags[@]}"; then
    printf '%s\n' 'Native Bash configure failed' >&2
    if [[ -r config.log ]]; then cat config.log >&2; fi
    exit 1
fi

printf '%s\n' 'Building Bash inside SaeOS'
if ! make -j "${SAEOS_BASH_JOBS:-2}" SHELL=/bin/bash bash; then
    printf '%s\n' 'Native Bash make failed' >&2
    exit 1
fi
test -x ./bash
