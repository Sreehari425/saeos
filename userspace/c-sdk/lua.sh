#!/bin/bash
# Build a self-contained dynamic Lua demo as the normal SaeOS user.
set -eu
export PATH=/bin:/usr/bin
archive=lua-5.4.9.tar.gz
url=${1:-https://www.lua.org/ftp/$archive}
ca=${2:-/etc/ssl/cert.pem}

mkdir lua-native || {
    echo 'Run from a writable directory without an existing lua-native folder.' >&2
    exit 1
}
cd lua-native
echo 'Fetching Lua 5.4.9'
curl --cacert "$ca" "$url" > "$archive"
sha256sum -c /usr/share/saeos-dev/lua.sha256
tar -xzf "$archive"

# luac uses internal functions. Select luaconf.h's portable extern branch.
(
    cd lua-5.4.9/src
    printf 'shared: $(ALL_O)\n\tcc -shared -Wl,-soname,liblua.so.5.4 -o ../../liblua.so.5.4 $(BASE_O) -lm -ldl\n' > shared.mk
    make -f Makefile -f shared.mk shared CC=cc \
        'MYCFLAGS=-fPIC -U__ELF__ -DLUA_USE_POSIX -DLUA_USE_DLOPEN'
)
src=lua-5.4.9/src
echo 'INPUT ( ./liblua.so.5.4 )' > liblua.so
cc -o lua "$src/lua.o" -L. -llua '-Wl,-rpath,$ORIGIN'
cc -o luac "$src/luac.o" -L. -llua '-Wl,-rpath,$ORIGIN'

echo 'Building the native game module'
cat > physics.c <<'C'
static _Thread_local int runs;
int simulate(int n) { return n + ++runs; }
C
cat > game.c <<'C'
#include <lua.h>
#include <lauxlib.h>
extern int simulate(int);
static int run(lua_State *L) {
    lua_pushinteger(L, simulate(luaL_checkinteger(L, 1)));
    return 1;
}
int luaopen_game(lua_State *L) {
    lua_newtable(L);
    lua_pushcfunction(L, run);
    lua_setfield(L, -2, "simulate");
    return 1;
}
C
cc -fPIC -shared physics.c -o libphysics.so
cc -fPIC -shared game.c -I"$src" -L. -lphysics -llua '-Wl,-rpath,$ORIGIN' -o game.so
ldd ./game.so
./luac -v
./lua -v -e 'local g=require("game"); assert(g==require("game")); assert(g.simulate(100)==101 and g.simulate(100)==102)'
echo 'Building the physics replacement and RTLD_NEXT wrapper'
cat > override.c <<'C'
int simulate(int n) { (void)n; return 9001; }
C
cat > wrapper.c <<'C'
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>

int simulate(int n)
{
    int (*next)(int) = dlsym(RTLD_NEXT, "simulate");
    if (!next) {
        fprintf(stderr, "wrapper.so: %s\n", dlerror());
        exit(1);
    }
    return next(n) + 8900;
}
C
cc -fPIC -shared override.c -o override.so
# Lua opens game.so locally. Keep the original in the wrapper's startup scope.
cc -fPIC -shared wrapper.c -L. -Wl,--no-as-needed -lphysics -ldl '-Wl,-rpath,$ORIGIN' -o wrapper.so

check_physics() {
    local first=$1 second=$2
    shift 2
    "$@" -e "local g=require('game'); assert(g.simulate(100)==$first and g.simulate(100)==$second)"
}
LD_PRELOAD=./override.so check_physics 9001 9001 ./lua
LD_PRELOAD=./wrapper.so check_physics 9001 9002 ./lua
check_physics 9001 9001 /lib/ld.so --preload ./override.so ./lua
check_physics 9001 9002 /lib/ld.so --preload ./wrapper.so ./lua
check_physics 17901 17901 /lib/ld.so --preload ./wrapper.so:./override.so ./lua
check_physics 101 102 ./lua
echo 'saeos Lua preload demos PASS'
echo 'Lua and game.so passed. Run these commands to start Lua:'
echo 'cd lua-native'
echo './lua'
echo 'Or try either demo from lua-native:'
echo '/lib/ld.so --preload ./override.so ./lua'
echo '/lib/ld.so --preload ./wrapper.so ./lua'
echo 'At the Lua prompt, repeat this line to compare the results:'
echo 'print(require("game").simulate(100))'
