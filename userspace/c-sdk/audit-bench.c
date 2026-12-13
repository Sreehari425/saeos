/* Guest microbenchmarks. Keep output and allocation checks outside timed loops. */
#include <link.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>
extern int simulate(int);
extern size_t __saeos_loader_allocations(void);

static unsigned long long now(void)
{
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts))
        abort();
    return ts.tv_sec * 1000000000ULL + ts.tv_nsec;
}

static int visit(struct dl_phdr_info *info, size_t size, void *arg)
{
    (void)arg;
    return !info->dlpi_phdr || size < sizeof(*info);
}

static void cycle(void)
{
    void *h = dlopen("./double.so", RTLD_NOW);
    if (!h || !dlsym(h, "simulate") || dlclose(h))
        abort();
}

int main(int argc, char **argv)
{
    if (argc != 2)
        return 1;
    void *h = dlopen(NULL, RTLD_LAZY), *p = dlsym(RTLD_DEFAULT, "printf");
    Dl_info info;
    struct link_map *map;
    if (!h || !p)
        return 2;
    unsigned long long start = now();
    if (!dladdr(p, &info))
        return 3;
    unsigned long long cold = now() - start;
    start = now();
    for (int i = 0; i < 1000; i++)
        if (!dladdr(p, &info))
            return 4;
    unsigned long long warm = (now() - start) / 1000;
    start = now();
    for (int i = 0; i < 1000; i++)
        if (dlinfo(h, RTLD_DI_LINKMAP, &map))
            return 5;
    unsigned long long query = (now() - start) / 1000;
    start = now();
    for (int i = 0; i < 100; i++)
        if (dl_iterate_phdr(visit, NULL))
            return 6;
    unsigned long long walk = (now() - start) / 100;
    int first = simulate(100);
    start = now();
    for (int i = 1; i <= 1000; i++)
        if (simulate(100) != (first == 9001 ? 9001 : 101 + i))
            return 7;
    unsigned long long plt = (now() - start) / 1000;
    for (int i = 0; i < 10; i++)
        cycle();
    size_t before = __saeos_loader_allocations();
    start = now();
    for (int i = 0; i < 100; i++)
        cycle();
    unsigned long long load = (now() - start) / 100;
    size_t after = __saeos_loader_allocations();
    printf("ldso-micro %s %s cold_ns=%llu warm_ns=%llu info_ns=%llu iterate_ns=%llu plt_ns=%llu "
           "cycle_ns=%llu before=%zu after=%zu\n",
           argv[1], getenv("LD_BIND_NOT")[0] ? "uncached" : "cached", cold, warm, query, walk, plt,
           load, before, after);
    return before != after;
}
