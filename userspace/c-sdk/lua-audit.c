/* Compile the same callback contract in several modes from the guest shell. */
#include <link.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#ifdef LOGGER
extern int audit_helper(void);
#endif
static volatile unsigned bindings, simulations, alternates, opens, closes;
static _Thread_local unsigned initialized = 123;
unsigned la_version(unsigned v)
{
    if (v < LAV_CURRENT || initialized != 123)
        return 0;
#ifdef LOGGER
    if (audit_helper() != 73 || !dlsym(RTLD_DEFAULT, "audit_helper"))
        return 0;
#endif
    return LAV_CURRENT;
}

#ifndef NOOP
unsigned la_objopen(struct link_map *map, Lmid_t id, uintptr_t *cookie)
{
    (void)id;
    *cookie = (uintptr_t)map;
    opens++;
#ifdef LOGGER
    fprintf(stderr, "[AUDIT] OPEN %s\n", map->l_name);
#endif
    return LA_FLG_BINDTO | LA_FLG_BINDFROM;
}
unsigned la_objclose(uintptr_t *cookie)
{
    closes++;
#ifdef LOGGER
    fprintf(stderr, "[AUDIT] CLOSE %s\n", ((struct link_map *)*cookie)->l_name);
#endif
    return 0;
}
#ifdef SEARCH
char *la_objsearch(const char *name, uintptr_t *cookie, unsigned flag)
{
    (void)cookie;
    if (flag == LA_SER_ORIG && !strcmp(name, "libphysics.so"))
        return "./double.so";
    return (char *)name;
}
#endif
#ifdef VERSIONED
static int modern(struct link_map *m, unsigned index)
{
    Elf64_Versym *versions = NULL;
    Elf64_Verdef *node = NULL;
    const char *strings = NULL;
    for (Elf64_Dyn *d = m->l_ld; d->d_tag; d++) {
        void *p = (void *)(m->l_addr + d->d_un.d_ptr);
        if (d->d_tag == DT_STRTAB)
            strings = p;
        if (d->d_tag == DT_VERSYM)
            versions = p;
        if (d->d_tag == DT_VERDEF)
            node = p;
    }
    if (!versions || !strings)
        return 0;
    while (node) {
        if (node->vd_ndx == (versions[index] & 0x7fff)) {
            Elf64_Verdaux *aux = (void *)((char *)node + node->vd_aux);
            return !strcmp(strings + aux->vda_name, "PHYSICS_2.0");
        }
        if (!node->vd_next)
            break;
        node = (void *)((char *)node + node->vd_next);
    }
    return 0;
}
#endif
#ifdef REDIRECT
static int replacement(int input)
{
    (void)input;
    return 9001;
}
#endif
uintptr_t la_symbind64(Elf64_Sym *s, unsigned index, uintptr_t *from, uintptr_t *to,
                       unsigned *flags, const char *name)
{
    bindings++;
    if (strcmp(name, "simulate"))
        return s->st_value;
    simulations++;
    if (*flags & LA_SYMB_ALTVALUE)
        alternates++;
#ifdef LOGGER
    fprintf(stderr, "[AUDIT] BIND %s -> %s : simulate%s\n", ((struct link_map *)*from)->l_name,
            ((struct link_map *)*to)->l_name, *flags & LA_SYMB_ALTVALUE ? " alternate" : "");
#endif
#ifdef VERSIONED
    if (!modern((struct link_map *)*to, index))
        return s->st_value;
#endif
#ifdef REDIRECT
    return (uintptr_t)replacement;
#else
    return s->st_value;
#endif
}
#ifdef COUNTER
__attribute__((destructor)) static void finish(void)
{
    if (opens != closes)
        abort();
#ifndef QUIET
    fprintf(stderr, "[AUDIT] bindings=%u simulations=%u alternate=%u\n", bindings, simulations,
            alternates);
#endif
}
#endif
#endif
