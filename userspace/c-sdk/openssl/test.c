#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netdb.h>
#include <openssl/err.h>
#include <openssl/evp.h>
#include <openssl/rand.h>
#include <openssl/ssl.h>
#include <poll.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t cond = PTHREAD_COND_INITIALIZER;
static pthread_once_t once = PTHREAD_ONCE_INIT;
static pthread_rwlock_t rw = PTHREAD_RWLOCK_INITIALIZER;
static pthread_key_t key;
static unsigned ready, go, count, destroyed;
static _Atomic unsigned initialized;
static int errors;
static pthread_key_t repeat_key;
static unsigned repeated;
static void repeat_destructor(void *value) {
  repeated++;
  pthread_setspecific(repeat_key, value);
}
static void *repeat_worker(void *arg) {
  pthread_setspecific(repeat_key, arg);
  return arg;
}
static const unsigned char digest[32] = {
    0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40,
    0xde, 0x5d, 0xae, 0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17,
    0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61, 0xf2, 0x00, 0x15, 0xad};
static void initialize(void) { initialized++; }
static void destructor(void *p) {
  pthread_mutex_lock(&lock);
  destroyed++;
  pthread_mutex_unlock(&lock);
  if (p == (void *)1)
    pthread_setspecific(key, (void *)2);
}
static void *worker(void *arg) {
  pthread_once(&once, initialize);
  pthread_setspecific(key, (void *)1);
  errno = (int)(size_t)arg;
  pthread_mutex_lock(&lock);
  ready++;
  pthread_cond_broadcast(&cond);
  while (!go)
    pthread_cond_wait(&cond, &lock);
  pthread_mutex_unlock(&lock);
  int bad = errno != (int)(size_t)arg || pthread_getspecific(key) != (void *)1;
  for (int i = 0; i < 32; i++) {
    unsigned char hash[32], random[32];
    unsigned len = 0;
    if (!EVP_Digest("abc", 3, hash, &len, EVP_sha256(), NULL) || len != 32 ||
        memcmp(hash, digest, 32) || RAND_bytes(random, 32) != 1)
      bad = 1;
    pthread_rwlock_rdlock(&rw);
    pthread_rwlock_unlock(&rw);
    pthread_rwlock_wrlock(&rw);
    count++;
    pthread_rwlock_unlock(&rw);
  }
  pthread_mutex_lock(&lock);
  errors += bad;
  pthread_mutex_unlock(&lock);
  return arg;
}
static void *exit_worker(void *arg) {
  pthread_setspecific(key, (void *)1);
  pthread_exit(arg);
}
struct network_args {
  SSL_CTX *ctx;
  struct addrinfo *address;
  int reason;
};
static void *network_worker(void *pointer) {
  struct network_args *arg = pointer;
  int bad = 0;
  int fd = socket(AF_INET, SOCK_STREAM, 0);
  SSL *ssl = SSL_new(arg->ctx);
  if (fd < 0 || !ssl ||
      connect(fd, arg->address->ai_addr, arg->address->ai_addrlen) ||
      !SSL_set_fd(ssl, fd) || !SSL_set1_host(ssl, "saeos.test") ||
      !SSL_set_tlsext_host_name(ssl, "saeos.test") || SSL_connect(ssl) != 1)
    bad = 1;
  SSL_free(ssl);
  if (fd >= 0)
    close(fd);
  ERR_clear_error();
  ERR_raise(ERR_LIB_USER, arg->reason);
  if (ERR_GET_REASON(ERR_peek_error()) != arg->reason)
    bad = 1;
  ERR_clear_error();
  return (void *)(size_t)bad;
}
static int child(char *const argv[], int wanted) {
  int pid = fork();
  if (pid < 0)
    return 0;
  int capture = !strcmp(argv[0], "/bin/curl") && wanted == 0;
  if (!pid) {
    if (!strcmp(argv[0], "/bin/openssl") && argv[1] &&
        !strcmp(argv[1], "s_client")) {
      int input = open("/test/request", O_RDONLY),
          output =
              open("/test/client-output", O_CREAT | O_TRUNC | O_WRONLY, 0600);
      if (input < 0 || output < 0 || dup2(input, 0) < 0 || dup2(output, 1) < 0)
        _exit(126);
      close(input);
      close(output);
    }
    if (capture) {
      int fd = open("/test/download", O_CREAT | O_TRUNC | O_WRONLY, 0600);
      if (fd < 0 || dup2(fd, 1) < 0)
        _exit(126);
      close(fd);
    }
    execv(argv[0], argv);
    _exit(127);
  }
  int status;
  if (waitpid(pid, &status, 0) != pid || !WIFEXITED(status) ||
      WEXITSTATUS(status) != wanted)
    return 0;
  if (capture) {
    const char expected[] = "SAEOS verified HTTPS fixture.\n";
    size_t total = 0;
    unsigned char buffer[4096];
    int fd = open("/test/download", O_RDONLY);
    if (fd < 0)
      return 0;
    ssize_t n;
    while ((n = read(fd, buffer, sizeof buffer)) > 0) {
      for (ssize_t i = 0; i < n; i++)
        if (buffer[i] !=
            (unsigned char)expected[(total + i) % (sizeof expected - 1)]) {
          close(fd);
          return 0;
        }
      total += (size_t)n;
    }
    close(fd);
    if (n < 0 || total != 1024 * (sizeof expected - 1))
      return 0;
  }
  return 1;
}
int main(int argc, char **argv) {
  if (argc > 1 && !strcmp(argv[1], "no-rng")) {
    unsigned char b[16];
    if (RAND_bytes(b, sizeof b) == 1)
      return 1;
    puts("openssl: unavailable entropy PASS");
    return 0;
  }
  unsigned char keybytes[16] = {0}, iv[12] = {0}, plain[16] = {0}, cipher[32],
                tag[16];
  int n = 0, last = 0;
  static const unsigned char expected_cipher[16] = {
      0x03, 0x88, 0xda, 0xce, 0x60, 0xb6, 0xa3, 0x92,
      0xf3, 0x28, 0xc2, 0xb9, 0x71, 0xb2, 0xfe, 0x78};
  static const unsigned char expected_tag[16] = {
      0xab, 0x6e, 0x47, 0xd4, 0x2c, 0xec, 0x13, 0xbd,
      0xf5, 0x3a, 0x67, 0xb2, 0x12, 0x57, 0xbd, 0xdf};
  EVP_CIPHER_CTX *ctx = EVP_CIPHER_CTX_new();
  if (!ctx || !EVP_EncryptInit_ex(ctx, EVP_aes_128_gcm(), NULL, keybytes, iv) ||
      !EVP_EncryptUpdate(ctx, cipher, &n, plain, 16) ||
      !EVP_EncryptFinal_ex(ctx, cipher + n, &last) ||
      !EVP_CIPHER_CTX_ctrl(ctx, EVP_CTRL_AEAD_GET_TAG, 16, tag) || n != 16 ||
      memcmp(cipher, expected_cipher, 16) || memcmp(tag, expected_tag, 16))
    return 13;
  EVP_CIPHER_CTX_free(ctx);
  if (argc > 1 && !strcmp(argv[1], "server")) {
    char *server[] = {"/bin/openssl",
                      "s_server",
                      "-accept",
                      "4040",
                      "-cert",
                      "/test/server.pem",
                      "-key",
                      "/test/server.key",
                      "-naccept",
                      "1",
                      "-www",
                      "-quiet",
                      NULL};
    puts("openssl: starting guest server");
    fflush(stdout);
    if (!child(server, 0))
      return 25;
    struct timespec pause = {0, 200000000};
    nanosleep(&pause, NULL);
    puts("openssl: guest server PASS");
    return 0;
  }
  if (argc > 2 && !strcmp(argv[1], "no-clock")) {
    char url[128];
    snprintf(url, sizeof url, "https://10.0.2.2:%s/body", argv[2]);
    char *curl[] = {"/bin/curl", "--cacert", "/test/ca.pem", url, NULL};
    if (!child(curl, 1))
      return 33;
    puts("openssl: unavailable wall clock PASS");
    return 0;
  }
  pthread_mutexattr_t attr;
  pthread_mutex_t special;
  if (pthread_mutexattr_init(&attr) ||
      pthread_mutexattr_settype(&attr, PTHREAD_MUTEX_RECURSIVE) ||
      pthread_mutex_init(&special, &attr) || pthread_mutex_lock(&special) ||
      pthread_mutex_lock(&special) || pthread_mutex_unlock(&special) ||
      pthread_mutex_unlock(&special) || pthread_mutex_destroy(&special))
    return 35;
  if (pthread_mutexattr_settype(&attr, PTHREAD_MUTEX_ERRORCHECK) ||
      pthread_mutex_init(&special, &attr) || pthread_mutex_lock(&special) ||
      pthread_mutex_lock(&special) != EDEADLK ||
      pthread_mutex_trylock(&special) != EBUSY ||
      pthread_mutex_destroy(&special) != EBUSY ||
      pthread_mutex_unlock(&special) || pthread_mutex_destroy(&special) ||
      pthread_mutexattr_destroy(&attr))
    return 36;
  for (int i = 0; i < 512; i++) {
    pthread_key_t k;
    if (pthread_key_create(&k, NULL) || pthread_setspecific(k, (void *)1) ||
        pthread_key_delete(k) || pthread_getspecific(k))
      return 37;
  }
  pthread_key_t quota[128], extra;
  unsigned keys = 0;
  int quota_result = 0;
  while (keys < 128 && !(quota_result = pthread_key_create(&quota[keys], NULL))) keys++;
  if (keys == 128) quota_result = pthread_key_create(&extra, NULL);
  if (keys < 100 || quota_result != EAGAIN) return 44;
  for (unsigned i = 0; i < keys; i++)
    if (pthread_key_delete(quota[i])) return 45;
  if (pthread_setspecific(quota[0], (void *)1) != EINVAL) return 46;
  pthread_t repeating;
  if (pthread_key_create(&repeat_key, repeat_destructor) ||
      pthread_create(&repeating, NULL, repeat_worker, (void *)1) ||
      pthread_join(repeating, NULL) || repeated != 4 ||
      pthread_key_delete(repeat_key)) return 47;
  struct tm normalized = {0};
  normalized.tm_year = 69; normalized.tm_mon = 12; normalized.tm_mday = 1;
  if (timegm(&normalized) != 0 || normalized.tm_year != 70 || normalized.tm_mon != 0) return 48;
  normalized.tm_year = 70; normalized.tm_mon = -1; normalized.tm_mday = 31;
  normalized.tm_hour = 23; normalized.tm_min = 59; normalized.tm_sec = 59;
  if (timegm(&normalized) != -1 || normalized.tm_wday != 3) return 49;
  pthread_t threads[8];
  if (pthread_key_create(&key, destructor))
    return 2;
  for (size_t i = 0; i < 8; i++)
    if (pthread_create(&threads[i], NULL, worker, (void *)(i + 10)))
      return 3;
  pthread_mutex_lock(&lock);
  while (ready != 8)
    pthread_cond_wait(&cond, &lock);
  go = 1;
  pthread_cond_broadcast(&cond);
  pthread_mutex_unlock(&lock);
  for (size_t i = 0; i < 8; i++) {
    void *r = NULL;
    if (pthread_join(threads[i], &r) || r != (void *)(i + 10))
      return 4;
  }
  if (errors || initialized != 1 || count != 256 || destroyed != 16)
    return 5;
  pthread_t exiting;
  void *exit_result = NULL;
  if (pthread_create(&exiting, NULL, exit_worker, (void *)77) ||
      pthread_join(exiting, &exit_result) || exit_result != (void *)77 ||
      destroyed != 18)
    return 24;
  pthread_key_delete(key);
  pthread_mutex_lock(&lock);
  struct timespec end;
  clock_gettime(CLOCK_REALTIME, &end);
  end.tv_nsec += 50000000;
  if (end.tv_nsec >= 1000000000) { end.tv_nsec -= 1000000000; end.tv_sec++; }
  // A future timeout exercises the futex timeout and must relock the mutex.
  struct timespec start;
  clock_gettime(CLOCK_MONOTONIC, &start);
  if (pthread_cond_timedwait(&cond, &lock, &end) != ETIMEDOUT)
    return 6;
  struct timespec finished;
  clock_gettime(CLOCK_MONOTONIC, &finished);
  if ((finished.tv_sec - start.tv_sec) * 1000000000LL + finished.tv_nsec - start.tv_nsec < 40000000)
    return 41;
  if (pthread_mutex_trylock(&lock) != EBUSY) return 42;
  pthread_mutex_unlock(&lock);
  pthread_cond_destroy(&cond);
  pthread_mutex_destroy(&lock);
  pthread_rwlock_destroy(&rw);
  puts("openssl: pthread and concurrent crypto PASS");
  const char *upstream[] = {"sha_test", "aesgcmtest", "errtest", "x509_time_test"};
  for (unsigned i = 0; i < sizeof upstream / sizeof *upstream; i++) {
    char path[80];
    snprintf(path, sizeof path, "/test/%s", upstream[i]);
    char *test[] = {path, NULL};
    if (!child(test, 0)) return 39;
  }
  char *upstream_threads[] = {"/test/threadstest", "-config", "/test/threads/default.cnf", "/test/threads", NULL};
  if (!child(upstream_threads, 0)) return 43;
  puts("openssl: upstream tests PASS");
  char *allocation_test[] = {"/test/allocation-test", NULL};
  if (!child(allocation_test, 0)) return 50;
  for (int mode = 1; mode <= 5; mode++) {
    char arg[] = {(char)('0' + mode), 0};
    char *test[] = {"/test/entropy-test", arg, NULL};
    if (!child(test, 0)) return 40;
  }
  char *version[] = {"/bin/openssl", "version", NULL};
  if (!child(version, 0))
    return 7;
  char *dgst[] = {"/bin/openssl", "dgst", "-sha256", "/test/message", NULL};
  if (!child(dgst, 0))
    return 8;
  char *verify[] = {"/bin/openssl", "verify",           "-CAfile",
                    "/test/ca.pem", "/test/server.pem", NULL};
  if (!child(verify, 0))
    return 9;
  char *sign[] = {"/bin/openssl",
                  "dgst",
                  "-sha256",
                  "-sign",
                  "/test/server.key",
                  "-out",
                  "/test/signature",
                  "/test/message",
                  NULL};
  if (!child(sign, 0))
    return 14;
  char *check[] = {"/bin/openssl",
                   "dgst",
                   "-sha256",
                   "-verify",
                   "/test/server.pub",
                   "-signature",
                   "/test/signature",
                   "/test/message",
                   NULL};
  if (!child(check, 0))
    return 15;
  if (argc > 1) {
    struct addrinfo *address = NULL;
    struct addrinfo hints = {0};
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_STREAM;
    if (getaddrinfo("10.0.2.2", argv[1], &hints, &address))
      return 16;
    SSL_CTX *tls = SSL_CTX_new(TLS_client_method());
    if (!tls || !SSL_CTX_load_verify_file(tls, "/test/ca.pem"))
      return 17;
    SSL_CTX_set_verify(tls, SSL_VERIFY_PEER, NULL);
    for (int wrong = 0; wrong < 2; wrong++) {
      int fd = socket(AF_INET, SOCK_STREAM | (wrong ? SOCK_NONBLOCK : 0), 0);
      if (fd < 0)
        return 18;
      int connected = connect(fd, address->ai_addr, address->ai_addrlen);
      if (wrong) {
        if (connected != -1 || errno != EINPROGRESS)
          return 26;
        struct pollfd waitfd = {fd, POLLOUT, 0};
        if (poll(&waitfd, 1, 10000) != 1)
          return 27;
        int error = -1;
        socklen_t length = sizeof error;
        if (getsockopt(fd, SOL_SOCKET, SO_ERROR, &error, &length) || error ||
            fcntl(fd, F_SETFL, 0))
          return 28;
      } else if (connected)
        return 18;
      struct sockaddr_in peer;
      socklen_t peerlen = sizeof peer;
      if (getpeername(fd, (struct sockaddr *)&peer, &peerlen) ||
          peerlen != 16 ||
          peer.sin_port != ((struct sockaddr_in *)address->ai_addr)->sin_port)
        return 29;
      SSL *ssl = SSL_new(tls);
      if (!ssl || !SSL_set_fd(ssl, fd) ||
          !SSL_set_tlsext_host_name(ssl, "saeos.test") ||
          !SSL_set1_host(ssl, wrong ? "wrong.test" : "saeos.test"))
        return 19;
      int result = SSL_connect(ssl);
      if ((wrong && result == 1) || (!wrong && result != 1))
        return 20;
      if (wrong && SSL_get_verify_result(ssl) != X509_V_ERR_HOSTNAME_MISMATCH)
        return 21;
      SSL_free(ssl);
      close(fd);
    }
    ERR_clear_error();
    struct network_args netargs[8];
    for (int i = 0; i < 8; i++) {
      netargs[i] = (struct network_args){tls, address, i + 1};
      if (pthread_create(&threads[i], NULL, network_worker, &netargs[i]))
        return 30;
    }
    for (int i = 0; i < 8; i++) {
      void *result = NULL;
      if (pthread_join(threads[i], &result) || result)
        return 31;
    }
    if (ERR_peek_error())
      return 32;
    SSL_CTX_free(tls);
    freeaddrinfo(address);
    char url[128];
    snprintf(url, sizeof url, "https://10.0.2.2:%s/body", argv[1]);
    char *good[] = {"/bin/curl", "--cacert", "/test/ca.pem", url, NULL};
    if (!child(good, 0))
      return 10;
    char *untrusted[] = {"/bin/curl", url, NULL};
    if (!child(untrusted, 1))
      return 11;
    char *missing[] = {"/bin/curl", "--cacert", "/test/missing.pem", url, NULL};
    if (!child(missing, 1))
      return 12;
    char *empty[] = {"/bin/curl", "--cacert", "/test/empty.pem", url, NULL};
    if (!child(empty, 1))
      return 22;
    if (argc > 2) {
      snprintf(url, sizeof url, "https://10.0.2.2:%s/body", argv[2]);
      if (!child(good, 0))
        return 34;
    }
    if (argc > 2) {
      char endpoint[64];
      snprintf(endpoint, sizeof endpoint, "10.0.2.2:%s", argv[2]);
      char *client[] = {"/bin/openssl",
                        "s_client",
                        "-connect",
                        endpoint,
                        "-servername",
                        "saeos.test",
                        "-verify_hostname",
                        "saeos.test",
                        "-verify_return_error",
                        "-CAfile",
                        "/test/ca.pem",
                        "-quiet",
                        NULL};
      if (!child(client, 0))
        return 38;
    }
    for (int i = 3; i < argc; i++) {
      snprintf(url, sizeof url, "https://10.0.2.2:%s/body", argv[i]);
      if (!child(good, 1))
        return 23;
    }
    puts("openssl: verified HTTPS PASS");
  }
  puts("openssl: ALL PASS");
  return 0;
}
