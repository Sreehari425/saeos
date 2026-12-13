#!/usr/bin/env bash
# Rebuild old artifacts from the immutable v1.2 release without switching HEAD.
set -euo pipefail
release=e75f9a4e004393d725be8fb12321d180330297fd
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
mkdir -p ../../v12
cp legacy "$sdk"/lib/{libc.so.1,ld-saeos-x86_64.so.1} userspace/c-sdk/lua.sh ../../v12/
