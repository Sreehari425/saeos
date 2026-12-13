#include <dlfcn.h>
#include <stdlib.h>
#include <unistd.h>

#ifndef LOCAL
extern void record(int);
static _Thread_local int initialized = LAYER;
static _Thread_local int zero;

int precedence(void) { return -1; }
__attribute__((visibility("hidden"))) int private_symbol(void) { return LAYER; }
__attribute__((visibility("protected"))) int protected_value(void) { return LAYER; }
__attribute__((constructor)) static void init(void)
{
    if (!getenv("PRELOAD_TEST")) _exit(33); /* inspection must skip us */
    void *h = dlopen("/lib/plugin.so", RTLD_NOW);
    int (*first)(void) = dlsym(RTLD_DEFAULT, "precedence");
    if (!h || !dlsym(h, "tick") || dlclose(h) || !first || first() != 77) _exit(34);
    if (protected_value() != LAYER || dlsym(RTLD_DEFAULT, "private_symbol") || !dlerror()) _exit(41);
    record(LAYER);
}
__attribute__((destructor)) static void fini(void) { record(-LAYER); }
#endif

int tick(void)
{
    int (*next)(void) = dlsym(RTLD_NEXT, "tick");
    if (!next) _exit(35);
#ifdef LOCAL
    if (dlsym(RTLD_NEXT, "unrelated") || !dlerror()) _exit(36);
    return next() + 100;
#else
    if (initialized++ != LAYER + zero++) _exit(37);
    int n = next();
    if (n != 41 + zero && n / 10 != 41 + zero) _exit(38);
    return n * 10 + LAYER;
#endif
}
