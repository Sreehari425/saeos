#!/usr/bin/env bash
# Rebuild old artifacts from the immutable release without switching HEAD.
set -euo pipefail
version=${1:-v12}
case "$version" in
  v12) release=e75f9a4e004393d725be8fb12321d180330297fd ;;
  v13) release=30de6e1b8783a4125a681bd9e2e910e5262e8a67 ;;
  v14) release=f9d01a2af0298b7a3b19898969ca89fc578a55b1 ;;
  *) exit 2 ;;
esac
dir=target/ldso-history/$release
mkdir -p "$dir"
git archive "$release" | tar -x -C "$dir"
cd "$dir"
make dynamic-sdk
sdk=target/saeos-sdk
cat > legacy.c <<'C'
#include <stdio.h>
#include <dlfcn.h>
#include <stdlib.h>
static _Thread_local int n=42;
int main(void) {
    void *p=malloc(64);
    if (!p || n++!=42 || !dlsym(RTLD_DEFAULT,"printf")) return 1;
    free(p);
    puts("legacy ABI PASS");
    return 0;
}
C
"$sdk/saeos-cc" -pie legacy.c -o legacy
mkdir -p ../../"$version"
cp legacy "$sdk"/lib/{libc.so.1,ld-saeos-x86_64.so.1} userspace/c-sdk/lua.sh ../../"$version"/
