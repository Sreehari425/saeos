#include "lazy-abi.h"
#include <dlfcn.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <sys/wait.h>

#define CHECK(x) do { if (!(x)) { printf("lazy failure %d\n", __LINE__); _exit(45); } } while (0)
static atomic_int arrived;
static int n = 2;
static void *const protected_word __attribute__((section(".data.rel.ro"), used)) = &n;
extern size_t __saeos_loader_allocations(void);

__attribute__((constructor)) static void init(void)
{
    CHECK(mixed(1, 0.25, &n, 0.75, (pair_t){4,5}) == 13);
}
__attribute__((destructor)) static void fini(void) { CHECK(final_call() == 81); }

static void *worker(void *arg)
{
    atomic_fetch_add(&arrived, 1);
    while (atomic_load(&arrived) < 8) {}
    CHECK(race((long)arg) == (long)arg + 42);
    return arg;
}

static void abi(void)
{
    for (int i = 0; i < 2; ++i) {
        struct triple s = aggregate(1,2,3,4,5,6,7,8);
        CHECK(s.x == 321 && s.y == 654 && s.z == 87);
        CHECK(mixed(1, 0.25, &n, 0.75, (pair_t){4,5}) == 13);
        CHECK(variadic(10, 1.,2.,3.,4.,5.,6.,7.,8.,9.,10.) == 55.);
    }
    pthread_t threads[8];
    for (long i = 0; i < 8; ++i) CHECK(!pthread_create(&threads[i], NULL, worker, (void *)i));
    for (int i = 0; i < 8; ++i) CHECK(!pthread_join(threads[i], NULL));
}

int main(int argc, char **argv)
{
    CHECK(argc == 2);
    if (!strcmp(argv[1], "abi")) {
        abi();
        puts("lazy ABI PASS");
        return 0;
    }
    if (!strcmp(argv[1], "relro")) {
        pid_t child = fork();
        CHECK(child >= 0);
        if (!child) {
            __asm__ volatile("movq $0, (%0)" :: "r"(&protected_word) : "memory");
            _exit(47);
        }
        int status;
        CHECK(waitpid(child, &status, 0) == child && WIFSIGNALED(status) && WTERMSIG(status) == 11);
        return 0;
    }
    if (!strcmp(argv[1], "repeat")) {
        CHECK(race(1) == 43);
        size_t warm = __saeos_loader_allocations();
        for (int i = 0; i < 1000; ++i) CHECK(race(i) == i + 42);
        CHECK(__saeos_loader_allocations() == warm);
        return 0;
    }
    if (!strcmp(argv[1], "now")) {
        CHECK(!dlopen("/test/missing.so", RTLD_LAZY) && dlerror());
        return 0;
    }
    CHECK(!dlopen("/test/missing.so", RTLD_NOW) && dlerror());
    void *bad = dlopen("/test/missing.so", RTLD_LAZY);
    CHECK(bad);
    if (!strcmp(argv[1], "fail")) {
        void (*fail)(void) = dlsym(bad, "fail");
        CHECK(fail);
        fail();
        return 46;
    }
    void *client = dlopen("/test/client.so", RTLD_LAZY);
    CHECK(client);
    void *provider = dlopen("/lib/plugin.so", RTLD_NOW | RTLD_GLOBAL);
    CHECK(provider);
    CHECK(!dlopen("/test/missing.so", RTLD_NOW) && dlerror());
    int (*use)(void) = dlsym(bad, "use_tick");
    CHECK(use && use() == 42 && !dlclose(bad));
    CHECK(dlopen("/test/client.so", RTLD_NOW) == client);
    CHECK(!dlclose(provider));
    use = dlsym(client, "use_tick");
    CHECK(use && use() == 43);
    CHECK(!dlclose(client) && !dlclose(client));
    CHECK(!dlsym(RTLD_DEFAULT, "tick") && dlerror());
    puts("lazy promotion PASS");
    return 0;
}
