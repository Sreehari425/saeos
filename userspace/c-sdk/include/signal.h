#ifndef _SAEOS_SIGNAL_H
#define _SAEOS_SIGNAL_H

#include <sys/types.h>

typedef int sig_atomic_t;
typedef unsigned long sigset_t;
typedef void (*__saeos_sighandler_t)(int);
#define SIG_DFL ((__saeos_sighandler_t)0)
#define SIG_IGN ((__saeos_sighandler_t)1)
#define SIG_ERR ((__saeos_sighandler_t)-1)
#define SIGHUP 1
#define SIGINT 2
#define SIGQUIT 3
#define SIGILL 4
#define SIGABRT 6
#define SIGFPE 8
#define SIGKILL 9
#define SIGUSR1 10
#define SIGSEGV 11
#define SIGPIPE 13
#define SIGTERM 15
#define SIGCHLD 17
#define SIGWINCH 28
#define SA_RESTART 0x10000000
#define SIG_BLOCK 0
#define SIG_UNBLOCK 1
#define SIG_SETMASK 2
struct sigaction {
    __saeos_sighandler_t sa_handler;
    sigset_t sa_mask;
    int sa_flags;
};
int sigaction(int, const struct sigaction *restrict, struct sigaction *restrict);
int sigprocmask(int, const sigset_t *restrict, sigset_t *restrict);
int sigemptyset(sigset_t *);
int sigfillset(sigset_t *);
int sigaddset(sigset_t *, int);
int sigdelset(sigset_t *, int);
int sigismember(const sigset_t *, int);
__saeos_sighandler_t signal(int, __saeos_sighandler_t);
int kill(pid_t, int);
char *strsignal(int);

#endif
