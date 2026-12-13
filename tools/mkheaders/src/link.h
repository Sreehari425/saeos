#define ElfW(type) Elf64_##type
struct link_map {
    Elf64_Addr l_addr;
    char *l_name;
    Elf64_Dyn *l_ld;
    struct link_map *l_next, *l_prev;
};
struct r_debug {
    int r_version;
    struct link_map *r_map;
    Elf64_Addr r_brk;
    enum { RT_CONSISTENT, RT_ADD, RT_DELETE } r_state;
    Elf64_Addr r_ldbase;
};
struct r_debug_extended { struct r_debug base; struct r_debug_extended *r_next; };
struct dl_phdr_info {
    Elf64_Addr dlpi_addr;
    const char *dlpi_name;
    const Elf64_Phdr *dlpi_phdr;
    Elf64_Half dlpi_phnum;
    unsigned long long dlpi_adds, dlpi_subs;
    size_t dlpi_tls_modid;
    void *dlpi_tls_data;
};
typedef int (*saeos_phdr_callback)(struct dl_phdr_info *, size_t, void *);
typedef int (*saeos_namespace_callback)(Lmid_t, struct link_map *, void *);
#ifdef __SAEOS_DYNAMIC__
int dl_iterate_namespaces(saeos_namespace_callback, void *);
int dl_iterate_phdr(saeos_phdr_callback, void *);
#else
static inline int dl_iterate_namespaces(saeos_namespace_callback cb, void *p) {
    (void)cb; (void)p; return -1;
}
static inline int dl_iterate_phdr(saeos_phdr_callback cb, void *p) {
    (void)cb; (void)p; return -1;
}
#endif
#define LAV_CURRENT 2
#define LA_FLG_BINDTO 1
#define LA_FLG_BINDFROM 2
#define LA_ACT_CONSISTENT 0
#define LA_ACT_ADD 1
#define LA_ACT_DELETE 2
#define LA_SER_ORIG 1
#define LA_SER_LIBPATH 2
#define LA_SER_RUNPATH 4
#define LA_SER_DEFAULT 64
#define LA_SYMB_DLSYM 8
#define LA_SYMB_ALTVALUE 16
unsigned int la_version(unsigned int);
void la_activity(uintptr_t *, unsigned int);
char *la_objsearch(const char *, uintptr_t *, unsigned int);
unsigned int la_objopen(struct link_map *, Lmid_t, uintptr_t *);
void la_preinit(uintptr_t *);
uintptr_t la_symbind64(Elf64_Sym *, unsigned int, uintptr_t *, uintptr_t *,
                       unsigned int *, const char *);
unsigned int la_objclose(uintptr_t *);
