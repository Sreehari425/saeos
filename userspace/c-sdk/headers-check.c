#include <pthread.h>
#include <poll.h>
#include <sys/socket.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <arpa/inet.h>
#include <netdb.h>
#include <sys/ioctl.h>
#include <alloca.h>
#include <ar.h>
#include <assert.h>
#include <ctype.h>
#include <dirent.h>
#include <err.h>
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <locale.h>
#include <pwd.h>
#include <grp.h>
#include <saeos/abi.h>
#include <signal.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/select.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <sys/time.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <syslog.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

_Static_assert(sizeof(size_t) == 8 && sizeof(ssize_t) == 8, "x86-64 size ABI");
_Static_assert(sizeof(mode_t) == 4 && sizeof(pid_t) == 4, "x86-64 id/mode ABI");
_Static_assert(sizeof(struct stat) == 144 && offsetof(struct stat, st_mtim) == 88,
               "x86-64 stat ABI");
_Static_assert(sizeof(struct timespec) == 16 && offsetof(struct timespec, tv_nsec) == 8,
               "x86-64 timespec ABI");
_Static_assert(sizeof(struct timeval) == 16 && offsetof(struct timeval, tv_usec) == 8,
               "x86-64 timeval ABI");
_Static_assert(sizeof(struct tm) == 36, "x86-64 tm ABI");
_Static_assert(offsetof(struct dirent, d_name) == 19, "x86-64 dirent ABI");
_Static_assert(sizeof(struct sigaction) == 32 && offsetof(struct sigaction, sa_flags) == 24,
               "x86-64 sigaction ABI");
_Static_assert(sizeof(struct passwd) == 48 && offsetof(struct passwd, pw_uid) == 16,
               "x86-64 passwd ABI");
_Static_assert(sizeof(fd_set) == 128, "x86-64 fd_set ABI");
_Static_assert(ENOENT == 2 && EMFILE == 24 && ESPIPE == 29 && ENOTSUP == EOPNOTSUPP,
               "errno constants");
_Static_assert(O_CREAT == 0100 && O_CLOEXEC == 02000000 && F_SETFD == 2,
               "fcntl constants");
_Static_assert(SIGWINCH == 28 && SA_RESTART == 0x10000000 && WNOHANG == 1,
               "signal and wait constants");
_Static_assert(ABI_VERSION == 1 && FORMAT_BGRX8888 == 1 && FORMAT_RGBX8888 == 2,
               "display ABI constants");

_Static_assert(sizeof(struct sockaddr_in)==16, "IPv4 socket ABI");
_Static_assert(sizeof(struct pollfd)==8, "poll ABI");
_Static_assert(sizeof(struct group) == 32 && offsetof(struct group, gr_gid) == 16,
               "x86-64 group ABI");
_Static_assert(UTIME_NOW == ((1L << 30) - 1L) && UTIME_OMIT == ((1L << 30) - 2L),
               "utimensat constants");
_Static_assert(AT_EMPTY_PATH == 0x1000 && AT_SYMLINK_FOLLOW == 0x400,
               "at-flag constants");
_Static_assert(sizeof(struct termios) == 36 && NCCS == 19, "termios ABI");
_Static_assert(TIOCSWINSZ == 0x5414 && B38400 == 0000017 && VINTR == 0 && VERASE == 2
                   && VTIME == 5 && VMIN == 6,
               "termios and ioctl constants");
