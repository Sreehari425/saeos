#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <sys/select.h>
#include <sys/wait.h>
#include <unistd.h>

static volatile sig_atomic_t exits;
static void child_exit(int signum)
{
    if (signum == SIGCHLD)
        ++exits;
}

int main(void)
{
    struct sigaction action = { .sa_handler = child_exit, .sa_flags = SA_RESTART };
    sigset_t blocked, empty, current;
    sigemptyset(&blocked);
    sigemptyset(&empty);
    sigaddset(&blocked, SIGCHLD);
    if (sigaction(SIGCHLD, &action, NULL) || sigprocmask(SIG_BLOCK, &blocked, NULL))
        return 1;

    int fds[2];
    if (pipe(fds) || fcntl(fds[0], F_SETFD, FD_CLOEXEC) ||
        fcntl(fds[0], F_GETFD) != FD_CLOEXEC)
        return 2;
    pid_t child = fork();
    if (child < 0)
        return 3;
    if (child == 0) {
        close(fds[0]);
        _exit(42);
    }
    close(fds[1]);
    char buffer;
    if (read(fds[0], &buffer, 1) != 0 || exits != 0)
        return 4;
    const struct timespec timeout = { .tv_sec = 2 };
    errno = 0;
    if (pselect(0, NULL, NULL, NULL, &timeout, &empty) != -1 || errno != EINTR || exits != 1)
        return 5;
    if (sigprocmask(SIG_SETMASK, NULL, &current) || !sigismember(&current, SIGCHLD))
        return 6;
    fd_set readable;
    FD_ZERO(&readable);
    FD_SET(fds[0], &readable);
    if (pselect(fds[0] + 1, &readable, NULL, NULL, &timeout, &empty) != 1 ||
        !FD_ISSET(fds[0], &readable))
        return 7;
    int status;
    if (waitpid(child, &status, WNOHANG) != child || !WIFEXITED(status) || WEXITSTATUS(status) != 42)
        return 8;
    errno = 0;
    if (waitpid(-1, &status, WNOHANG) != -1 || errno != ECHILD || close(fds[0]))
        return 9;

    if (sigprocmask(SIG_SETMASK, &empty, NULL) || pipe(fds))
        return 10;
    child = fork();
    if (child < 0)
        return 11;
    if (child == 0) {
        close(fds[0]);
        const struct timespec short_wait = { .tv_nsec = 100000000 };
        nanosleep(&short_wait, NULL);
        _exit(0);
    }
    pid_t writer = fork();
    if (writer < 0)
        return 12;
    if (writer == 0) {
        close(fds[0]);
        const struct timespec later = { .tv_nsec = 300000000 };
        nanosleep(&later, NULL);
        if (write(fds[1], "x", 1) != 1)
            _exit(1);
        _exit(0);
    }
    close(fds[1]);
    if (read(fds[0], &buffer, 1) != 1 || buffer != 'x' || exits < 2 ||
        waitpid(child, &status, 0) != child || waitpid(writer, &status, 0) != writer ||
        !WIFEXITED(status) || WEXITSTATUS(status))
        return 13;
    child = fork();
    if (child < 0)
        return 14;
    if (child == 0) {
        nanosleep(&timeout, NULL);
        _exit(1);
    }
    if (kill(child, SIGTERM) || waitpid(child, &status, 0) != child ||
        !WIFSIGNALED(status) || WTERMSIG(status) != SIGTERM)
        return 15;
    puts("saeos C process: PASS");
    return 0;
}
