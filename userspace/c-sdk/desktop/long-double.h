#pragma once
#include <strings.h>
#ifndef SSIZE_MAX
#define SSIZE_MAX __LONG_MAX__
#endif
/* Keep gnulib's long-double printf path in extended precision on x86_64. */
static inline long double frexpl(long double x, int *exp) {
    *exp = 0;
    if (!__builtin_isfinite(x) || x == 0) return x;
    long double mantissa, power;
    __asm__("fxtract" : "=t"(mantissa), "=u"(power) : "0"(x));
    *exp = (int)power + 1;
    return mantissa * 0.5L;
}
static inline long double ldexpl(long double x, int exp) {
    long double value;
    __asm__("fscale" : "=t"(value) : "0"(x), "u"((long double)exp));
    return value;
}
