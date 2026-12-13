#include <dlfcn.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <sys/wait.h>
#include <stdlib.h>
#include <errno.h>
#include <fcntl.h>
#include <sys/mman.h>

#define CHECK(expr) do { if (!(expr)) { \
    const char *err = dlerror(); \
    printf("dynamic test failed at %d %s %s\n", __LINE__, #expr, err ? err : ""); \
    exit(1); } } while (0)

static _Thread_local int startup = 12;
static int (*tick)(void);
static atomic_int stage;
static int ready;
static void *const relro_pointer __attribute__((section(".data.rel.ro"), used)) = &ready;
__attribute__((constructor)) static void init(void) { ready = 1; }
__attribute__((destructor)) static void fini(void) { if (stage) puts("dynamic fini PASS"); }

static void *thread(void *arg)
{
    CHECK(startup++ == 12);
    errno = 123;
    int first = arg != NULL;
    if (first) atomic_store(&stage, 1);
    while (atomic_load(&stage) < 2) {}
    CHECK(tick() == 42 && tick() == 43 && errno == 123);
    if (first) {
        atomic_store(&stage, 3);
        while (atomic_load(&stage) < 4) {}
        CHECK(tick() == 42);
    }
    return NULL;
}

static pthread_key_t key;
static void *pin_key(void *value)
{
    void *handle = dlopen("/lib/plugin.so", RTLD_NOW);
    CHECK(handle);
    void (*cleanup)(void *) = dlsym(handle, "key_cleanup");
    CHECK(cleanup && !pthread_key_create(&key, cleanup));
    CHECK(!pthread_setspecific(key, value));
    CHECK(!dlclose(handle));
    return NULL;
}

static void *pin_destructor(void *value)
{
    void *handle = dlopen("/lib/plugin.so", RTLD_LAZY);
    CHECK(handle);
    int (*register_cleanup)(int *) = dlsym(handle, "register_cleanup");
    CHECK(register_cleanup && !register_cleanup(value));
    CHECK(!dlclose(handle));
    pthread_exit(NULL);
    return NULL;
}

static void *plugin(void)
{
    void *handle = dlopen("/lib/plugin.so", RTLD_NOW);
    CHECK(handle);
    tick = dlsym(handle, "tick");
    CHECK(tick && tick() == 42);
    return handle;
}

extern size_t __saeos_loader_allocations(void);
struct stats { unsigned regions, shared, free, cached; size_t allocations; };
static struct stats snapshot(void)
{
    int fd = open("/proc/dynamic-stats", O_RDONLY);
    char buf[128] = {0};
    CHECK(fd >= 0 && read(fd, buf, sizeof buf - 1) > 0 && !close(fd));
    struct stats s;
    CHECK(sscanf(buf, "%u %u %u %u", &s.regions, &s.shared, &s.free, &s.cached) == 4);
    s.allocations = __saeos_loader_allocations();
    return s;
}

static void spawn(const char *mode)
{
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (!pid) {
        char *args[] = {"/test/dynamic", (char *)mode, NULL};
        execv(args[0], args);
        _exit(127);
    }
    int status;
    CHECK(waitpid(pid, &status, 0) == pid && !status);
}

static void loader(char **args, char **env, int expected)
{
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (!pid) {
        execve(args[0], args, env);
        _exit(126);
    }
    int status;
    CHECK(waitpid(pid, &status, 0) == pid);
    if (!WIFEXITED(status) || WEXITSTATUS(status) != expected)
        printf("loader %s %s status %d expected exit %d\n", args[0], args[1], status, expected);
    CHECK(WIFEXITED(status) && WEXITSTATUS(status) == expected);
}

static void preload_commands(int stress)
{
    char *empty[] = {NULL};
    char *run[] = {"PRELOAD_TEST=yes", NULL};
    char *env[] = {"PRELOAD_TEST=yes", "LD_LIBRARY_PATH=/test",
                   "LD_PRELOAD=/missing.so:$ORIGIN/one.so  one.so::two.so", NULL};
    loader((char *[]){"/test/preload", stress ? "stress" : "env", NULL}, env, 0);
    loader((char *[]){"/lib/ld.so", "--preload", "/test/one.so", "--preload",
           "/test/two.so", "/test/preload", "direct", NULL}, run, 0);
    loader((char *[]){"/lib/ld.so", "--preload", "/test/one.so", "/test/preload", "reverse", NULL},
           (char *[]){"PRELOAD_TEST=yes", "LD_PRELOAD=/test/two.so", NULL}, 0);
    loader((char *[]){"/bin/ldd", "/test/preload", NULL},
           (char *[]){"LD_PRELOAD=/test/one.so", NULL}, 0);
    loader((char *[]){"/lib/ld.so", "--list", "--preload", "/test/one.so", "/test/preload", NULL}, empty, 0);
    loader((char *[]){"/lib/ld.so", "--preload", "/missing.so", "/test/preload", "clean", NULL}, empty, 127);
    loader((char *[]){"/test/preload", "clean", NULL}, (char *[]){"LD_PRELOAD=/lib/malformed.so", NULL}, 127);
    loader((char *[]){"/test/preload", "clean", NULL}, (char *[]){"LD_PRELOAD=/lib/broken.so", NULL}, 127);

    for (int i = 0; i < 3; ++i) {
        void *group = dlopen("/test/local.so", RTLD_NOW);
        void *other = dlopen("/lib/plugin.so", RTLD_NOW);
        CHECK(group && other && dlsym(other, "unrelated"));
        int (*local)(void) = dlsym(group, "tick");
        CHECK(local && local() == 142);
        CHECK(dlopen("/test/local.so", RTLD_GLOBAL | RTLD_NOW) == group);
        CHECK(local() == 143 && !dlclose(group) && !dlclose(group) && !dlclose(other));
        CHECK(!dlsym(RTLD_DEFAULT, "tick") && dlerror());
    }
    puts("RTLD_NEXT local scope PASS");
}

#include "lazy-check.h"
#include "version-check.h"

static void commands(void)
{
    char *plain[] = {"LD_LIBRARY_PATH=/extra", NULL};
    char *run[] = {"LD_LIBRARY_PATH=/missing", "RUN_DIRECT=/test/direct", NULL};
    char *args[] = {"/lib/ld.so", "--library-path", "/missing:/extra", "/test/direct",
                    "--list", "two words", NULL};
    loader(args, run, 0);
    args[0] = "/lib/ld-saeos-x86_64.so.1";
    args[3] = "/test/fixed";
    run[1] = "RUN_DIRECT=/test/fixed";
    loader(args, run, 0);
    loader((char *[]){"/lib/ld.so", "--list", "--library-path", "/extra", "/test/direct", NULL},
           (char *[]){NULL}, 0);
    loader((char *[]){"/bin/ldd", "/test/direct", NULL}, plain, 0);
    loader((char *[]){"/lib/ld.so", "/test/dynamic", "child", NULL}, plain, 0);
    loader((char *[]){"/lib/ld.so", "--library-path", "/missing", "/test/direct", NULL}, plain, 127);
    loader((char *[]){"/lib/ld.so", "--library-path", NULL}, plain, 127);
    loader((char *[]){"/lib/ld.so", "/lib/plugin.so", NULL}, plain, 127);
    puts("direct loader PASS");
}

int main(int argc, char **argv)
{
    CHECK(ready && startup++ == 12);
    if (argc > 1 && !strcmp(argv[1], "child")) return 0;
    if (argc > 1 && !strcmp(argv[1], "sharing")) {
        CHECK(snapshot().shared > 0);
        return 0;
    }
    char *empty_env[]={NULL};
    loader((char *[]){"/v14/legacy",NULL},empty_env,0);
    loader((char *[]){"/v14/legacy",NULL},(char *[]){"LD_LIBRARY_PATH=/v14",NULL},0);
    loader((char *[]){"/v14/ld-saeos-x86_64.so.1","/v14/legacy",NULL},empty_env,0);
    loader((char *[]){"/test/namespaces",argc>1?"stress":"normal",NULL},empty_env,0);
    loader((char *[]){"/test/namespaces",argc>1?"stress":"audit",NULL},
           (char *[]){"LD_AUDIT=/test/ns-audit.so","AUDITED=1",NULL},0);
    loader((char *[]){"/v13/legacy",NULL},empty_env,0);
    loader((char *[]){"/v13/legacy",NULL},(char *[]){"LD_LIBRARY_PATH=/v13",NULL},0);
    loader((char *[]){"/v13/ld-saeos-x86_64.so.1","/v13/legacy",NULL},empty_env,0);
    loader((char *[]){"/test/inspect",NULL},empty_env,0);
    loader((char *[]){"/test/audit-client",argc>1?"stress":"normal",NULL},
        (char *[]){"LD_AUDIT=/test/BAD.so:/absent.so:/test/LOG.so:/test/LOG.so",argc>1?"LD_DEBUG=statistics":"LD_DEBUG=audit,statistics",NULL},0);
    loader((char *[]){"/lib/ld.so","--audit","/test/REDIRECT.so","--audit","/test/SECOND.so","/test/audit-client","redirect",NULL},
        (char *[]){"LD_BIND_NOW=1",NULL},0);
    loader((char *[]){"/test/audit-client",NULL},(char *[]){"LD_AUDIT=/test/LOG.so","LD_BIND_NOT=1",NULL},0);
    loader((char *[]){"/lib/ld.so","--audit","/test/BAD.so","/test/audit-client",NULL},empty_env,127);
    loader((char *[]){"/lib/ld.so","--audit","/test/INVALID.so","/test/audit-client",NULL},empty_env,127);
    loader((char *[]){"/lib/ld.so","--list","--audit","/test/BAD.so","/test/audit-client",NULL},empty_env,0);
    version_checks();
    lazy_checks();
    commands();
    preload_commands(argc > 1 && !strcmp(argv[1], "stress"));
    spawn("sharing");
    pid_t writer = fork();
    CHECK(writer >= 0);
    if (!writer) {
        __asm__ volatile("movq $0, (%0)" :: "r"(&relro_pointer) : "memory");
        _exit(1);
    }
    int status;
    CHECK(waitpid(writer, &status, 0) == writer);
    CHECK(WIFSIGNALED(status) && WTERMSIG(status) == 11);
    CHECK(!dlopen("/missing.so", RTLD_NOW) && dlerror() && !dlerror());
    struct stats before = snapshot();
    for (int i = 0; i < 3; ++i) {
        CHECK(!dlopen("/lib/broken.so", RTLD_NOW) && dlerror());
        CHECK(!dlopen("/lib/malformed.so", RTLD_NOW) && dlerror());
    }
    CHECK(snapshot().regions == before.regions);
    CHECK(snapshot().allocations == before.allocations);
    CHECK(mmap(NULL, 4096, PROT_READ|PROT_WRITE|PROT_EXEC,
               MAP_PRIVATE|MAP_ANONYMOUS, -1, 0) == MAP_FAILED);
    char *bad[] = {"/lib/malformed.so", NULL};
    CHECK(execv(bad[0], bad) == -1);
    pthread_t early, late;
    CHECK(pthread_create(&early, NULL, thread, &ready) == 0);
    while (atomic_load(&stage) != 1) {}
    void *handle = plugin();
    CHECK(!dlsym(RTLD_DEFAULT, "tick") && dlerror());
    CHECK(dlopen("/lib/plugin.so", RTLD_NOW | RTLD_GLOBAL) == handle);
    CHECK(dlsym(RTLD_DEFAULT, "tick") == (void *)tick);
    CHECK(!dlclose(handle) && tick() == 43);
    atomic_store(&stage, 2);
    CHECK(pthread_create(&late, NULL, thread, NULL) == 0);
    CHECK(!pthread_join(late, NULL));
    while (atomic_load(&stage) != 3) {}
    CHECK(!dlclose(handle));
    handle = plugin();
    atomic_store(&stage, 4);
    CHECK(!pthread_join(early, NULL));
    CHECK(!dlclose(handle));
    CHECK(startup == 13);
    int result = 0;
    pthread_t closing;
    CHECK(!pthread_create(&closing, NULL, pin_destructor, &result));
    CHECK(!pthread_join(closing, NULL) && result == 42);
    CHECK(!pthread_create(&closing, NULL, pin_key, &result));
    CHECK(!pthread_join(closing, NULL) && result == 17);
    CHECK(!pthread_key_delete(key));
    puts("dynamic TLS and dlopen PASS");

    int fd = open("/lib/plugin.so", O_RDONLY);
    CHECK(fd >= 0);
    unsigned char *a = mmap(NULL, 4096, PROT_READ, MAP_PRIVATE, fd, 0);
    unsigned char *b = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0);
    CHECK(a != MAP_FAILED && b != MAP_FAILED && a != b && a[0] == 127 && b[0] == 127);
    b[0] = 1;
    CHECK(a[0] == 127);
    CHECK(!munmap(a,4096) && !munmap(b,4096) && !close(fd));
    if (argc > 1 && !strcmp(argv[1], "stress")) {
        struct stats warm = {0};
        for (int i = 0; i < 10000; ++i) {
            CHECK(!dlclose(plugin()));
            void *lazy = dlopen("/test/lazy-plugin.so", RTLD_LAZY);
            CHECK(lazy);
            int (*fresh)(void) = dlsym(lazy, "tick");
            CHECK(fresh && fresh() == 42 && !dlclose(lazy));
            check_cycle();
            spawn("child");
            if (i == 99) warm = snapshot();
            if (i % 1000 == 999) {
                struct stats now = snapshot();
                printf("cycles %d regions %u free %u cache %u\n", i+1, now.regions, now.free, now.cached);
                CHECK(now.regions == warm.regions);
                CHECK(now.allocations == warm.allocations);
                CHECK(now.free + now.cached + 32 >= warm.free + warm.cached);
            }
        }
        puts("dynamic stress PASS");
    }
    puts("dynamic userspace PASS");
    return 0;
}
