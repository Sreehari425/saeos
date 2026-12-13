#ifdef LDSO_BENCH
#include "ldso-bench.h"
#endif

static int install_file(const char *name, const char *path)
{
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

/* Exercise the same bootstrap that ships in the development image. */
static int dynamic_lua(char *url)
{
    if (RUN("/bin/bash", "/usr/share/saeos-dev/lua.sh", url, "/test/fixture-ca.pem") ||
        chdir("lua-native") || static_elf("lua") || static_elf("luac") || static_elf("lua-lazy") ||
        RUN("/lib/ld.so", "--list", "./game.so") ||
        RUN("/lib/ld.so", "--library-path", ".", "./lua", "-e",
            "assert(require('game').simulate(100)==101)"))
        return 8;
#ifdef LDSO_BENCH
#ifdef LDSO_AUDIT_BENCH
    if (RUN("cc", "-O2", "/usr/share/saeos-dev/audit-bench.c", "-L.", "-lphysics",
            "-Wl,-rpath,$ORIGIN", "-Wl,-z,lazy", "-o", "micro")) return 13;
    benchmark_auditors();
#elif defined(LDSO_PERF)
    for (int round = 0; round < 3; ++round) benchmark_lua();
#else
    benchmark_lua();
#endif
#endif
#ifdef NAMESPACE_BENCH
    if (chdir("namespaces") ||
        RUN("cc", "-O2", "/usr/share/saeos-dev/namespace-bench.c", "-o", "bench") ||
        RUN("/bin/bash", "-ec", "./bench eager; ./bench lazy; LD_BIND_NOT=1 ./bench uncached; "
            "LD_AUDIT=../count.so ./bench audited; LD_AUDIT=../count.so LD_DEBUG=statistics ./bench diagnostics") ||
        chdir("..")) return 13;
    puts("namespace benchmark suite PASS");
#endif
    /* Also check the system SDK layout for a new client of guest-built Lua. */
    if (install_file("liblua.so.5.4", "/usr/lib/liblua.so.5.4") ||
        source("/usr/lib/liblua.so", "INPUT ( /usr/lib/liblua.so.5.4 )\n") ||
        install_file("lua-5.4.9/src/lua.h", "/usr/include/lua.h") ||
        install_file("lua-5.4.9/src/luaconf.h", "/usr/include/luaconf.h") ||
        install_file("lua-5.4.9/src/lauxlib.h", "/usr/include/lauxlib.h") ||
        install_file("lua-5.4.9/src/lualib.h", "/usr/include/lualib.h"))
        return 9;
    if (source("client.c", "#include <lua.h>\nint main(void) { return lua_version(NULL) != 504; }\n") ||
        RUN("cc", "-o", "client", "client.c", "-llua") ||
        RUN("./client"))
        return 11;
    if (source("physics.c", "int simulate(int n) { return n * 2; }\n") ||
        RUN("cc", "-fPIC", "-shared", "physics.c", "-o", "new.so") ||
        rename("new.so", "libphysics.so") ||
        RUN("./lua", "-e", "local g=require('game'); assert(g.simulate(100)==200 and g.simulate(100)==200)"))
        return 10;
    puts("saeos dynamic Lua plugins PASS");
    return 0;
}
