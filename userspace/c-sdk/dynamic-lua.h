/* Included by the static guest test driver after extraction of Lua. */
static int install_header(const char *name)
{
    char path[128];
    snprintf(path, sizeof path, "/usr/include/%s", name);
    FILE *in = fopen(name, "rb");
    FILE *out = fopen(path, "wb");
    if (!in || !out) return 1;
    char buffer[4096];
    size_t n;
    while ((n = fread(buffer, 1, sizeof buffer, in))) {
        if (fwrite(buffer, 1, n, out) != n) return 1;
    }
    return ferror(in) || fclose(in) || fclose(out);
}

static int dynamic_lua(void)
{
    /* luac uses Lua internals. Select luaconf.h's portable extern branch. */
    if (source("shared.mk",
        "shared: $(ALL_O)\n"
        "\tcc -shared -Wl,-soname,liblua.so.5.4 -o /usr/lib/liblua.so.5.4 $(BASE_O) -lm -ldl\n"
        "\tcc -o lua lua.o -llua\n"
        "\tcc -o luac luac.o -llua\n") ||
        source("/usr/lib/liblua.so", "INPUT ( /usr/lib/liblua.so.5.4 )\n") ||
        RUN("make", "-f", "Makefile", "-f", "shared.mk", "shared", "CC=cc",
            "MYCFLAGS=-fPIC -U__ELF__ -DLUA_USE_POSIX -DLUA_USE_DLOPEN") ||
        static_elf("lua") || static_elf("luac") ||
        install_header("lua.h") || install_header("luaconf.h") ||
        install_header("lauxlib.h") || install_header("lualib.h"))
        return 8;
    if (source("physics.c",
        "static _Thread_local int runs;\n"
        "int simulate(int n) { return n + ++runs; }\n") ||
        source("game.c",
        "#include <lua.h>\n#include <lauxlib.h>\n"
        "extern int simulate(int);\n"
        "static int run(lua_State *L) { lua_pushinteger(L, simulate(luaL_checkinteger(L,1))); return 1; }\n"
        "int luaopen_game(lua_State *L) { lua_newtable(L); lua_pushcfunction(L, run);"
        "lua_setfield(L,-2,\"simulate\"); return 1; }\n") ||
        RUN("cc", "-fPIC", "-shared", "physics.c", "-o", "libphysics.so") ||
        RUN("cc", "-fPIC", "-shared", "game.c", "-L.", "-lphysics", "-llua",
            "-Wl,-rpath,$ORIGIN", "-o", "game.so") ||
        RUN("ldd", "game.so") ||
        RUN("./lua", "-e", "local g=require('game'); assert(g==require('game')); assert(g.simulate(100)==101 and g.simulate(100)==102)"))
        return 9;
    if (source("physics.c", "int simulate(int n) { return n * 2; }\n") ||
        RUN("cc", "-fPIC", "-shared", "physics.c", "-o", "new.so") ||
        rename("new.so", "libphysics.so") ||
        RUN("./lua", "-e", "assert(require('game').simulate(100)==200)"))
        return 10;
    puts("saeos dynamic Lua plugins PASS");
    return 0;
}
