/* Exercise the release's real devrandom seeding loop. Only this executable
 * wraps device reads; installed libraries and executables have no hooks. */
#include <errno.h>
#include <fcntl.h>
#include <openssl/crypto.h>
#include <openssl/err.h>
#include <openssl/rand.h>
#include <stdarg.h>
#include <stdio.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

int __real_open(const char *, int, ...);
ssize_t __real_read(int, void *, size_t);
int __real_close(int);
static unsigned char devices[256];
static unsigned reads, opened, closed, interrupted, short_reads;
static int mode;
int __wrap_open(const char *path, int flags, ...) {
  unsigned permission = 0;
  if (flags & O_CREAT) {
    va_list ap;
    va_start(ap, flags);
    permission = va_arg(ap, unsigned);
    va_end(ap);
  }
  int fd = __real_open(path, flags, permission);
  if (fd >= 0 && fd < 256 &&
      (!strcmp(path, "/dev/urandom") || !strcmp(path, "/dev/random"))) {
    devices[fd] = 1;
    opened++;
  }
  return fd;
}
ssize_t __wrap_read(int fd, void *buffer, size_t count) {
  if (fd >= 0 && fd < 256 && devices[fd]) {
    reads++;
    if (mode == 1 || mode == 2) {
      if (reads == 1 || (mode == 2 && reads % 4 == 0)) {
        struct timespec delay = {0, 100000000};
        nanosleep(&delay, NULL);
        interrupted++;
        errno = EINTR;
        return -1;
      }
      if (count > 3) { count = 3; short_reads++; }
    } else if (mode == 3) {
      errno = EIO;
      return -1;
    } else if (mode == 4) {
      return 0;
    } else if (mode == 5) {
      errno = EINTR;
      return -1;
    }
  }
  return __real_read(fd, buffer, count);
}
int __wrap_close(int fd) {
  if (fd >= 0 && fd < 256 && devices[fd]) {
    devices[fd] = 0;
    closed++;
  }
  return __real_close(fd);
}
int main(int argc, char **argv) {
  if (argc != 2) return 1;
  mode = argv[1][0] - '0';
  RAND_keep_random_devices_open(0);
  unsigned char output[64];
  int result = RAND_bytes(output, sizeof output);
  if (!reads || !opened) return 2;
  if (mode < 3) {
    if (result != 1 || !interrupted || (mode == 1 && interrupted != 1) || !short_reads) return 3;
  } else if (result == 1 || !ERR_peek_error()) {
    return 4;
  }
  OPENSSL_cleanup();
  if (opened != closed) return 5;
  puts("openssl: entropy read failure paths PASS");
  return 0;
}
