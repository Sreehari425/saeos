#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static _Thread_local volatile unsigned tls_seed = 0x5ae0;
static _Thread_local volatile unsigned tls_zero;

static int starts_with(const char *path, const char *prefix)
{
    char buffer[32];
    size_t size = strlen(prefix);
    if (size > sizeof buffer)
        return 0;
    int fd = open(path, O_RDONLY);
    if (fd < 0)
        return 0;
    ssize_t count = read(fd, buffer, size);
    return close(fd) == 0 && count == (ssize_t)size && !memcmp(buffer, prefix, size);
}

int main(int argc, char **argv, char **envp)
{
    if (argc != 2 || strcmp(argv[1], "sdk") || !envp || !getenv("PATH"))
        return 1;
    if (tls_seed != 0x5ae0 || tls_zero)
        return 2;
    tls_zero = 12;

    char *buffer = calloc(1, 64);
    if (!buffer || ((uintptr_t)buffer & 15) || buffer[0])
        return 3;
    strcpy(buffer, "hello, C");
    int fd = open("/scratch", O_CREAT | O_RDWR, (mode_t)0600);
    if (fd < 0 || write(fd, buffer, 8) != 8 || close(fd))
        return 4;
    fd = open("/scratch", O_RDONLY);
    if (fd < 0 || read(fd, buffer + 8, 8) != 8 ||
        memcmp(buffer, buffer + 8, 8) || close(fd))
        return 5;
    free(buffer);

    errno = 0;
    if (open("/missing", O_RDONLY) != -1 || errno != ENOENT || tls_zero != 12)
        return 6;
    if (!starts_with("/usr/include/stdio.h", "#ifndef _SAEOS_STDIO_H") ||
        !starts_with("/usr/include/saeos/abi.h", "#ifndef SAEOS_ABI_H") ||
        !starts_with("/usr/lib/libc.a", "!<arch>\n") ||
        !starts_with("/usr/lib/crt1.o", "\177ELF") ||
        !starts_with("/usr/lib/saeos/user.ld", "/* Layout"))
        return 7;
    static const char pass[] = "saeos C SDK: PASS\n";
    return write(STDOUT_FILENO, pass, sizeof pass - 1) == sizeof pass - 1 ? 0 : 8;
}
