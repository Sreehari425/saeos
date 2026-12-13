#include <link.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#define CHECK(x)                                                                                   \
    do {                                                                                           \
        if (!(x)) {                                                                                \
            printf("inspect failed line %d\n", __LINE__);                                          \
            exit(1);                                                                               \
        }                                                                                          \
    } while (0)
_Static_assert(sizeof(struct link_map) == 40 && offsetof(struct link_map, l_ld) == 16, "map");
_Static_assert(sizeof(struct r_debug) == 40 && offsetof(struct r_debug, r_state) == 24, "debug");
_Static_assert(sizeof(struct dl_phdr_info) == 64 && offsetof(struct dl_phdr_info, dlpi_adds) == 32,
               "phdr");
_Static_assert(sizeof(Elf64_Phdr) == 56 && sizeof(Elf64_Sym) == 24 && sizeof(Elf64_Dyn) == 16,
               "ELF");
static struct r_debug *debug;
extern Elf64_Dyn _DYNAMIC[];
static int count, seen;
static unsigned long long adds, subs;
static void *handle;
static int stop(struct dl_phdr_info *p, size_t n, void *arg)
{
    CHECK(!*p->dlpi_name && n == sizeof(*p) && arg == handle);
    return 37;
}
static int visit(struct dl_phdr_info *p, size_t n, void *arg)
{
    CHECK(n == sizeof(*p) && p->dlpi_phnum && p->dlpi_phdr);
    CHECK(!strstr(p->dlpi_name, "audit"));
    adds = p->dlpi_adds;
    subs = p->dlpi_subs;
    if (!count++ && arg) {
        CHECK(dl_iterate_phdr(stop, handle) == 37);
        CHECK(!dlclose(handle));
        void *other = dlopen("/test/libversions.so", RTLD_NOW);
        CHECK(other && !dlclose(other));
    }
    if (strstr(p->dlpi_name, "plugin.so")) {
        CHECK(p->dlpi_tls_modid && p->dlpi_tls_data);
        seen++;
    }
    return 0;
}
__attribute__((noinline)) void ready_for_debugger(void) { __asm__ volatile("nop"); }
int main(void)
{
    for (Elf64_Dyn *d = _DYNAMIC; d->d_tag; d++)
        if (d->d_tag == DT_DEBUG)
            debug = (void *)d->d_un.d_ptr;
    CHECK(debug && debug->r_version == 1 && debug->r_state == RT_CONSISTENT && debug->r_brk);
    struct link_map *head = debug->r_map, *map;
    CHECK(head && !head->l_prev && head->l_next->l_addr == debug->r_ldbase);
    CHECK(!dlinfo(dlopen(NULL, RTLD_NOW), RTLD_DI_LINKMAP, &map) && map == head);
    CHECK(!dl_iterate_phdr(visit, NULL) && count >= 3);
    unsigned long long initial = adds;
    ready_for_debugger();
    handle = dlopen("/lib/plugin.so", RTLD_NOW);
    CHECK(handle && !dlinfo(handle, RTLD_DI_LINKMAP, &map));
    CHECK(head == debug->r_map && map->l_prev->l_next == map && !map->l_next);
    size_t mod;
    void *tls = (void *)1;
    Lmid_t ns;
    char path[4096];
    const Elf64_Phdr *ph;
    CHECK(!dlinfo(handle, RTLD_DI_TLS_MODID, &mod) && mod);
    CHECK(!dlinfo(handle, RTLD_DI_TLS_DATA, &tls) && !tls);
    CHECK(!dlinfo(handle, RTLD_DI_LMID, &ns) && ns == 0);
    CHECK(!dlinfo(handle, RTLD_DI_ORIGIN, path) && !strcmp(path, "/lib"));
    CHECK(dlinfo(handle, RTLD_DI_PHDR, &ph) > 0 && ph);
    int (*tick)(void) = dlsym(handle, "tick");
    Dl_info info;
    void *detail;
    CHECK(tick && tick() == 42 && dladdr(tick, &info));
    CHECK(!strcmp(info.dli_sname, "tick") && info.dli_saddr == (void *)tick);
    CHECK(dladdr1(tick, &info, &detail, RTLD_DL_LINKMAP) && detail == map);
    CHECK(dladdr1(tick, &info, &detail, RTLD_DL_SYMENT) && ((Elf64_Sym *)detail)->st_size);
    CHECK(dladdr(map->l_ld, &info) && !info.dli_sname);
    CHECK(!dladdr(NULL, &info) && !dladdr1(tick, &info, &detail, 99));
    CHECK(!dlinfo(handle, RTLD_DI_TLS_DATA, &tls) && tls);
    CHECK(dlinfo(handle, 88, &ns) == -1 && dlerror());
    CHECK(!dlclose(handle));
    CHECK(!dladdr(tick, &info) && dlinfo(handle, RTLD_DI_LMID, &ns) == -1 && dlerror());
    handle = dlopen("/lib/plugin.so", RTLD_NOW);
    CHECK(handle && ((int (*)(void))dlsym(handle, "tick"))() == 42);
    count = 0;
    CHECK(!dl_iterate_phdr(visit, handle) && seen == 1 && adds == initial + 2);
    count = 0;
    CHECK(!dl_iterate_phdr(visit, NULL) && seen == 1 && subs == 3);
    puts("loader introspection PASS");
    return 0;
}
