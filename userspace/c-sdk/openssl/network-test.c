#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>
#include <time.h>

#define CHECK(x) do { if (!(x)) { printf("network failure line %d errno %d\n", __LINE__, errno); return 1; } } while (0)
static volatile sig_atomic_t signals;
static void interrupted(int signo) { (void)signo; signals++; }
static int signal_later(void) {
  int parent = getpid(), pid = fork();
  if (!pid) {
    struct timespec pause = {0, 150000000};
    nanosleep(&pause, NULL);
    _exit(kill(parent, SIGUSR1) ? 1 : 0);
  }
  return pid;
}
static int reaped(int pid) {
  int status;
  return pid > 0 && waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0;
}
static int exchange(int fd) {
  char reply[4];
  if (write(fd, "ping", 4) != 4) return 0;
  size_t got = 0;
  while (got < sizeof reply) {
    ssize_t n = read(fd, reply + got, sizeof reply - got);
    if (n <= 0) return 0;
    got += (size_t)n;
  }
  return !memcmp(reply, "ping", 4);
}
int main(int argc, char **argv) {
  CHECK(argc == 4);
  struct sockaddr_in addr = {0};
  addr.sin_family = AF_INET;
  CHECK(inet_pton(AF_INET, "10.0.2.2", &addr.sin_addr) == 1);
  addr.sin_port = htons((unsigned short)atoi(argv[1]));
  int fd = socket(AF_INET, SOCK_STREAM, 0);
  CHECK(fd >= 0 && connect(fd, (struct sockaddr *)&addr, sizeof addr) == 0);
  int alias = dup(fd);
  CHECK(alias >= 0);
  CHECK(fcntl(alias, F_SETFL, O_NONBLOCK) == 0 && (fcntl(fd, F_GETFL) & O_NONBLOCK));
  CHECK(fcntl(fd, F_SETFL, 0) == 0 && !(fcntl(alias, F_GETFL) & O_NONBLOCK));
  CHECK(close(fd) == 0);
  int pid = fork();
  CHECK(pid >= 0);
  if (!pid) {
    if (!exchange(alias) || fcntl(alias, F_SETFL, O_NONBLOCK)) _exit(1);
    close(alias);
    _exit(0);
  }
  CHECK(reaped(pid));
  CHECK(fcntl(alias, F_GETFL) & O_NONBLOCK);
  CHECK(fcntl(alias, F_SETFL, 0) == 0 && exchange(alias));
  struct sockaddr_in peer;
  socklen_t len = sizeof peer;
  CHECK(getpeername(alias, (struct sockaddr *)&peer, &len) == 0 && peer.sin_port == addr.sin_port);
  struct sigaction action = {0};
  action.sa_handler = interrupted;
  CHECK(sigemptyset(&action.sa_mask) == 0 && sigaction(SIGUSR1, &action, NULL) == 0);
  char byte;
  pid = signal_later();
  CHECK(pid > 0);
  CHECK(read(alias, &byte, 1) == -1 && errno == EINTR);
  CHECK(reaped(pid) && signals == 1 && exchange(alias));
  struct pollfd pollfd = {alias, POLLIN, 0};
  pid = signal_later();
  CHECK(pid > 0);
  CHECK(poll(&pollfd, 1, 10000) == -1 && errno == EINTR);
  CHECK(reaped(pid) && signals == 2 && exchange(alias));
  CHECK(close(alias) == 0);
  int listener = socket(AF_INET, SOCK_STREAM, 0);
  struct sockaddr_in local = {0};
  local.sin_family = AF_INET;
  CHECK(listener >= 0 && bind(listener, (struct sockaddr *)&local, sizeof local) == 0 && listen(listener, 1) == 0);
  pid = signal_later();
  CHECK(pid > 0);
  CHECK(accept(listener, NULL, NULL) == -1 && errno == EINTR);
  CHECK(reaped(pid) && signals == 3);
  CHECK(close(listener) == 0);
  // An unused host port produces an asynchronous reset. SO_ERROR is consumed
  // once; querying it must not erase the socket's terminal read/write error.
  fd = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
  addr.sin_port = htons((unsigned short)atoi(argv[2]));
  CHECK(fd >= 0 && connect(fd, (struct sockaddr *)&addr, sizeof addr) == -1 && errno == EINPROGRESS);
  pollfd = (struct pollfd){fd, POLLOUT, 0};
  CHECK(poll(&pollfd, 1, 10000) == 1);
  int error = 0;
  len = sizeof error;
  CHECK(getsockopt(fd, SOL_SOCKET, SO_ERROR, &error, &len) == 0 && error != 0);
  error = -1;
  CHECK(getsockopt(fd, SOL_SOCKET, SO_ERROR, &error, &len) == 0 && error == 0);
  CHECK(write(fd, "x", 1) == -1 && errno != EAGAIN);
  CHECK(getpeername(fd, (struct sockaddr *)&peer, &len) == -1 && errno == ENOTCONN);
  close(fd);
  // No host is present at this address: interrupt a pending blocking connect.
  fd = socket(AF_INET, SOCK_STREAM, 0);
  CHECK(fd >= 0 && inet_pton(AF_INET, "10.0.2.250", &addr.sin_addr) == 1);
  pid = signal_later();
  CHECK(pid > 0);
  CHECK(connect(fd, (struct sockaddr *)&addr, sizeof addr) == -1 && errno == EINTR);
  CHECK(reaped(pid) && signals == 4);
  close(fd);
  // Fill a peer that deliberately never reads until POLLOUT stays absent;
  // the next blocking write must be interrupted without closing the socket.
  fd = socket(AF_INET, SOCK_STREAM, 0);
  CHECK(fd >= 0 && inet_pton(AF_INET, "10.0.2.2", &addr.sin_addr) == 1);
  addr.sin_port = htons((unsigned short)atoi(argv[3]));
  CHECK(connect(fd, (struct sockaddr *)&addr, sizeof addr) == 0);
  CHECK(fcntl(fd, F_SETFL, O_NONBLOCK) == 0);
  static const char payload[16384] = {0};
  size_t sent = 0;
  int blocked = 0;
  while (sent < 32 * 1024 * 1024) {
    ssize_t n = write(fd, payload, sizeof payload);
    if (n > 0) { sent += (size_t)n; continue; }
    CHECK(n == -1 && errno == EAGAIN);
    pollfd = (struct pollfd){fd, POLLOUT, 0};
    int ready = poll(&pollfd, 1, 200);
    CHECK(ready >= 0);
    if (!ready) { blocked = 1; break; }
  }
  CHECK(blocked && fcntl(fd, F_SETFL, 0) == 0);
  pid = signal_later();
  CHECK(pid > 0);
  CHECK(write(fd, payload, 1) == -1 && errno == EINTR);
  CHECK(reaped(pid) && signals == 5);
  CHECK(getpeername(fd, (struct sockaddr *)&peer, &len) == 0);
  close(fd);
  puts("openssl: network failure paths PASS");
  return 0;
}
