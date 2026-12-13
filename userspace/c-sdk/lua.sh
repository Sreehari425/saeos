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
mkdir lazy

# luac uses internal functions. Select luaconf.h's portable extern branch.
(
    cd lua-5.4.9/src
    # Keep upstream loadlib.c and its RTLD_NOW policy for normal Lua. Only
    # the second runtime changes how Lua opens native modules.
    /usr/libexec/saeos-bash/awk '
        { changed += sub(/dlopen\(path, RTLD_NOW /, "dlopen(path, RTLD_LAZY "); print }
        END { if (changed != 1) exit 1 }
    ' loadlib.c > loadlib-lazy.c
    printf 'shared: $(ALL_O)\n\tcc -shared -Wl,-soname,liblua.so.5.4 -o ../../liblua.so.5.4 $(BASE_O) -lm -ldl\n' > shared.mk
    printf 'lazy: $(ALL_O) loadlib-lazy.o\n\tcc -shared -Wl,-z,lazy,-soname,liblua.so.5.4 -o ../../lazy/liblua.so.5.4 $(filter-out loadlib.o,$(BASE_O)) loadlib-lazy.o -lm -ldl\n' >> shared.mk
    make -f Makefile -f shared.mk shared lazy CC=cc \
        'MYCFLAGS=-fPIC -U__ELF__ -DLUA_USE_POSIX -DLUA_USE_DLOPEN'
)
src=lua-5.4.9/src
echo 'INPUT ( ./liblua.so.5.4 )' > liblua.so
cc -o lua "$src/lua.o" -L. -llua '-Wl,-rpath,$ORIGIN'
cc -o lua-lazy "$src/lua.o" ./lazy/liblua.so.5.4 '-Wl,-z,lazy,-rpath,$ORIGIN/lazy'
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
cc -fPIC -shared -Wl,-z,lazy physics.c -o libphysics.so
cc -fPIC -shared -Wl,-z,lazy game.c -I"$src" -L. -lphysics -llua '-Wl,-rpath,$ORIGIN' -o game.so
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

# Mark the intervals on the same descriptor as the loader trace. The first
# binding belongs to require (0), the first call (1), or both calls (12).
demo='local function mark(n) io.stderr:write("phase "..n.."\n"); io.stderr:flush() end
mark(0)
local g=require("game")
mark(1)
assert(g.simulate(100)==101)
mark(2)
assert(g.simulate(100)==102)
mark(3)'
check_trace() {
    LD_DEBUG=bindings,statistics ./lua-lazy -e "$demo" 2>binding.log || { cat binding.log >&2; return 1; }
    /usr/libexec/saeos-bash/awk -v expected="$1" '
        /^phase / { phase=$2; markers++ }
        /bindings: .*game[.]so -> .*libphysics[.]so: simulate mode=/ { seen=seen phase }
        /statistics: final / { stats++ }
        END { if (markers != 4 || stats != 1 || ("x" seen) != ("x" expected)) exit 1 }
    ' binding.log || { cat binding.log >&2; return 1; }
}
check_trace 1
LD_BIND_NOW=1 check_trace 0
LD_BIND_NOT=1 check_trace 12
LD_PRELOAD=./override.so check_physics 9001 9001 ./lua-lazy
LD_PRELOAD=./wrapper.so check_physics 9001 9002 ./lua-lazy
check_physics 17901 17901 /lib/ld.so --preload ./wrapper.so:./override.so ./lua-lazy
echo 'saeos Lua lazy binding PASS'
echo 'Lua and game.so passed. Run these commands to start Lua:'
echo 'cd lua-native'
echo './lua'
echo 'In Bash, trace first calls with LD_DEBUG=bindings ./lua-lazy'
echo 'Or try either demo from lua-native:'
echo '/lib/ld.so --preload ./override.so ./lua'
echo '/lib/ld.so --preload ./wrapper.so ./lua'
echo 'At the Lua prompt, repeat this line to compare the results:'
echo 'print(require("game").simulate(100))'
