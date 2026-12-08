#include <fcntl.h>
#include <stdarg.h>

extern int __saeos_open(const char *, int, mode_t);
extern int __saeos_fcntl(int, int, int);

int open(const char *path, int flags, ...)
{
    mode_t mode = 0;
    if (flags & O_CREAT) {
        va_list args;
        va_start(args, flags);
        mode = va_arg(args, mode_t);
        va_end(args);
    }
    return __saeos_open(path, flags, mode);
}

int fcntl(int fd, int command, ...)
{
    int value = 0;
    if (command == F_SETFD || command == F_SETFL) {
        va_list args;
        va_start(args, command);
        value = va_arg(args, int);
        va_end(args);
    }
    return __saeos_fcntl(fd, command, value);
}
