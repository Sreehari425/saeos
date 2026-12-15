#pragma once
#include <stdlib.h>
#include <string.h>

/* Sway path expansion for literal files and home-relative paths only. */
typedef struct { size_t we_wordc; char **we_wordv; } wordexp_t;
static inline void wordfree(wordexp_t *result) {
    if (result->we_wordv) free(result->we_wordv[0]);
    free(result->we_wordv);
    result->we_wordv = NULL;
    result->we_wordc = 0;
}
static inline int wordexp(const char *path, wordexp_t *result, int flags) {
    *result = (wordexp_t){0};
    const char *home = "";
    if (path[0] == '~' && path[1] == '/') {
        home = getenv("HOME");
        if (!home) return 1;
        path++;
    }
    if (flags || strpbrk(path, "$`*?[")) return 1;
    result->we_wordv = calloc(2, sizeof(char *));
    if (!result->we_wordv) return 1;
    char *file = malloc(strlen(home) + strlen(path) + 1);
    if (!file) { wordfree(result); return 1; }
    result->we_wordv[0] = strcat(strcpy(file, home), path);
    result->we_wordc = 1;
    return 0;
}
