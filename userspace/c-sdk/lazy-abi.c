#include "lazy-abi.h"
struct triple aggregate(long a, long b, long c, long d, long e, long f, long g, long h)
{
    return (struct triple){a + 10*b + 100*c, d + 10*e + 100*f, g + 10*h};
}
double mixed(int i, double a, const int *p, double b, pair_t v)
{
    return i + a + *p + b + v[0] + v[1];
}
double variadic(int count, ...)
{
    va_list args;
    va_start(args, count);
    double total = 0;
    for (int i = 0; i < count; ++i) total += va_arg(args, double);
    va_end(args);
    return total;
}
int race(int i) { return i + 42; }
int final_call(void) { return 81; }
