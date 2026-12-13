#ifdef UNRELATED
int unrelated(void) { return 1; }
#endif
#ifdef UNRESOLVED
extern void missing(void);
void broken(void) { missing(); }
#endif
extern void *__dso_handle;
extern int __cxa_thread_atexit(void (*)(void *), void *, void *);

void key_cleanup(void *value) { *(int *)value = 17; }
static void on_exit(void *value) { *(int *)value = 42; }
int register_cleanup(int *value)
{
    return __cxa_thread_atexit(on_exit, value, __dso_handle);
}

extern int optional(void) __attribute__((weak));
static _Thread_local int counter = 41;
static int ready;
__attribute__((constructor)) static void start(void) { ready = optional ? optional() : 1; }
int tick(void) { return ready ? ++counter : -1; }
