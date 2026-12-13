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

echo 'Building two generations of plugins against one physics SONAME'
(
mkdir versions
cd versions
mkdir legacy
cat > v1.map <<'MAP'
PHYSICS_1.0 { global: simulate; local: *; };
MAP
cat > v2.map <<'MAP'
PHYSICS_1.0 { global: simulate; local: *; };
PHYSICS_2.0 { global: simulate; } PHYSICS_1.0;
MAP
cat > physics.c <<'C'
int simulate_v1(int x) { return x + 1; }
#ifdef LEGACY
__asm__(".symver simulate_v1,simulate@@PHYSICS_1.0");
#else
int simulate_v2(int x) { return x * 2; }
__asm__(".symver simulate_v1,simulate@PHYSICS_1.0");
__asm__(".symver simulate_v2,simulate@@PHYSICS_2.0");
#endif
C
provider() {
    cc -shared -fPIC physics.c -Wl,-soname,libphysics.so "$@"
}
plugin() {
    cc -shared -fPIC -I"../$src" '-Wl,-z,lazy,-rpath,$ORIGIN:$ORIGIN/..' "$@" -L. -lphysics ../liblua.so.5.4
}
provider -DLEGACY -Wl,--version-script=v1.map -o libphysics.so
plugin ../game.c -o game.so
sha256sum game.so > old.sha256
../lua -e 'assert(require("game").simulate(100)==101)'
mv libphysics.so legacy/libphysics.so
provider -Wl,--version-script=v2.map -o libphysics.so
plugin ../game.c -Dluaopen_game=luaopen_game2 -o game2.so
ldd -v game.so
/lib/ld.so --list-versions game2.so

cat > multi.c <<'C'
#include <lua.h>
#include <lauxlib.h>
#include <dlfcn.h>
typedef int (*simulation)(int);
static simulation old, modern;
static void *handle;
static int legacy(lua_State *L) {
    lua_pushinteger(L, old(luaL_checkinteger(L, 1)));
    return 1;
}
static int current(lua_State *L) {
    lua_pushinteger(L, modern(luaL_checkinteger(L, 1)));
    return 1;
}
int luaopen_multiphysics(lua_State *L) {
    if (!handle) handle=dlopen("libphysics.so", RTLD_NOW);
    if (!handle) return luaL_error(L, "%s", dlerror());
    old=dlvsym(handle,"simulate","PHYSICS_1.0");
    modern=dlvsym(handle,"simulate","PHYSICS_2.0");
    if (!old || !modern || (simulation)dlsym(handle,"simulate")!=modern)
        return luaL_error(L, "wrong physics ABI");
    lua_newtable(L);
    lua_pushcfunction(L, legacy);
    lua_setfield(L, -2, "legacy");
    lua_pushcfunction(L, current);
    lua_setfield(L, -2, "modern");
    return 1;
}
__attribute__((destructor)) static void release(void) {
    if (handle) dlclose(handle);
}
C
cc -shared -fPIC -I"../$src" multi.c ../liblua.so.5.4 -ldl '-Wl,-rpath,$ORIGIN' -o multiphysics.so
cat > wrapper.c <<'C'
#include <dlfcn.h>
#include <stdlib.h>
int wrap(int x) {
    int (*next)(int)=dlvsym(RTLD_NEXT,"simulate","PHYSICS_2.0");
    if (!next) abort();
    return next(x)+8900;
}
__asm__(".symver wrap,simulate@PHYSICS_2.0");
C
echo 'PHYSICS_2.0 { global: simulate; local: *; };' > wrapper.map
cc -shared -fPIC wrapper.c -L. -Wl,--version-script=wrapper.map,--no-as-needed -lphysics -ldl '-Wl,-rpath,$ORIGIN' -o versioned-wrapper.so

both='local a,b=require("game"),require("game2")
assert(a.simulate(100)==101 and b.simulate(100)==200)
local p=require("multiphysics")
assert(p.legacy(100)==101 and p.modern(100)==200)'
wrapped='assert(require("game").simulate(100)==101 and require("game2").simulate(100)==9100)'
../lua -e "$both"
../lua-lazy -e "$both"
LD_PRELOAD=./versioned-wrapper.so ../lua-lazy -e "$wrapped"
/lib/ld.so --preload ./versioned-wrapper.so ../lua -e "$wrapped"
LD_PRELOAD=../override.so ../lua-lazy -e 'assert(require("game").simulate(100)==9001 and require("game2").simulate(100)==9001)'
LD_LIBRARY_PATH=./legacy ../lua-lazy -e '
local g=require("game")
local ok,err=pcall(require,"game2")
assert(not ok and string.find(err,"PHYSICS_2.0",1,true),err)
assert(g.simulate(100)==101)'
../lua -e "$both"
sha256sum -c old.sha256
echo 'saeos Lua ABI versions PASS'
echo 'From lua-native run cd versions and then ../lua'
echo 'Or run LD_PRELOAD=./versioned-wrapper.so LD_DEBUG=versions,bindings ../lua-lazy'
echo 'print(require("game").simulate(100), require("game2").simulate(100))'
)

echo 'Building the loader inspector and audit modules'
dev=/usr/share/saeos-dev
cc -shared -fPIC -I"$src" "$dev/lua-inspect.c" -L. -llua -ldl '-Wl,-rpath,$ORIGIN' -o loader.so
cat > audit-helper.c <<'C'
int audit_helper(void) { return 73; }
int simulate(int x) { (void)x; return -42; }
C
cc -shared -fPIC audit-helper.c -o libaudithelper.so
auditor() {
    cc -shared -O2 -fPIC "$dev/lua-audit.c" "$@" -ldl
}
auditor -DLOGGER -L. -laudithelper '-Wl,-rpath,$ORIGIN' -o audit.so
auditor -DCOUNTER -o counter.so
auditor -DCOUNTER -DQUIET -o count.so
auditor -DREDIRECT -o redirect.so
auditor -DSEARCH -o search.so
auditor -DNOOP -o noop.so
auditor -DVERSIONED -DREDIRECT -o versions/audit-v2.so
echo 'int simulate(int x){return x*2;}' > double.c
cc -shared -fPIC double.c -o double.so

inspect='local l=require("loader")
local before=l.changes()
local g=require("game")
assert(g.simulate(100)==101)
assert(l.changes()>=before+2)
local p=l.symbol("./libphysics.so","simulate")
assert(p.symbol=="simulate" and l.address(p.address).library==p.library)
assert(#l.headers("./game.so")>0 and l.tls("./libphysics.so").data~=0)
for _,m in ipairs(l.list()) do assert(not m.name:find("audit")) end
l.modules()
assert(g.simulate(100)==102)'
LD_AUDIT=./audit.so ./lua-lazy -e "$inspect" 2>audit.log || { cat audit.log >&2; exit 1; }
/usr/libexec/saeos-bash/awk '/BIND .*game[.]so -> .*libphysics[.]so : simulate/{n++} END{exit n!=1}' audit.log
LD_AUDIT=./counter.so check_physics 101 102 ./lua-lazy
LD_AUDIT=./redirect.so check_physics 9001 9001 ./lua-lazy
check_physics 9001 9001 /lib/ld.so --audit ./redirect.so ./lua
LD_AUDIT=./search.so check_physics 200 200 ./lua
LD_AUDIT=./audit.so:./counter.so:./redirect.so check_physics 9001 9001 ./lua-lazy
LD_AUDIT=./redirect.so:./audit.so:./counter.so check_physics 9001 9001 ./lua-lazy 2>chain.log || { cat chain.log >&2; exit 1; }
/usr/libexec/saeos-bash/awk '/simulate alternate/{a++} /simulations=1 alternate=1/{b++} END{exit a!=1 || b!=1}' chain.log
(
cd versions
LD_AUDIT=./audit-v2.so ../lua-lazy -e 'assert(require("game").simulate(100)==101 and require("game2").simulate(100)==9001)'
)
check_physics 101 102 ./lua-lazy
echo 'saeos Lua auditing and introspection PASS'
echo 'From lua-native run LD_AUDIT=./audit.so ./lua-lazy'
echo 'loader=require("loader"); loader.modules()'
echo 'game=require("game"); print(game.simulate(100)); loader.modules()'
echo 'For redirection run /lib/ld.so --audit ./redirect.so ./lua'

echo 'Building independent Lua namespaces'
(
mkdir namespaces
cd namespaces
mkdir legacy modern current nested
bridge() {
    cc -O2 -fPIC -shared -I"../$src" "$dev/lua-namespace.c" "$@" ../liblua.so.5.4 -ldl
}
bridge '-Wl,-rpath,$ORIGIN/..' -o namespace.so
bridge -DBRIDGE '-Wl,-rpath,$ORIGIN/../..' -o nested/runtime.so
cc -shared -fPIC ../physics.c -o libphysics.so
echo 'int engine(int n){return n+1;} int simulate(int n){return engine(n);}' > legacy.c
echo 'int engine(int n){return n*2;} int simulate(int n){return engine(n);}' > modern.c
cat > game.c <<'C'
#include <dlfcn.h>
extern int engine(int);
int simulate(int n){return engine(n);}
void *local_lookup(void){return dlsym(RTLD_DEFAULT,"engine");}
C
for kind in legacy modern; do
    cc -shared -fPIC "$kind.c" -Wl,-soname,libphysics.so.1 -o "$kind/libphysics.so.1"
    cc -shared -fPIC game.c "$kind/libphysics.so.1" '-Wl,-z,lazy,-rpath,$ORIGIN' -o "$kind/game.so"
done
cc -shared -fPIC game.c legacy/libphysics.so.1 '-Wl,-rpath,$ORIGIN' -o current/game.so
bridge -DNATIVE legacy/libphysics.so.1 '-Wl,-rpath,$ORIGIN/../..' -o nested/native.so
cat "$dev/namespace-demo.lua" > demo.lua
../lua demo.lua
LD_AUDIT=../counter.so ../lua-lazy demo.lua
echo 'saeos Lua namespaces PASS'
echo 'From lua-native run cd namespaces and then ../lua demo.lua'
echo 'Or run LD_DEBUG=namespaces ../lua'
echo 'a=require("namespace").lua(); a:execute("counter=42"); print(a:eval("counter")); a:close()'
)
