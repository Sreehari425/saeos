#include <fenv.h>
#include <fcntl.h>
#include <setjmp.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

static int initialized;
struct Lifetime {
    Lifetime() { initialized = getenv("PATH") != nullptr; }
    ~Lifetime() { if (initialized == 2) puts("saeos C++ destructor: PASS"); }
};
static Lifetime lifetime;

int main()
{
    if (initialized != 1)
        return 1;

    jmp_buf resume;
    int jumped = setjmp(resume);
    if (jumped == 0)
        longjmp(resume, 17);
    if (jumped != 17)
        return 2;

    char text[64];
    double number;
    if (snprintf(text, sizeof text, "%a %.4g", 0.5, 0.125) != 12 ||
        sscanf(text, "%la", &number) != 1 || number != 0.5)
        return 3;

    void *block = aligned_alloc(64, 128);
    if (!block || reinterpret_cast<unsigned long>(block) % 64)
        return 4;
    memset(block, 23, 128);
    void *moved = realloc(block, 160);
    if (!moved || static_cast<unsigned char *>(moved)[127] != 23)
        return 4;
    free(moved);

    if (fesetround(FE_UPWARD) != 0 || fegetround() != FE_UPWARD ||
        fesetround(FE_TONEAREST) != 0)
        return 5;
    if (feraiseexcept(FE_INEXACT) != 0 || fetestexcept(FE_INEXACT) != FE_INEXACT ||
        feclearexcept(FE_ALL_EXCEPT) != 0 || fetestexcept(FE_ALL_EXCEPT) != 0)
        return 5;

    int fd = open("/tmp/native-sdk", O_CREAT | O_EXCL | O_RDWR, 0600u);
    char byte;
    if (fd < 0 || write(fd, "abc", 3) != 3 || fchmod(fd, 0700) ||
        pread(fd, &byte, 1, 1) != 1 || byte != 'b' ||
        pwrite(fd, "D", 1, 1) != 1 || lseek(fd, 0, SEEK_CUR) != 3 ||
        pread(fd, &byte, 1, 1) != 1 || byte != 'D' || close(fd))
        return 6;

    struct timespec delay = {0, 150000000};
    clock_t start = clock();
    if (start < 0 || nanosleep(&delay, nullptr) || clock() - start > CLOCKS_PER_SEC / 10)
        return 7;
    clock_t active = clock();
    while (clock() - active < CLOCKS_PER_SEC / 100) {}
    if (clock() - active < CLOCKS_PER_SEC / 100)
        return 7;
    initialized = 2;
    return 0;
}
