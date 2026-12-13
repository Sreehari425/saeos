/* Public-API loader inspector. All records returned to Lua are copies. */
#include <lauxlib.h>
#include <link.h>
#include <lua.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static void number(lua_State *L, const char *k, uintptr_t n)
{
    lua_pushinteger(L, (lua_Integer)n);
    lua_setfield(L, -2, k);
}
static void text(lua_State *L, const char *k, const char *s)
{
    lua_pushstring(L, s);
    lua_setfield(L, -2, k);
}

/* Do not longjmp through a loader iterator if Lua runs out of memory. */
struct row {
    uintptr_t base, module, data;
    char *name;
};
struct snapshot {
    struct row *rows;
    size_t count;
    unsigned long long adds, subs;
};
static int visit(struct dl_phdr_info *p, size_t n, void *arg)
{
    struct snapshot *s = arg;
    if (n < sizeof(*p))
        return 1;
    struct row *r = realloc(s->rows, (s->count + 1) * sizeof(*r));
    if (!r)
        return 1;
    s->rows = r;
    r += s->count;
    r->name = strdup(*p->dlpi_name ? p->dlpi_name : "<main>");
    if (!r->name)
        return 1;
    r->base = p->dlpi_addr;
    r->module = p->dlpi_tls_modid;
    r->data = (uintptr_t)p->dlpi_tls_data;
    s->adds = p->dlpi_adds;
    s->subs = p->dlpi_subs;
    s->count++;
    return 0;
}
static int list(lua_State *L)
{
    struct snapshot s = {0};
    int result = dl_iterate_phdr(visit, &s);
    lua_newtable(L);
    for (size_t i = 0; i < s.count; i++) {
        struct row *r = &s.rows[i];
        lua_newtable(L);
        number(L, "base", r->base);
        number(L, "module", r->module);
        number(L, "tls", r->data);
        text(L, "name", r->name);
        lua_rawseti(L, -2, i + 1);
        free(r->name);
    }
    free(s.rows);
    if (result)
        return luaL_error(L, "loader snapshot failed");
    number(L, "adds", s.adds);
    number(L, "subs", s.subs);
    return 1;
}
static int modules(lua_State *L)
{
    list(L);
    puts("BASE  TLS  OBJECT");
    for (int i = 1; i <= (int)lua_rawlen(L, -1); i++) {
        lua_rawgeti(L, -1, i);
        lua_getfield(L, -1, "base");
        lua_getfield(L, -2, "module");
        lua_getfield(L, -3, "name");
        printf("%p  %lu  %s\n", (void *)(uintptr_t)lua_tointeger(L, -3),
               (unsigned long)lua_tointeger(L, -2), lua_tostring(L, -1));
        lua_pop(L, 4);
    }
    return 0;
}
static int changes(lua_State *L)
{
    list(L);
    lua_getfield(L, -1, "adds");
    lua_getfield(L, -2, "subs");
    return 2;
}
static int describe(lua_State *L, void *address)
{
    Dl_info info;
    if (!dladdr(address, &info)) {
        lua_pushnil(L);
        return 1;
    }
    lua_newtable(L);
    text(L, "library", info.dli_fname);
    text(L, "symbol", info.dli_sname);
    number(L, "base", (uintptr_t)info.dli_fbase);
    number(L, "address", (uintptr_t)info.dli_saddr);
    return 1;
}
static int address(lua_State *L) { return describe(L, (void *)(uintptr_t)luaL_checkinteger(L, 1)); }
static int inspect(lua_State *L)
{
    int mode = lua_tointeger(L, lua_upvalueindex(1));
    const char *path = luaL_checkstring(L, 1);
    const char *name = mode == 0 ? luaL_checkstring(L, 2) : NULL;
    const char *ver = luaL_optstring(L, 3, NULL);
    void *h = dlopen(path, RTLD_LAZY);
    if (!h)
        return luaL_error(L, "%s", dlerror());
    if (!mode) {
        void *p = ver ? dlvsym(h, name, ver) : dlsym(h, name);
        if (!p) {
            lua_pushstring(L, dlerror());
            dlclose(h);
            return lua_error(L);
        }
        describe(L, p);
    } else if (mode == 1) {
        const Elf64_Phdr *ph;
        int n = dlinfo(h, RTLD_DI_PHDR, &ph);
        lua_newtable(L);
        for (int i = 0; i < n; i++) {
            lua_newtable(L);
            number(L, "type", ph[i].p_type);
            number(L, "flags", ph[i].p_flags);
            number(L, "vaddr", ph[i].p_vaddr);
            number(L, "size", ph[i].p_memsz);
            lua_rawseti(L, -2, i + 1);
        }
    } else {
        size_t module = 0;
        void *data = NULL;
        dlinfo(h, RTLD_DI_TLS_MODID, &module);
        dlinfo(h, RTLD_DI_TLS_DATA, &data);
        lua_newtable(L);
        number(L, "module", module);
        number(L, "data", (uintptr_t)data);
    }
    dlclose(h);
    return 1;
}
int luaopen_loader(lua_State *L)
{
    static const luaL_Reg api[] = {{"list", list},
                                   {"modules", modules},
                                   {"changes", changes},
                                   {"address", address},
                                   {NULL, NULL}};
    luaL_newlib(L, api);
    const char *names[] = {"symbol", "headers", "tls"};
    for (int i = 0; i < 3; i++) {
        lua_pushinteger(L, i);
        lua_pushcclosure(L, inspect, 1);
        lua_setfield(L, -2, names[i]);
    }
    return 1;
}
