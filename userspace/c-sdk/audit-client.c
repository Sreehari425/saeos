#include <link.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#define CHECK(c)                                                                                   \
    do {                                                                                           \
        if (!(c)) {                                                                                \
            printf("audit client failed %d\n", __LINE__);                                          \
            exit(2);                                                                               \
        }                                                                                          \
    } while (0)
extern int number(void);
static _Thread_local int mytls = 8;
static int expected;
extern size_t __saeos_loader_allocations(void);
static void *worker(void *unused)
{
    (void)unused;
    CHECK(mytls++ == 8);
    CHECK(number() == expected);
    int (*f)(void) = dlvsym(RTLD_DEFAULT, "number", "TEST_2");
    CHECK(f && f() == expected);
    return NULL;
}
int main(int argc, char **argv)
{
    expected = argc > 1 && !strcmp(argv[1], "redirect") ? 9001 : 2;
    CHECK(!dlsym(RTLD_DEFAULT, "private_helper") && dlerror());
    CHECK(!dlsym(RTLD_DEFAULT, "tick") && dlerror());
    pthread_t t[4];
    for (int i = 0; i < 4; i++)
        CHECK(!pthread_create(&t[i], NULL, worker, NULL));
    for (int i = 0; i < 4; i++)
        CHECK(!pthread_join(t[i], NULL));
    CHECK(number() == expected && mytls == 8);
    size_t warm = 0;
    int loops = argc > 1 && !strcmp(argv[1], "stress") ? 10000 : 2;
    for (int i = 0; i < loops; i++) {
        void *h = dlopen("remapped.so", RTLD_LAZY);
        CHECK(h);
        int (*fn)(void) = dlsym(h, "tick");
        CHECK(fn && fn() == (expected == 2 ? 42 : 9001));
        CHECK(!dlclose(h));
        if (i == 10)
            warm = __saeos_loader_allocations();
        if (i > 10)
            CHECK(warm == __saeos_loader_allocations());
    }
    CHECK(!dlopen("/lib/broken.so", RTLD_NOW) && dlerror());
    printf("audit client PASS cycles=%d\n", loops);
    return 0;
}
