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
echo 'Lua and game.so passed. Run these commands to start Lua:'
echo 'cd lua-native'
echo './lua'
