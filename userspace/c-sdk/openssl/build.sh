#!/usr/bin/env bash
# Cross-build a pinned OpenSSL release without host runtime dependencies.
set -euo pipefail
sdk="$(realpath "$1")"
root="$(realpath -m "$2")"
port="$(cd -- "$(dirname -- "$0")" && pwd)"
version=3.5.10
sha=809c73022dfbda5dc7c6c6908cb838d59cbbace61c02f4e6b5cbf0b3c456ca03
archive="$root/distfiles/openssl-$version.tar.gz"
mkdir -p "$root/distfiles" "$root/src" "$root/build/openssl-$version" "$root/bin"
if [[ ! -f "$archive" ]]; then
    tmp="$(mktemp "$archive.XXXXXX")"
    trap 'rm -f "$tmp"' EXIT
    curl --fail --location --silent --show-error "https://github.com/openssl/openssl/releases/download/openssl-$version/openssl-$version.tar.gz" -o "$tmp"
    printf '%s  %s\n' "$sha" "$tmp" | sha256sum -c -
    mv "$tmp" "$archive"
fi
printf '%s  %s\n' "$sha" "$archive" | sha256sum -c -
# A separate tree keeps this reproducible even when flags or patches change.
fingerprint="$(cat "$port/50-saeos.conf" "$port/cli-time.patch" "$0" | sha256sum | cut -d' ' -f1)"
source="$root/src/openssl-saeos-$version"
if [[ ! -f "$source/.saeos-port" ]] || [[ "$(cat "$source/.saeos-port")" != "$fingerprint" ]]; then
    rm -rf "$source" "$root/build/openssl-$version"
    mkdir -p "$source" "$root/build/openssl-$version"
    tar -xzf "$archive" --strip-components=1 -C "$source"
    cp "$port/50-saeos.conf" "$source/Configurations/50-saeos.conf"
    patch -d "$source" -p1 < "$port/cli-time.patch"
    printf '%s\n' "$fingerprint" > "$source/.saeos-port"
fi
cd "$root/build/openssl-$version"
export CC="$sdk/saeos-cc" AR="${SAEOS_AR:-llvm-ar}" RANLIB="${SAEOS_RANLIB:-llvm-ranlib}"
if [[ ! -f configdata.pm ]]; then
    perl "$source/Configure" saeos-x86_64 --prefix=/usr --openssldir=/etc/ssl --libdir=lib --with-rand-seed=devrandom no-docs no-tests
fi
# Relink consumers after libc changes, including when upstream objects are cached.
rm -f apps/openssl
make -j "${SAEOS_PORT_JOBS:-4}" build_sw > build.log 2>&1 || { tail -60 build.log; exit 1; }
make DESTDIR="$root/openssl" install_sw install_ssldirs > install.log 2>&1
install -m755 apps/openssl "$root/bin/openssl"
cp "$source/LICENSE.txt" "$root/openssl/LICENSE.txt"
printf 'OpenSSL %s\nSHA256 %s\n' "$version" "$sha" > "$root/openssl/PORT.txt"
