#!/usr/bin/env bash
# Build selected unmodified upstream tests and their upstream test harness.
# The production configuration and libraries are reused, including no-asm.
set -euo pipefail
sdk="$(realpath "$1")"
root="$(realpath "$2")"
source="$root/src/openssl-saeos-3.5.10"
build="$root/build/openssl-3.5.10"
out="$root/upstream-tests"
mkdir -p "$out"
cd "$out"
flags=(-O2 -DUSE_TIMEGM -I"$build/include" -I"$build" -I"$source/include" -I"$source" -I"$source/apps/include" -I"$source/test")
objects=()
for unit in basic_output output driver tests cb stanza format_output load fake_random test_cleanup main testutil_init options test_options provider apps_shims random helper compare; do
    "$sdk/saeos-cc" "${flags[@]}" -c "$source/test/testutil/$unit.c" -o "$unit.o"
    objects+=("$unit.o")
done
"$sdk/saeos-cc" "${flags[@]}" -c "$source/apps/lib/opt.c" -o opt.o
"${SAEOS_AR:-llvm-ar}" rcs libtestutil.a "${objects[@]}" opt.o
for test in sha_test aesgcmtest errtest x509_time_test threadstest; do
    "$sdk/saeos-cc" "${flags[@]}" -include pthread.h "$source/test/$test.c" libtestutil.a "$build/libssl.a" "$build/libcrypto.a" -o "$test"
done
