#include <stdlib.h>

long double strtold(const char *input, char **end) {
    return (long double)strtod(input, end);
}
