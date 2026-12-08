#include <errno.h>
#include <fcntl.h>
#include <saeos/abi.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

_Static_assert(sizeof(size_t) == 8 && sizeof(ssize_t) == 8, "x86-64 size ABI");
_Static_assert(sizeof(mode_t) == 4, "x86-64 mode ABI");
_Static_assert(sizeof(struct stat) == 144 && offsetof(struct stat, st_mtim) == 88,
               "x86-64 stat ABI");
_Static_assert(ENOENT == 2 && O_CREAT == 0100 && O_CLOEXEC == 02000000,
               "syscall constants");
_Static_assert(ABI_VERSION == 1 && FORMAT_BGRX8888 == 1 && FORMAT_RGBX8888 == 2,
               "display ABI constants");
