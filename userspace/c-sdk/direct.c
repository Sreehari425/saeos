#include <dlfcn.h>
#include <stdlib.h>
#include <string.h>

extern int tick(void);
static _Thread_local int value = 5;

__attribute__((constructor)) static void init(void)
{
    /* Inspection must never get here. */
    if (value++ != 5 || tick() != 42 || !getenv("RUN_DIRECT")) exit(23);
}

int main(int argc, char **argv)
{
    if (argc != 3 || strcmp(argv[0], getenv("RUN_DIRECT")) ||
        strcmp(argv[1], "--list") || strcmp(argv[2], "two words") || argv[3] ||
        strcmp(getenv("LD_LIBRARY_PATH"), "/missing") || value != 6)
        return 1;
    void *handle = dlopen("late.so", RTLD_NOW);
    if (!handle) return 2;
    int (*late)(void) = dlsym(handle, "tick");
    return !late || late() != 42 || dlclose(handle);
}
