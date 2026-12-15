#pragma once
#include <string.h>
static inline char *dirname(char *path) {
    if (!path || !*path) return ".";
    size_t n = strlen(path);
    while (n > 1 && path[n-1] == '/') --n;
    while (n && path[n-1] != '/') --n;
    if (!n) return ".";
    while (n > 1 && path[n-1] == '/') --n;
    path[n] = 0;
    return path;
}
