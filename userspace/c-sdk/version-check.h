static void *version_thread(void *unused)
{
    (void)unused;
    for (int i = 0; i < 12; i++) {
        void *group = dlopen("/test/ver-client.so", RTLD_LAZY);
        CHECK(group);
        int *value = dlvsym(group, "counter", "TEST_1");
        CHECK(value && *value == 11);
        CHECK(!dlvsym(group, "counter", "BAD") && dlerror() && !dlerror());
        CHECK(!dlclose(group));
    }
    return NULL;
}

static void check_cycle(void)
{
    void *group = dlopen("/test/ver-client.so", RTLD_LAZY);
    CHECK(group);
    int (*test)(void) = dlsym(group, "check_versions");
    CHECK(test && test());
    CHECK(!dlclose(group));
}

static void version_checks(void)
{
    char *empty[] = {NULL};
    char *old[] = {"LD_LIBRARY_PATH=/v12", NULL};
    char *compat[] = {"LD_LIBRARY_PATH=/compat", NULL};
    loader((char *[]){"/v12/ld.so", "/v12/legacy", NULL}, old, 0);
    loader((char *[]){"/v12/ld.so", "/v12/legacy", NULL}, compat, 0);
    loader((char *[]){"/v12/legacy", NULL}, old, 0);
    loader((char *[]){"/v12/legacy", NULL}, compat, 0);
    loader((char *[]){"/v12/legacy", NULL}, empty, 0);
    loader((char *[]){"/v12/ld.so", "/v12/legacy", NULL}, empty, 127);
    loader((char *[]){"/test/copy", NULL}, (char *[]){"LD_DEBUG=versions,bindings", NULL}, 0);
    loader((char *[]){"/bin/ldd", "-v", "/test/copy", NULL}, empty, 0);
    loader((char *[]){"/lib/ld.so", "--list-versions", "/test/ver-client.so", NULL}, empty, 0);
    loader((char *[]){"/test/copy", NULL}, (char *[]){"LD_LIBRARY_PATH=/bad", NULL}, 127);
    loader((char *[]){"/lib/ld.so", "--list-versions", "/test/copy", NULL},
           (char *[]){"LD_LIBRARY_PATH=/bad", NULL}, 127);
    CHECK(dlvsym(RTLD_DEFAULT, "printf", "SAEOS_1.0") == dlsym(RTLD_DEFAULT, "printf"));
    CHECK(dlvsym(RTLD_DEFAULT, "dlvsym", "SAEOS_1.1"));
    CHECK(!dlvsym(RTLD_DEFAULT, "printf", "SAEOS_1.1") && dlerror());
    CHECK(!dlopen("/test/bad-version.so", RTLD_NOW) && dlerror());
    for (int i = 0; i < 2; i++) {
        void *h = dlopen(i ? "/test/sysv.so" : "/test/libversions.so", RTLD_NOW);
        CHECK(h);
        int (*one)(void) = dlvsym(h, "number", "TEST_1");
        int (*two)(void) = dlvsym(h, "number", "TEST_2");
        CHECK(one && two && one() == 1 && two() == 2 && dlsym(h, "number") == two);
        int *p = dlvsym(h, "datum", "TEST_1"), *q = dlvsym(h, "datum", "TEST_2");
        CHECK(p && q && *p == 17 && *q == 42);
        CHECK(!dlvsym(h, "number", "TEST_3") && dlerror());
        CHECK(!dlvsym(RTLD_DEFAULT, "number", "TEST_1") && dlerror());
        CHECK(!dlclose(h));
    }
    void *parent = dlopen("/test/parent.so", RTLD_NOW);
    CHECK(parent && dlvsym(parent, "number", "TEST_1") && !dlclose(parent));
    struct stats before = snapshot();
    CHECK(!dlopen("/test/strong.so", RTLD_LAZY));
    const char *reason = dlerror();
    CHECK(reason && strstr(reason, "TEST_9"));
    CHECK(before.allocations == snapshot().allocations && before.regions == snapshot().regions);
    void *weak = dlopen("/test/weak.so", RTLD_LAZY);
    CHECK(weak && !dlclose(weak));
    check_cycle();
    pthread_t threads[3];
    for (int i = 0; i < 3; i++)
        CHECK(!pthread_create(&threads[i], NULL, version_thread, NULL));
    void *h = dlopen("/test/ver-client.so", RTLD_LAZY);
    CHECK(h && dlopen("/test/ver-client.so", RTLD_NOW | RTLD_GLOBAL) == h);
    CHECK(dlvsym(RTLD_DEFAULT, "number", "TEST_1"));
    for (int i = 0; i < 3; i++)
        CHECK(!pthread_join(threads[i], NULL));
    CHECK(!dlclose(h) && !dlclose(h));
    CHECK(!dlvsym(RTLD_DEFAULT, "number", "TEST_2") && dlerror());
    puts("versioning and mixed ABI PASS");
}
