#include <dlfcn.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/wait.h>

#define CHECK(expr) do { if (!(expr)) { printf("preload check failed at %d\n", __LINE__); _exit(40); } } while (0)
extern int tick(void);
extern size_t __saeos_loader_allocations(void);
/* Keep Clang from folding the main constructor into static initialization. */
static volatile int events;
static int expected;
int precedence(void) { return 77; }
int protected_value(void) { return 99; }

void record(int layer)
{
    if (layer > 0) events = events * 10 + layer;
    else {
        CHECK(events % 10 == -layer);
        events /= 10;
        if (!events && expected) puts("preload fini PASS");
    }
}
__attribute__((constructor)) static void init(void) { record(3); }
__attribute__((destructor)) static void fini(void) { record(-3); }

static void *worker(void *arg)
{
    CHECK(tick() == expected);
    CHECK(!dlerror() && !dlsym(RTLD_NEXT, "no_such_symbol") && dlerror() && !dlerror());
    return arg;
}

int main(int argc, char **argv)
{
    CHECK(argc == 2);
    if (!strcmp(argv[1], "clean")) {
        CHECK(events == 3 && tick() == 42 && !getenv("LD_PRELOAD"));
        return 0;
    }
    int reverse = !strcmp(argv[1], "reverse");
    CHECK(events == (reverse ? 213 : 123));
    expected = reverse ? 4212 : 4221;
    CHECK(tick() == expected);
    CHECK(!dlsym(RTLD_NEXT, "absent"));
    pthread_t thread;
    CHECK(!pthread_create(&thread, NULL, worker, NULL) && !pthread_join(thread, NULL));
    CHECK(dlerror() && !dlerror());
    int (*first)(void) = dlsym(RTLD_NEXT, "tick");
    CHECK(first && first() == expected + 100);
    void *base = dlopen("libdirect.so", RTLD_NOW);
    int (*original)(void) = dlsym(base, "tick");
    CHECK(base && original && original() == 44 && !dlclose(base));
    size_t warm = 0;
    int cycles = !strcmp(argv[1], "stress") ? 10000 : 3;
    for (int i = 0; i < cycles; ++i) {
        void *h = dlopen("/test/one.so", RTLD_NOW);
        CHECK(h && !dlclose(h) && dlsym(RTLD_DEFAULT, "tick") == (void *)first);
        if (!i) warm = __saeos_loader_allocations();
        CHECK(__saeos_loader_allocations() == warm);
    }
    if (!strcmp(argv[1], "direct")) {
        pid_t pid = fork();
        CHECK(pid >= 0);
        if (!pid) {
            execv("/test/preload", (char *[]){"/test/preload", "clean", NULL});
            _exit(39);
        }
        int status;
        CHECK(waitpid(pid, &status, 0) == pid && !status);
    }
    puts("preload chain PASS");
    return 0;
}
