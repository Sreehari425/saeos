#ifndef _SAEOS_SYS_TIME_H
#define _SAEOS_SYS_TIME_H

#include <time.h>

typedef long suseconds_t;
struct timeval { time_t tv_sec; suseconds_t tv_usec; };
int gettimeofday(struct timeval *restrict, void *restrict);

#endif
