/* End-to-end QEMU checks for the Wayland and desktop ABI through SAEOS_1.12. */
#define _GNU_SOURCE
#include <assert.h>
#include <locale.h>
#include <langinfo.h>
#include <uchar.h>
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/file.h>
#include <sys/ioctl.h>
#include <pthread.h>
#include <sys/mman.h>
#include <sys/signalfd.h>
#include <sys/socket.h>
#include <sys/timerfd.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static void test_memfd_and_shm(void) {
    int fd = memfd_create("wl_test", MFD_CLOEXEC);
    assert(fd >= 0);
    assert((fcntl(fd, F_GETFD) & FD_CLOEXEC) != 0);
    assert(ftruncate(fd, 8192) == 0);
    const char *msg = "hello-wayland-memfd";
    assert(write(fd, msg, strlen(msg)) == (ssize_t)strlen(msg));
    char *map = mmap(NULL, 8192, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    assert(map != MAP_FAILED);
    assert(memcmp(map, msg, strlen(msg)) == 0);
    map[0] = 'H';
    char out[32] = {0};
    assert(pread(fd, out, strlen(msg), 0) == (ssize_t)strlen(msg));
    assert(out[0] == 'H');
    assert(munmap(map, 8192) == 0);
    close(fd);
    printf("wayland-abi: memfd_create PASS\n");
}

static void test_socketpair_peercred_and_28fds(void) {
    int sv[2] = {-1, -1};
    assert(socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0, sv) == 0);
    struct ucred cred = {0};
    socklen_t len = sizeof(cred);
    assert(getsockopt(sv[0], SOL_SOCKET, SO_PEERCRED, &cred, &len) == 0);
    assert(len == sizeof(cred));
    assert(cred.pid == getpid());
    assert(cred.uid == geteuid());
    assert(cred.gid == getegid());

    int queued = 0;
    char buffer[4];
    assert(send(sv[0], "ab", 2, 0) == 2 && send(sv[0], "cd", 2, 0) == 2);
    assert(ioctl(sv[1], FIONREAD, &queued) == 0 && queued == 4);
    assert(recv(sv[1], buffer, 1, 0) == 1 && buffer[0] == 'a');
    assert(ioctl(sv[1], FIONREAD, &queued) == 0 && queued == 3);
    assert(recv(sv[1], buffer + 1, 1, 0) == 1);
    assert(recv(sv[1], buffer + 2, 2, 0) == 2 && !memcmp(buffer, "abcd", 4));
    assert(ioctl(sv[1], FIONREAD, &queued) == 0 && queued == 0);

    /* Batch 28 fds over SCM_RIGHTS (libwayland MAX_FDS_OUT = 28). */
    enum { NFDS = 28 };
    int send_fds[NFDS];
    for (int i = 0; i < NFDS; i++) {
        send_fds[i] = memfd_create("batch", MFD_CLOEXEC);
        assert(send_fds[i] >= 0);
        assert(ftruncate(send_fds[i], 4096) == 0);
        uint32_t tag = (uint32_t)(0x1000 + i);
        assert(write(send_fds[i], &tag, sizeof(tag)) == (ssize_t)sizeof(tag));
    }

    char byte = 'W';
    struct iovec iov = { .iov_base = &byte, .iov_len = 1 };
    union {
        char buf[CMSG_SPACE(sizeof(int) * NFDS)];
        struct cmsghdr align;
    } cbuf;
    memset(&cbuf, 0, sizeof(cbuf));
    struct msghdr msg = {0};
    msg.msg_iov = &iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cbuf.buf;
    msg.msg_controllen = sizeof(cbuf.buf);
    struct cmsghdr *cmsg = CMSG_FIRSTHDR(&msg);
    cmsg->cmsg_level = SOL_SOCKET;
    cmsg->cmsg_type = SCM_RIGHTS;
    cmsg->cmsg_len = CMSG_LEN(sizeof(int) * NFDS);
    memcpy(CMSG_DATA(cmsg), send_fds, sizeof(send_fds));
    assert(sendmsg(sv[0], &msg, MSG_NOSIGNAL) == 1);

    char rbyte = 0;
    struct iovec riov = { .iov_base = &rbyte, .iov_len = 1 };
    memset(&cbuf, 0, sizeof(cbuf));
    struct msghdr rmsg = {0};
    rmsg.msg_iov = &riov;
    rmsg.msg_iovlen = 1;
    rmsg.msg_control = cbuf.buf;
    rmsg.msg_controllen = sizeof(cbuf.buf);
    assert(recvmsg(sv[1], &rmsg, MSG_CMSG_CLOEXEC) == 1);
    assert(rbyte == 'W');
    assert((rmsg.msg_flags & MSG_CTRUNC) == 0);
    struct cmsghdr *rcmsg = CMSG_FIRSTHDR(&rmsg);
    assert(rcmsg && rcmsg->cmsg_level == SOL_SOCKET && rcmsg->cmsg_type == SCM_RIGHTS);
    int recv_fds[NFDS];
    memcpy(recv_fds, CMSG_DATA(rcmsg), sizeof(recv_fds));
    for (int i = 0; i < NFDS; i++) {
        assert((fcntl(recv_fds[i], F_GETFD) & FD_CLOEXEC) != 0);
        uint32_t tag = 0;
        assert(pread(recv_fds[i], &tag, sizeof(tag), 0) == (ssize_t)sizeof(tag));
        assert(tag == (uint32_t)(0x1000 + i));
        close(recv_fds[i]);
        close(send_fds[i]);
    }
    close(sv[0]);
    close(sv[1]);
    printf("wayland-abi: socketpair+peercred+28fd SCM_RIGHTS PASS\n");
}

static void test_epoll_timerfd_eventfd_signalfd(void) {
    int ep = epoll_create1(EPOLL_CLOEXEC);
    assert(ep >= 0);

    int efd = eventfd(0, EFD_CLOEXEC | EFD_NONBLOCK);
    assert(efd >= 0);
    struct epoll_event ev = { .events = EPOLLIN, .data.u64 = 101 };
    assert(epoll_ctl(ep, EPOLL_CTL_ADD, efd, &ev) == 0);

    struct epoll_event out[4];
    assert(epoll_wait(ep, out, 4, 0) == 0);
    assert(eventfd_write(efd, 7) == 0);
    assert(epoll_wait(ep, out, 4, 0) == 1);
    assert(out[0].data.u64 == 101 && (out[0].events & EPOLLIN));
    eventfd_t val = 0;
    assert(eventfd_read(efd, &val) == 0 && val == 7);

    /* timerfd fires inside epoll_wait */
    int tfd = timerfd_create(CLOCK_MONOTONIC, TFD_CLOEXEC | TFD_NONBLOCK);
    assert(tfd >= 0);
    ev.events = EPOLLIN;
    ev.data.u64 = 202;
    assert(epoll_ctl(ep, EPOLL_CTL_ADD, tfd, &ev) == 0);
    struct itimerspec its = {
        .it_interval = {0, 0},
        .it_value = {0, 20 * 1000 * 1000}, /* 20 ms */
    };
    assert(timerfd_settime(tfd, 0, &its, NULL) == 0);
    int n = epoll_wait(ep, out, 4, 500);
    assert(n == 1 && out[0].data.u64 == 202 && (out[0].events & EPOLLIN));
    uint64_t ticks = 0;
    assert(read(tfd, &ticks, sizeof(ticks)) == 8 && ticks >= 1);

    /* signalfd catches blocked SIGUSR1 via epoll_wait */
    sigset_t mask;
    sigemptyset(&mask);
    sigaddset(&mask, SIGUSR1);
    assert(sigprocmask(SIG_BLOCK, &mask, NULL) == 0);
    int sfd = signalfd(-1, &mask, SFD_CLOEXEC | SFD_NONBLOCK);
    assert(sfd >= 0);
    ev.events = EPOLLIN;
    ev.data.u64 = 303;
    assert(epoll_ctl(ep, EPOLL_CTL_ADD, sfd, &ev) == 0);
    assert(kill(getpid(), SIGUSR1) == 0);
    n = epoll_wait(ep, out, 4, 100);
    assert(n == 1 && out[0].data.u64 == 303 && (out[0].events & EPOLLIN));
    struct signalfd_siginfo sinfo = {0};
    assert(read(sfd, &sinfo, sizeof(sinfo)) == (ssize_t)sizeof(sinfo));
    assert(sinfo.ssi_signo == SIGUSR1);

    close(sfd);
    close(tfd);
    close(efd);
    close(ep);
    printf("wayland-abi: epoll+timerfd+eventfd+signalfd PASS\n");
}

static void test_misc_posix(void) {
    /* F_DUPFD_CLOEXEC */
    int fd1 = memfd_create("dup", 0);
    assert(fd1 >= 0);
    int fd2 = fcntl(fd1, F_DUPFD_CLOEXEC, 20);
    assert(fd2 >= 20);
    assert((fcntl(fd2, F_GETFD) & FD_CLOEXEC) != 0);
    close(fd2);
    close(fd1);

    /* flock */
    int l1 = open("/tmp/wl-lock-test", O_CREAT | O_RDWR | O_CLOEXEC, 0600);
    int l2 = open("/tmp/wl-lock-test", O_RDWR | O_CLOEXEC, 0600);
    assert(l1 >= 0 && l2 >= 0);
    assert(flock(l1, LOCK_EX | LOCK_NB) == 0);
    assert(flock(l2, LOCK_EX | LOCK_NB) == -1 && errno == EAGAIN);
    assert(flock(l1, LOCK_UN) == 0);
    assert(flock(l2, LOCK_EX | LOCK_NB) == 0);
    close(l1);
    close(l2);
    unlink("/tmp/wl-lock-test");

    /* readv / writev + clock_getres */
    int p[2];
    assert(pipe(p) == 0);
    char a[] = "way", b[] = "land";
    struct iovec wv[2] = { { a, 3 }, { b, 4 } };
    assert(writev(p[1], wv, 2) == 7);
    char r1[4] = {0}, r2[4] = {0};
    struct iovec rv[2] = { { r1, 3 }, { r2, 4 } };
    assert(readv(p[0], rv, 2) == 7);
    assert(strcmp(r1, "way") == 0 && strcmp(r2, "land") == 0);
    close(p[0]);
    close(p[1]);

    struct timespec res = {0};
    assert(clock_getres(CLOCK_MONOTONIC, &res) == 0);
    assert(res.tv_sec == 0 && res.tv_nsec > 0);
    printf("wayland-abi: fcntl+flock+readv/writev+clock_getres PASS\n");
}

int main(void) {
    if (getpid() == 1) {
        pid_t child = fork();
        assert(child >= 0);
        if (child > 0) {
            int status = 0;
            assert(waitpid(child, &status, 0) == child);
            return (WIFEXITED(status) && WEXITSTATUS(status) == 0) ? 0 : 1;
        }
    }
    assert(setlocale(LC_CTYPE, "C.UTF-8") != NULL);
    assert(!strcmp(nl_langinfo(CODESET), "UTF-8") && MB_CUR_MAX == 4);
    mbstate_t state = {0};
    char32_t ch;
    assert(mbrtoc32(&ch, "\xe2", 1, &state) == (size_t)-2);
    assert(mbrtoc32(&ch, "\x82\xac", 2, &state) == 2 && ch == 0x20ac);
    char encoded[4];
    assert(c32rtomb(encoded, ch, &state) == 3 && !memcmp(encoded, "\xe2\x82\xac", 3));
    assert(mbrtoc32(&ch, "\xed\xa0\x80", 3, &state) == (size_t)-1 && errno == EILSEQ);
    assert(mbrtoc32(&ch, "\xf4\x90", 2, &state) == (size_t)-1 && errno == EILSEQ);
    assert(wcwidth(0x0301) == 0 && wcwidth(0x4e00) == 2);
    assert(setlocale(LC_CTYPE, "C") && MB_CUR_MAX == 1);
    int master = posix_openpt(O_RDWR | O_NOCTTY | O_CLOEXEC);
    assert(master >= 0 && grantpt(master) == 0);
    char name[32];
    assert(ptsname_r(master, name, 2) == ERANGE);
    assert(ptsname_r(master, name, sizeof(name)) == 0);
    assert(!strncmp(name, "/dev/pts/", 9) && !strcmp(ptsname(master), name));
    assert(open(name, O_RDWR) < 0);
    assert(unlockpt(master) == 0);
    int slave = open(name, O_RDWR);
    assert(slave >= 0 && grantpt(slave) == -1);
    assert(ptsname(slave) == NULL);
    close(slave);
    close(master);
    assert(grantpt(master) < 0 && errno == EBADF);
    pthread_rwlock_t rw;
    assert(pthread_rwlock_init(&rw, NULL) == 0);
    assert(pthread_rwlock_tryrdlock(&rw) == 0);
    assert(pthread_rwlock_trywrlock(&rw) == EBUSY);
    assert(pthread_rwlock_unlock(&rw) == 0);
    assert(pthread_rwlock_trywrlock(&rw) == 0);
    assert(pthread_rwlock_tryrdlock(&rw) == EBUSY);
    assert(pthread_rwlock_unlock(&rw) == 0);
    assert(pthread_rwlock_destroy(&rw) == 0);
    pthread_condattr_t attr;
    pthread_cond_t cond;
    assert(pthread_condattr_init(&attr) == 0);
    assert(pthread_condattr_setclock(&attr, -1) == EINVAL);
    assert(pthread_condattr_setclock(&attr, CLOCK_MONOTONIC) == 0);
    assert(pthread_cond_init(&cond, &attr) == 0);
    assert(pthread_condattr_destroy(&attr) == 0);
    assert(pthread_cond_destroy(&cond) == 0);
    test_memfd_and_shm();
    test_socketpair_peercred_and_28fds();
    test_epoll_timerfd_eventfd_signalfd();
    test_misc_posix();
    printf("wayland abi test PASS\n");
    return 0;
}
