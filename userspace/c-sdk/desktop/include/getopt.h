#pragma once
#include <unistd.h>
#include <string.h>

struct option { const char *name; int has_arg; int *flag; int val; };
enum { no_argument, required_argument, optional_argument };

/* Sway and foot use non-permuting option parsing. */
static inline int getopt_long(int argc, char *const argv[], const char *flags,
                              const struct option *opts, int *index) {
    if (*flags == '+') ++flags;
    if (optind < 1) optind = 1;
    if (optind >= argc || strncmp(argv[optind], "--", 2) || !argv[optind][2])
        return getopt(argc, argv, flags);
    const char *arg = argv[optind++] + 2;
    char *value = strchr(arg, '=');
    size_t n = value ? (size_t)(value - arg) : strlen(arg);
    optarg = NULL;
    for (int i = 0; opts && opts[i].name; i++) {
        const struct option *opt = &opts[i];
        if (strlen(opt->name) != n || strncmp(opt->name, arg, n)) continue;
        if (value && opt->has_arg == no_argument) return '?';
        if (value) optarg = value + 1;
        else if (opt->has_arg == required_argument) {
            if (optind == argc) return *flags == ':' ? ':' : '?';
            optarg = argv[optind++];
        }
        if (index) *index = i;
        if (!opt->flag) return opt->val;
        *opt->flag = opt->val;
        return 0;
    }
    return '?';
}
