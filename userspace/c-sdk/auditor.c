#include <link.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#define VERIFY(c)                                                                                  \
    do {                                                                                           \
        if (!(c)) {                                                                                \
            printf("audit failed %d\n", __LINE__);                                                 \
            _exit(99);                                                                             \
        }                                                                                          \
    } while (0)
extern int private_helper(void);
static _Thread_local int local = 44;
static int balance, opened, closed, ready;
static unsigned calls;
static int check(struct dl_phdr_info *p, size_t n, void *data)
{
    (void)n;
    VERIFY(!strstr(p->dlpi_name, "client"));
    if (strstr(p->dlpi_name, "helper"))
        *(int *)data = 1;
    return 0;
}
unsigned la_version(unsigned v)
{
#ifdef BAD
    return 99;
#endif
    VERIFY(v == 2 && local == 44 && private_helper() == 73);
    int found = 0;
    VERIFY(!dl_iterate_phdr(check, &found) && found);
    void *volatile p = malloc(500);
    VERIFY(p);
    free(p);
    VERIFY(!dlopen(NULL, RTLD_NOW) && dlerror());
    VERIFY(dlsym(RTLD_DEFAULT, "private_helper"));
    return v;
}
void la_activity(uintptr_t *cookie, unsigned phase)
{
    VERIFY(*cookie);
    if (phase == LA_ACT_CONSISTENT)
        balance--;
    else
        balance++;
    VERIFY(balance == 0 || balance == 1);
}
unsigned la_objopen(struct link_map *map, Lmid_t ns, uintptr_t *cookie)
{
    VERIFY(ns == 0 && (void *)*cookie == map);
    *cookie = (uintptr_t)map->l_name;
    opened++;
    return LA_FLG_BINDTO | LA_FLG_BINDFROM;
}
unsigned la_objclose(uintptr_t *cookie)
{
    VERIFY(*cookie);
    closed++;
    return 0;
}
void la_preinit(uintptr_t *cookie)
{
    VERIFY(*cookie && !ready);
    ready = 1;
}
char *la_objsearch(const char *name, uintptr_t *cookie, unsigned flag)
{
    VERIFY(*cookie);
    if (flag == LA_SER_ORIG && !strcmp(name, "remapped.so"))
        return "/lib/plugin.so";
    return (char *)name;
}
int tick(void) { return 777; }
static int replacement(void)
{
    VERIFY(local == 44 && dlsym(RTLD_DEFAULT, "private_helper"));
    return 9001;
}
uintptr_t la_symbind64(Elf64_Sym *sym, unsigned index, uintptr_t *from, uintptr_t *to,
                       unsigned *flags, const char *name)
{
    VERIFY(*from && *to && index);
    if (!strcmp(name, "number") || !strcmp(name, "tick")) {
        VERIFY(local == 44);
        local++;
        VERIFY(dlvsym(RTLD_DEFAULT, "printf", "SAEOS_1.0"));
        local--;
        calls++;
#ifdef REDIRECT
        return (uintptr_t)replacement;
#elif defined(INVALID)
        return 1;
#elif defined(SECOND)
        VERIFY(*flags & LA_SYMB_ALTVALUE);
#endif
    }
    return sym->st_value;
}
__attribute__((destructor)) static void done(void)
{
    VERIFY(ready && opened == closed && !balance && calls);
    printf("audit lifecycle PASS calls=%u\n", calls);
}
