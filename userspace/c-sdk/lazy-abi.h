#include <stdarg.h>
struct triple { long x, y, z; };
typedef double pair_t __attribute__((vector_size(16)));
struct triple aggregate(long a, long b, long c, long d, long e, long f, long g, long h);
double mixed(int i, double a, const int *p, double b, pair_t v);
double variadic(int count, ...);
int race(int i);
int final_call(void);
