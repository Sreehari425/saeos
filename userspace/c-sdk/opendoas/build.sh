#!/usr/bin/env bash
# Cross-build OpenDoas 6.8.2 as a dynamic PIE against the SaeOS C SDK.
set -euo pipefail
port="$(cd -- "$(dirname -- "$0")" && pwd)"
sdk="$(realpath "$1")"
root="$(realpath -m "$2")"
target=x86_64-unknown-saeos
name=opendoas-6.8.2
mirror=https://github.com/Duncaen/OpenDoas/releases/download/v6.8.2
mkdir -p "$root"/{distfiles,opendoas/bin}
work="$(mktemp -d "$root/opendoas/prepare.XXXXXX")"
trap 'rm -rf -- "$work"' EXIT

while read -r hash release; do
    file="$root/distfiles/$release"
    if [[ ! -f "$file" ]]; then
        curl --fail --show-error --silent --location "$mirror/$release" -o "$work/download"
        printf '%s  %s\n' "$hash" "$work/download" | sha256sum -c -
        mv -- "$work/download" "$file"
    fi
    printf '%s  %s\n' "$hash" "$file" | sha256sum -c -
done < "$port/distfiles.sha256"

build_key=$(
    {
        sha256sum "$0" "$port/saeos-auth.c" "$port/distfiles.sha256"
        find "$sdk/include" "$sdk/lib" "$sdk/saeos-cc" -type f -print0 | sort -z | xargs -0 sha256sum
        "${SAEOS_CLANG:-clang}" --version
    } | sha256sum | cut -d' ' -f1
)
stamp="$root/opendoas/.build-key"
if [[ -f "$stamp" && "$(<"$stamp")" == "$build_key" \
    && -f "$root/opendoas/bin/doas" && -f "$root/opendoas/LICENSE" ]]; then
    exit 0
fi
rm -f -- "$stamp"

tar -xzf "$root/distfiles/$name.tar.gz" -C "$work"
src="$work/$name"
cp "$port/saeos-auth.c" "$src/saeos-auth.c"

# Teach OpenDoas's configure about SaeOS UID/GID limits and Argon2id shadow auth.
sed -i '/case "\$OS" in/a \
\tsaeos)\
\t\tprintf '\''#define UID_MAX %s\\n'\'' "$UID_MAX" >>$CONFIG_H\
\t\tprintf '\''#define GID_MAX %s\\n'\'' "$GID_MAX" >>$CONFIG_H\
\t\tOS_CFLAGS="$OS_CFLAGS -D_DEFAULT_SOURCE"\
\t\t;;' "$src/configure"

sed -i '/# Check for shadow.h./i \
\tif [ "$OS" = "saeos" ]; then\
\t\tprintf '\''SRCS     +=\\tsaeos-auth.c\\n'\'' >>$CONFIG_MK\
\t\tprintf '\''#define USE_SHADOW\\n'\'' >>$CONFIG_H\
\t\tprintf '\''saeos-shadow\\n'\''\
\t\treturn 0\
\tfi' "$src/configure"

# Fix OpenDoas's execvpe configure probe for strict Clang pointer checking.
sed -i 's/const char \*p = { "", NULL };/char *p[] = { "", NULL };/' "$src/configure"

(
    cd "$src"
    export CC="$sdk/saeos-cc"
    export CFLAGS="-O2 -std=gnu17 -fPIE"
    export LDFLAGS="-pie -L$sdk/lib"
    ./configure --host="$target" --target="$target" --prefix=/usr --sysconfdir=/etc \
        --without-pam --without-timestamp
    unset MAKEFLAGS MFLAGS
    make -f GNUmakefile -j "${SAEOS_PORT_JOBS:-4}" doas
)

install -m 755 "$src/doas" "$root/opendoas/bin/doas"
install -m 644 "$src/LICENSE" "$root/opendoas/LICENSE"
printf '%s\n' "$build_key" > "$stamp"
