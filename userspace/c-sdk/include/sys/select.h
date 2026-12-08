#ifndef _SAEOS_SYS_SELECT_H
#define _SAEOS_SYS_SELECT_H

#include <signal.h>
#include <time.h>
#include <string.h>

#define FD_SETSIZE 1024
typedef struct { unsigned long __words[16]; } fd_set;
#define FD_ZERO(set) ((void)memset((set), 0, sizeof(fd_set)))
#define FD_SET(fd, set) ((void)((set)->__words[(fd) / 64] |= (1UL << ((fd) % 64))))
#define FD_CLR(fd, set) ((void)((set)->__words[(fd) / 64] &= ~(1UL << ((fd) % 64))))
#define FD_ISSET(fd, set) (!!((set)->__words[(fd) / 64] & (1UL << ((fd) % 64))))
int pselect(int, fd_set *restrict, fd_set *restrict, fd_set *restrict,
            const struct timespec *restrict, const sigset_t *restrict);

#endif
